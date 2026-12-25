//! The program with a server that gives prepared answers, and `cat` as the agent.
#![cfg(unix)]

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const LIST: &str = r#"{"result":{"events":[{"name":"moved","payloadSchema":{"properties":{
    "change":{"enum":["closer","farther"]},"cm":{}}}}]}}"#;

fn page(events: &[Value], truncated: bool) -> String {
    json!({"result": {"events": events, "cursor": "c", "truncated": truncated, "hasMore": false,
        "nextPollMs": 0}})
    .to_string()
}

fn event(change: &str, cm: u32) -> Value {
    json!({"name": "moved", "data": {"change": change, "cm": cm}})
}

struct Run {
    out: String,
    err: String,
    code: Option<i32>,
}

impl Run {
    /// What the agent got, for each time that it was started.
    fn news(&self) -> Vec<Value> {
        let lines = self.out.lines();
        lines.map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

/// Run it until all `answers` are used and for a moment longer. An empty one is for no
/// answer, after which the server stops.
fn run(options: &[&str], answers: &[String], agent: &[&str], ms: u64) -> Run {
    let mut script = String::from("i=0; while read -r line; do i=$((i+1)); case $i in\n");
    for (i, answer) in answers.iter().enumerate() {
        let mut answer: Value = match answer.as_str() {
            "" => {
                script += &format!("{}) exit;;\n", i + 1);
                continue;
            }
            answer => serde_json::from_str(answer).unwrap(),
        };
        answer["id"] = json!(i + 1);
        script += &format!("{}) ", i + 1);
        // Each poll has to go on where the last page ended.
        if i > 0 && answers[i - 1].contains(r#""cursor":"c""#) {
            script += r#"case $line in *'"cursor":"c"'*) ;; *) exit;; esac; "#;
        }
        // Something that isn't the answer comes first.
        script += &format!("echo '{{\"method\":\"x\"}}'; echo '{answer}';;\n");
    }
    script += "*) echo '{\"id\":'$i',\"result\":{\"cursor\":\"c\",\"nextPollMs\":0}}';; esac; done";
    let mut child = Command::new(env!("CARGO_BIN_EXE_mcp-wake"))
        .args(options)
        .args(["sh", "-c", &script, "--"])
        .args(agent)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_millis(ms);
    let code = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status.code(),
            None if Instant::now() > until => {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let (mut out, mut err) = (String::new(), String::new());
    child.stdout.unwrap().read_to_string(&mut out).unwrap();
    child.stderr.unwrap().read_to_string(&mut err).unwrap();
    Run { out, err, code }
}

#[test]
fn an_event_starts_the_agent() {
    let answers = [
        LIST.into(),
        page(&[], false),
        page(&[event("closer", 35)], false),
        page(&[], false),
        page(&[event("farther", 150)], false),
    ];
    let r = run(&["moved"], &answers, &["cat"], 1500);
    let news = r.news();
    assert_eq!(news.len(), 2, "{}", r.err);
    let first = json!({"event": "moved", "events": [event("closer", 35)], "truncated": false});
    assert_eq!(news[0], first);
    assert_eq!(news[1]["events"][0]["data"]["change"], "farther");
    assert_eq!(r.code, None, "it goes on");
}

#[test]
fn only_some_events() {
    let answers = [
        LIST.into(),
        page(&[event("farther", 35)], false),
        page(&[event("closer", 36)], false),
        // One start for all that happened, so that the agent knows the latest.
        page(&[event("closer", 35), event("farther", 90)], false),
    ];
    let options = ["--when", "change=closer", "--when", "cm=35", "moved"];
    let r = run(&options, &answers, &["cat"], 1500);
    let news = r.news();
    assert_eq!(news.len(), 1, "{}", r.err);
    assert_eq!(news[0]["events"].as_array().unwrap().len(), 2);
}

#[test]
fn all_pages_belong_together() {
    let more =
        page(&[event("closer", 35)], true).replace(r#""hasMore":false"#, r#""hasMore":true"#);
    let answers = [LIST.into(), more, page(&[event("farther", 90)], false)];
    let news = run(&["moved"], &answers, &["cat"], 1000).news();
    assert_eq!(news.len(), 1);
    assert_eq!(news[0]["events"].as_array().unwrap().len(), 2);
    assert_eq!(news[0]["truncated"], true);
}

#[test]
fn a_lost_event_could_have_matched() {
    let answers = [LIST.into(), page(&[], false), page(&[], true)];
    let r = run(
        &["--when", "change=closer", "moved"],
        &answers,
        &["cat"],
        1000,
    );
    assert_eq!(r.news().len(), 1);
    assert_eq!(r.news()[0]["truncated"], true);
}

#[test]
fn a_limit_for_each_hour() {
    let mut answers = vec![LIST.into()];
    answers.extend((0..3).map(|cm| page(&[event("closer", cm)], false)));
    let r = run(&["--per-hour", "2", "moved"], &answers, &["cat"], 1500);
    assert_eq!(r.news().len(), 2);
    assert_eq!(r.err.matches("NOT starting").count(), 1);
}

/// Once, also if the server is started again.
#[test]
fn at_the_beginning() {
    let answers = [
        LIST.into(),
        page(&[], false),
        page(&[], false),
        String::new(),
    ];
    let options = ["--now", "--when", "change=closer", "moved"];
    let r = run(&options, &answers, &["cat"], 6500);
    assert_eq!(r.err.matches("waiting for moved").count(), 2, "{}", r.err);
    let nothing = json!({"event": "moved", "events": [], "truncated": false});
    assert_eq!(r.news(), [nothing]);
}

#[test]
fn an_agent_that_hangs_or_fails() {
    let mut answers = vec![LIST.into()];
    answers.extend((0..2).map(|cm| page(&[event("closer", cm)], false)));
    let options = ["--timeout", "1", "moved"];
    let r = run(&options, &answers, &["sleep", "60"], 3000);
    assert_eq!(r.err.matches("took too long").count(), 2, "{}", r.err);
    let r = run(&["moved"], &answers, &["false"], 1500);
    assert_eq!(r.err.matches("the agent failed").count(), 2);
    let r = run(&["moved"], &answers, &["/no/agent"], 1500);
    assert_eq!(r.code, Some(1));
}

/// The script starts from the beginning each time.
#[test]
fn a_lost_server_is_started_again() {
    let answers = [
        LIST.into(),
        page(&[event("closer", 1)], false),
        String::new(),
    ];
    let r = run(&["moved"], &answers, &["cat"], 6500);
    assert_eq!(r.news().len(), 2, "{}", r.err);
    assert_eq!(r.err.matches("waiting for moved").count(), 2);
}

#[test]
fn a_device_that_does_not_answer_for_a_moment() {
    let error = r#"{"error":{"code":-32603,"message":"Device state unavailable"}}"#;
    let error = || String::from(error);
    let seen = page(&[event("closer", 1)], false);
    let answers = [LIST.into(), error(), error(), seen, error(), error()];
    let r = run(&["moved"], &answers, &["cat"], 5000);
    assert_eq!(r.news().len(), 1);
    assert!(!r.err.contains("Starting it again"), "{}", r.err);
    let r = run(
        &["moved"],
        &[LIST.into(), error(), error(), error()],
        &["cat"],
        3000,
    );
    assert!(
        r.err
            .contains("Device state unavailable. Starting it again")
    );
}

/// Better to stop at once than never to start the agent.
#[test]
fn mistakes() {
    let old = r#"{"error":{"code":-32601,"message":"Method not found"}}"#;
    let list: &[String] = &[LIST.into()];
    for (options, answers, says) in [
        (&["nope"][..], list, "no event nope, only: moved"),
        (
            &["--when", "colour=red", "moved"],
            list,
            "no colour, only: change, cm",
        ),
        (
            &["--when", "change=near", "moved"],
            list,
            "only: closer, farther",
        ),
        (&["moved"], &[old.into()], "Method not found"),
        (&["--when", "change", "moved"], list, "FIELD=VALUE"),
        (&["--per-hour", "-1", "moved"], list, "needs a number"),
        (&["--often", "1", "moved"], list, "unknown option"),
    ] {
        let r = run(options, answers, &["cat"], 3000);
        assert!(r.code.is_some_and(|code| code > 0), "{options:?}");
        assert!(r.err.contains(says), "{}", r.err);
    }
}
