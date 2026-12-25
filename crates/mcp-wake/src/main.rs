//! `mcp-wake [OPTIONS] EVENT SERVER... -- AGENT...`
//!
//! Starts the MCP server and waits for the event. That needs no model, so it costs
//! nothing. Each time that it happens, the agent is started and gets the event as JSON
//! on stdin. See the README for an example.

mod server;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::io::Write;
use std::process::{Command, ExitCode, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use server::{Failure, Server};

const HELP: &str = "\
usage: mcp-wake [OPTIONS] EVENT SERVER... -- AGENT...

Waits for EVENT of an MCP server on stdio, and then runs the command AGENT with the
event as JSON on its stdin.

options, before EVENT:
  --when FIELD=VALUE  only if the event has this value. All have to match
  --now               also start it once at the beginning, without an event
  --per-hour N        start the agent at most N times an hour (default: 10)
  --timeout SECONDS   stop an agent that takes longer (default: 600)";

const HOUR: Duration = Duration::from_secs(3600);
/// Until the server is started again.
const RESTART: Duration = Duration::from_secs(5);
/// So many polls can fail in a row before that.
const MISSES: u32 = 3;

struct Options {
    event: String,
    server: Vec<String>,
    agent: Vec<String>,
    when: Vec<(String, String)>,
    now: bool,
    per_hour: usize,
    timeout: Duration,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let (mut when, mut now, mut per_hour, mut timeout) = (Vec::new(), false, 10, 600);
    let event = loop {
        let arg = args.next().ok_or("EVENT is missing")?;
        if !arg.starts_with('-') {
            break arg;
        }
        if arg == "--now" {
            now = true;
            continue;
        }
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        let number = || value.parse().map_err(|_| format!("{arg} needs a number"));
        match arg.as_str() {
            "--when" => {
                let (field, value) = value.split_once('=').ok_or("--when needs FIELD=VALUE")?;
                when.push((field.into(), value.into()));
            }
            "--per-hour" => per_hour = number()?,
            "--timeout" => timeout = number()?,
            _ => return Err(format!("unknown option {arg}")),
        }
    };
    let server: Vec<_> = args.by_ref().take_while(|arg| arg != "--").collect();
    let agent: Vec<_> = args.collect();
    if server.is_empty() || agent.is_empty() {
        return Err("SERVER and AGENT are needed, with -- between them".into());
    }
    Ok(Options {
        event,
        server,
        agent,
        when,
        now,
        per_hour,
        timeout: Duration::from_secs(timeout as u64),
    })
}

fn say(text: &str) {
    // The reader of stderr may be gone.
    let _ = writeln!(std::io::stderr(), "[wake] {text}");
}

/// The value as it's written in `--when`.
fn plain(value: &Value) -> String {
    value.as_str().map_or(value.to_string(), Into::into)
}

/// Check that the event exists and that `--when` can match. Otherwise the agent would
/// sleep forever, and nobody would know why.
fn check(options: &Options, listed: &Value) -> Result<(), String> {
    let events = listed["events"].as_array().map_or(&[][..], Vec::as_slice);
    let event = events.iter().find(|e| e["name"] == *options.event);
    let event = event.ok_or_else(|| {
        let names: Vec<_> = events.iter().map(|e| plain(&e["name"])).collect();
        let (event, names) = (&options.event, names.join(", "));
        format!("the server has no event {event}, only: {names}")
    })?;
    for (field, value) in &options.when {
        let Some(fields) = event["payloadSchema"]["properties"].as_object() else {
            continue;
        };
        let schema = fields.get(field).ok_or_else(|| {
            let names: Vec<_> = fields.keys().map(String::as_str).collect();
            format!("the event has no {field}, only: {}", names.join(", "))
        })?;
        if let Some(values) = schema["enum"].as_array() {
            let values: Vec<_> = values.iter().map(plain).collect();
            if !values.contains(value) {
                return Err(format!(
                    "{field} is never {value}, only: {}",
                    values.join(", ")
                ));
            }
        }
    }
    Ok(())
}

/// Waits for events and starts the agent, until the server is lost.
fn listen(
    options: &Options,
    now: &mut bool,
    starts: &mut VecDeque<Instant>,
) -> Result<Infallible, Failure> {
    let mut server = Server::start(&options.server)?;
    let listed = server.ask("events/list", json!({}))?;
    check(options, &listed).map_err(Failure::Refused)?;

    // From now on. What happened before is over.
    let mut cursor = Value::Null;
    let (mut misses, mut events, mut truncated) = (0, Vec::new(), false);
    loop {
        let params = json!({"name": options.event, "cursor": cursor});
        let mut page = match server.ask("events/poll", params) {
            Ok(page) => page,
            Err(Failure::Unsure(_)) if misses + 1 < MISSES => {
                misses += 1;
                sleep(Duration::from_secs(1));
                continue;
            }
            Err(failure) => return Err(failure),
        };
        misses = 0;
        if cursor.is_null() {
            say(&format!("waiting for {}", options.event));
        }
        cursor = page["cursor"].take();
        truncated |= page["truncated"] == true;
        if let Value::Array(new) = page["events"].take() {
            events.extend(new);
        }
        if page["hasMore"] == true {
            continue;
        }

        let matches = |event: &Value| {
            let mut when = options.when.iter();
            when.all(|(field, value)| plain(&event["data"][field]) == *value)
        };
        // One that got lost could have matched.
        if std::mem::take(now) || truncated || events.iter().any(matches) {
            let news = json!({"event": options.event, "events": events, "truncated": truncated});
            wake(options, starts, &news).map_err(Failure::Refused)?;
        }
        events.clear();
        truncated = false;
        let ms = page["nextPollMs"].as_u64().unwrap_or(1000);
        sleep(Duration::from_millis(ms.clamp(100, 60_000)));
    }
}

/// Run the agent and wait for it. What happens meanwhile is for its next start.
fn wake(options: &Options, starts: &mut VecDeque<Instant>, news: &Value) -> Result<(), String> {
    while starts.front().is_some_and(|start| start.elapsed() > HOUR) {
        starts.pop_front();
    }
    if starts.len() >= options.per_hour {
        say(&format!(
            "NOT starting the agent, that's the limit for this hour: {news}"
        ));
        return Ok(());
    }
    say(&format!("starting the agent: {news}"));
    let start = Instant::now();
    starts.push_back(start);
    let mut agent = Command::new(&options.agent[0])
        .args(&options.agent[1..])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("can't start {}: {e}", options.agent[0]))?;
    // It doesn't have to read it.
    let _ = writeln!(agent.stdin.take().expect("it is piped"), "{news}");
    loop {
        match agent.try_wait() {
            Ok(None) if start.elapsed() < options.timeout => sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = agent.kill();
                let _ = agent.wait();
                say("stopped the agent, because it took too long");
                return Ok(());
            }
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                say(&format!("the agent failed: {status}"));
                return Ok(());
            }
            Err(e) => return Err(format!("can't wait for the agent: {e}")),
        }
    }
}

fn main() -> ExitCode {
    let args = || std::env::args().skip(1);
    if matches!(args().next().as_deref(), None | Some("--help" | "-h")) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let options = match options(args()) {
        Ok(options) => options,
        Err(problem) => {
            say(&problem);
            return ExitCode::from(2);
        }
    };
    let (mut now, mut starts) = (options.now, VecDeque::new());
    loop {
        match listen(&options, &mut now, &mut starts) {
            Ok(never) => match never {},
            Err(Failure::Refused(problem)) => {
                say(&problem);
                return ExitCode::FAILURE;
            }
            Err(Failure::Lost(problem) | Failure::Unsure(problem)) => {
                say(&format!(
                    "{problem}. Starting it again; nothing is noticed until then"
                ));
                sleep(RESTART);
            }
        }
    }
}
