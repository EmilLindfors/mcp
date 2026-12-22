//! Sets up a board over USB. See the crate's README.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, Instant};

use board_setup::{LINE, Name, Request, names};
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
    let mut serial = open(port)?;
    fs::create_dir(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let mut lines = Lines::default();
    let result = exchange(&mut serial, &mut lines, list, directory);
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
    println!(
        "\nTo use it in Claude Code:\n\n  \
         claude mcp add --transport http board https://{host}/mcp \\\n    \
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
    // Some boards restart when these are set.
    let _ = serial.write_data_terminal_ready(false);
    let _ = serial.write_request_to_send(false);
    Ok(serial)
}

/// Send the network, and keep the answer.
fn exchange(
    serial: &mut Port,
    lines: &mut Lines,
    names: &str,
    directory: &Path,
) -> Result<(), Box<dyn Error>> {
    print!("Name of the WiFi network: ");
    io::stdout().flush()?;
    let mut ssid = String::new();
    io::stdin().read_line(&mut ssid)?;
    let password = rpassword::prompt_password("Its password: ")?;
    let request = Request::new(ssid.trim_end_matches(['\r', '\n']), &password, names)?;

    // The first line ending ends whatever the board has read before.
    serial.write_all(format!("\n{request}\n").as_bytes())?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let Some(line) = lines.next(serial)? else {
            continue;
        };
        // It may follow half a line that the board printed before.
        let starts = ["{\"made\":", "{\"problem\":"];
        let Some(start) = starts.iter().find_map(|start| line.find(start)) else {
            continue;
        };
        let Ok(answer) = Json::parse(line[start..].trim()) else {
            continue;
        };
        let text = |json: Json<'_>| json.as_text().map(|text| text.chars().collect::<String>());
        if let Some(problem) = answer.get("problem").and_then(text) {
            return Err(format!("The board says: {problem}").into());
        }
        let Some(made) = answer.get("made") else {
            continue;
        };
        let field = |name| made.get(name).and_then(text);
        let (Some(token), Some(certificate)) = (field("token"), field("certificate")) else {
            return Err("The board's answer is incomplete. Try again.".into());
        };
        fs::write(directory.join("cert.pem"), certificate)?;
        save_secret(&directory.join("token"), &token)?;
        return Ok(());
    }
    Err("The board didn't answer. Is it running this project's WiFi firmware?".into())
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
