//! Remembers the last picture in a file on the computer. A chip has memory for one
//! picture only, and an agent that is started for each event has no memory at all.

use std::fmt::Write;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::path::PathBuf;

use mcp_device::desc::{Event, Tool};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::outcome::Outcome;
use mcp_device::validate::ArgValue;

use crate::jpeg;

/// Largest file that can be a picture.
const LARGEST: u64 = 4 * 1024 * 1024;

/// A camera whose `look` also returns the picture before, if there is one.
pub struct Remembering<D> {
    camera: D,
    file: PathBuf,
    /// Belongs to the latest call.
    previous: Option<Vec<u8>>,
}

struct Previous {
    jpeg: Vec<u8>,
    age_s: u64,
}

impl<D: Device> Remembering<D> {
    /// Each picture replaces the one in `file`. Fails if it can't be written, or if it
    /// has something else in it.
    pub fn new(camera: D, file: PathBuf) -> io::Result<Self> {
        let remembering = Self {
            camera,
            file,
            previous: None,
        };
        remembering.read()?;
        remembering.write_new(&[])?;
        fs::remove_file(remembering.new_file())?;
        Ok(remembering)
    }

    fn read(&self) -> io::Result<Option<Previous>> {
        let about = match fs::metadata(&self.file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            about => about?,
        };
        let other = || io::Error::new(ErrorKind::InvalidData, "it isn't a picture");
        if !about.is_file() || about.len() > LARGEST {
            return Err(other());
        }
        let mut jpeg = fs::read(&self.file)?;
        let len = jpeg::check(&jpeg).ok_or_else(other)?.len;
        jpeg.truncate(len);
        // 0 if the clock was set back.
        let age_s = about.modified()?.elapsed().unwrap_or_default().as_secs();
        Ok(Some(Previous { jpeg, age_s }))
    }

    fn new_file(&self) -> PathBuf {
        let mut path = self.file.clone().into_os_string();
        path.push(".new");
        path.into()
    }

    /// The whole file is there at once, or the old one stays.
    fn keep(&self, jpeg: &[u8]) -> io::Result<()> {
        self.write_new(jpeg)?;
        fs::rename(self.new_file(), &self.file)
    }

    /// Only the user can read it, because it may show people.
    fn write_new(&self, jpeg: &[u8]) -> io::Result<()> {
        let path = self.new_file();
        match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?.write_all(jpeg)
    }
}

impl<D: Device> Device for Remembering<D> {
    fn tools(&self) -> &'static [Tool] {
        self.camera.tools()
    }

    fn events(&self) -> &'static [Event] {
        self.camera.events()
    }

    fn info(&self) -> (&'static str, &'static str) {
        self.camera.info()
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        self.previous = None;
        let mut state = String::new();
        let outcome = self.camera.call(tool, args, meta, &mut state)?;
        if let Some(jpeg) = self.camera.jpeg() {
            let previous = self.read();
            // If something else is there now, it stays.
            let written = previous.as_ref().map_or(Ok(()), |_| self.keep(jpeg));
            if let Some(e) = previous.as_ref().err().or(written.as_ref().err()) {
                // This picture is good, so the agent gets it.
                let _ = writeln!(io::stderr(), "[camera] {}: {e}", self.file.display());
            }
            if let Ok(Some(previous)) = previous {
                // The last character is the brace.
                state.pop();
                let _ = write!(state, ",\"previous_age_s\":{}}}", previous.age_s);
                self.previous = Some(previous.jpeg);
            }
        }
        let _ = out.write_str(&state);
        Ok(outcome)
    }

    fn jpeg(&self) -> Option<&[u8]> {
        self.camera.jpeg()
    }

    fn previous_jpeg(&self) -> Option<&[u8]> {
        self.previous.as_deref()
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        self.camera.poll(now_ms, out)
    }
}
