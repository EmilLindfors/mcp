//! Sets up a board over USB. See the crate's README.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

use board_setup::{LINE, Name, Request, checked, names};
use mcp_embedded::json::Json;

const USAGE: &str = "usage: board-setup <serial port> <new directory> <name or address>...

Gives a board its WiFi network over USB. The board makes its own key and token.
List every name and address that clients will use for it. The directory gets the
certificate and the token.";

type Port = Box<dyn serialport::SerialPort>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, directory, names @ ..] = &args[..] else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    if names.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    match set_up(port, Path::new(directory), &names.join(",")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn set_up(port: &str, directory: &Path, list: &str) -> Result<(), Box<dyn Error>> {
    // Before asking for anything, or changing the board.
    if let Some(Err(name)) = names(list).find(Result::is_err) {
        return Err(format!("'{name}' isn't a name or an IPv4 address").into());
    }
    if directory.exists() {
        return Err(format!("{} exists. Use a new directory.", directory.display()).into());
    }
    let mut serial = open(port)?;
    let request = ask(list)?;
    fs::create_dir(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let mut lines = Lines::default();
    let patience = Duration::from_secs(20);
    let result = exchange(&mut serial, &mut lines, &request, directory, patience);
    if result.is_err() {
        // Only if nothing was written.
        let _ = fs::remove_dir(directory);
    }
    result?;

    let shown = fs::canonicalize(directory)?;
    let shown = shown.display();
    println!("The board is set up. Its certificate and token are in {shown}.\n");
    let address = wait_for_network(serial, lines, port);
    let host = match names(list).next() {
        Some(Ok(Name::Address(ip))) => ip.to_string(),
        Some(Ok(Name::Dns(name))) => name.to_string(),
        _ => unreachable!("checked above"),
    };
    match address {
        Some(address) => {
            println!("It's on the network, at {address}.");
            if !list.split(',').any(|name| name == address) {
                println!(
                    "The certificate isn't valid for that address. Use a name that it's valid \
                     for, or set the board up again with the address."
                );
            }
        }
        None => println!(
            "It hasn't joined the network yet. Check the network's name and password. The board \
             only supports 2.4 GHz."
        ),
    }
    // Claude Code doesn't allow dots.
    let is_dns = |name: &&str| matches!(names(name).next(), Some(Ok(Name::Dns(_))));
    let called = list
        .split(',')
        .find(is_dns)
        .unwrap_or(&host)
        .replace('.', "-");
    println!(
        "\nTo use it in Claude Code (skip the first command if the board is new to it):\n\n  \
         claude mcp remove {called}\n  \
         claude mcp add --transport http {called} https://{host}/mcp \\\n    \
         --header \"Authorization: Bearer $(cat '{shown}/token')\"\n  \
         NODE_EXTRA_CA_CERTS='{shown}/cert.pem' claude"
    );
    Ok(())
}

fn open(port: &str) -> Result<Port, Box<dyn Error>> {
    let mut serial = serialport::new(port, 115_200)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| format!("{port}: {e}"))?;
    // RTS without DTR restarts the board, so turn that off first.
    let _ = serial.write_request_to_send(false);
    let _ = serial.write_data_terminal_ready(false);
    Ok(serial)
}

fn ask(names: &str) -> Result<Request, Box<dyn Error>> {
    print!("Name of the WiFi network: ");
    io::stdout().flush()?;
    let mut ssid = String::new();
    io::stdin().read_line(&mut ssid)?;
    let password = rpassword::prompt_password("Its password: ")?;
    let ssid = ssid.trim_end_matches(['\r', '\n']);
    Ok(Request::new(ssid, &password, names)?)
}

/// Send the request, and keep the answer.
fn exchange(
    serial: &mut (impl Read + Write),
    lines: &mut Lines,
    request: &Request,
    directory: &Path,
    patience: Duration,
) -> Result<(), Box<dyn Error>> {
    // The first line ending ends whatever the board has read before.
    serial.write_all(format!("\n{request}\n").as_bytes())?;
    let deadline = Instant::now() + patience;
    while Instant::now() < deadline {
        let Some(line) = lines.next(serial)? else {
            continue;
        };
        if let Some((_, problem)) = line.split_once("board-setup failed: ") {
            return Err(format!("The board says: {}", problem.trim()).into());
        }
        let Some(answer) = checked(&line) else {
            continue;
        };
        let made = answer
            .ok()
            .and_then(|json| Json::parse(json).ok()?.get("made"));
        let field = |name| {
            let text = made?.get(name)?.as_text()?;
            Some(text.chars().collect::<String>())
        };
        let (Some(token), Some(certificate)) = (field("token"), field("certificate")) else {
            return Err("Some of the board's answer was lost. Try again.".into());
        };
        fs::write(directory.join("cert.pem"), certificate)?;
        save_secret(&directory.join("token"), &token)?;
        return Ok(());
    }
    Err(
        "The board didn't answer. Is it running this project's WiFi firmware? If so, try again."
            .into(),
    )
}

fn save_secret(path: &Path, secret: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(secret.as_bytes())
}

/// The board restarts and prints its address. The port may disappear meanwhile.
fn wait_for_network(serial: Port, mut lines: Lines, port: &str) -> Option<String> {
    println!("Waiting for it to join the network...");
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut serial = Some(serial);
    while Instant::now() < deadline {
        let Some(open_port) = &mut serial else {
            sleep(Duration::from_millis(300));
            serial = open(port).ok();
            continue;
        };
        match lines.next(open_port) {
            Ok(Some(line)) => {
                let address = line.trim().strip_prefix("https://");
                if let Some(address) = address.and_then(|a| a.strip_suffix("/mcp")) {
                    return Some(address.to_string());
                }
            }
            Ok(None) => {}
            Err(_) => (serial, lines) = (None, Lines::default()),
        }
    }
    None
}

/// Lines from a port that also sends other things.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    /// The next line, if there is one before the port's timeout.
    fn next(&mut self, serial: &mut impl Read) -> io::Result<Option<String>> {
        let end = match self.0.iter().position(|b| *b == b'\n') {
            Some(end) => end,
            None => {
                let mut buffer = [0; LINE];
                match serial.read(&mut buffer) {
                    Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                    Ok(n) => self.0.extend_from_slice(&buffer[..n]),
                    Err(e) if [ErrorKind::TimedOut, ErrorKind::Interrupted].contains(&e.kind()) => {
                    }
                    Err(e) => return Err(e),
                }
                return Ok(None);
            }
        };
        let line = self.0.drain(..=end).collect::<Vec<_>>();
        Ok(Some(String::from_utf8_lossy(&line).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers when it has got a whole request.
    struct Board {
        got: Vec<u8>,
        answers: Vec<u8>,
    }

    impl Read for Board {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.answers.is_empty() || !self.got.ends_with(b"}}\n") {
                return Err(ErrorKind::TimedOut.into());
            }
            // In small pieces, as over USB.
            let n = self.answers.len().min(64);
            buffer[..n].copy_from_slice(&self.answers[..n]);
            self.answers.drain(..n);
            Ok(n)
        }
    }

    impl Write for Board {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.got.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The error, or the token and the certificate that were saved.
    fn answered(name: &str, answers: &str) -> Result<(String, String), String> {
        let directory = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let mut board = Board {
            got: vec![],
            answers: answers.into(),
        };
        let request = Request::new("net", "password", "a").unwrap();
        let mut lines = Lines::default();
        let patience = Duration::from_millis(50);
        let result = exchange(&mut board, &mut lines, &request, &directory, patience);
        let sent = String::from_utf8(board.got).unwrap();
        assert_eq!(sent, format!("\n{request}\n"));
        let read = |file| fs::read_to_string(directory.join(file)).unwrap();
        let result = result.map(|()| (read("token"), read("cert.pem")));
        if result.is_err() {
            assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        }
        fs::remove_dir_all(&directory).unwrap();
        result.map_err(|e| e.to_string())
    }

    #[test]
    fn only_a_whole_answer_is_kept() {
        let json = r#"{"made":{"token":"0123","certificate":"BEGIN X\nabc\n"}}"#;
        let sum = mcp_device::fnv1a64(json.as_bytes());
        let good = format!("{json} {sum:016x}\r\n");
        let saved = Ok(("0123".into(), "BEGIN X\nabc\n".into()));
        assert_eq!(answered("good", &good), saved);
        assert_eq!(
            answered("after-text", &format!("hello\r\n{{\"ha{good}")),
            saved
        );
        for i in 9..good.len() - 2 {
            let mut lost = good.clone();
            lost.remove(i);
            let error = answered("lost", &lost).unwrap_err();
            assert!(error.contains("was lost"), "{lost}");
        }
        assert!(
            answered("silent", "hello\r\n")
                .unwrap_err()
                .contains("didn't answer")
        );
        let error = answered("failed", "board-setup failed: no memory\r\n");
        assert_eq!(error, Err("The board says: no memory".into()));
    }
}
