use embedded_hal::i2c::{Error, ErrorKind, I2c, NoAcknowledgeSource};

use crate::{Chip, Line};

/// How long a circuit may stay busy after its answer was due.
pub const PATIENCE_MS: u64 = 2000;
const RETRY_MS: u64 = 100;

/// How far a command is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Running {
        due_ms: u64,
        give_up_ms: u64,
    },
    Done,
    Refused,
    /// The address wasn't acknowledged, so nothing was sent.
    NoAnswer,
    BusError,
    /// Something was sent, or the driver can't tell.
    CutOff,
    NotReady,
    NoData,
    Garbled,
}

impl Status {
    /// In lower case, for clients.
    pub fn name(self) -> &'static str {
        match self {
            Status::Running { .. } => "running",
            Status::Done => "done",
            Status::Refused => "refused",
            Status::NoAnswer => "no_answer",
            Status::BusError => "bus_error",
            Status::CutOff => "cut_off",
            Status::NotReady => "not_ready",
            Status::NoData => "no_data",
            Status::Garbled => "garbled",
        }
    }
}

impl<E: Error> From<E> for Status {
    fn from(error: E) -> Self {
        match error.kind() {
            ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address) => Status::NoAnswer,
            ErrorKind::NoAcknowledge(_) => Status::CutOff,
            _ => Status::BusError,
        }
    }
}

/// One command to one circuit, and its answer.
#[derive(Debug)]
pub struct Exchange {
    chip: &'static Chip,
    command: Line<24>,
    wait_ms: u32,
    repeatable: bool,
    status: Status,
    sent: bool,
    again: bool,
    answer: Line<48>,
}

impl Exchange {
    /// Send a command, and expect its answer after `wait_ms`. If that fails, it's
    /// not tried again. Neither is a command whose answer got lost.
    pub fn once(
        i2c: &mut impl I2c,
        chip: &'static Chip,
        command: Line<24>,
        wait_ms: u32,
        now: u64,
    ) -> Self {
        let mut exchange = Self::new(chip, command, wait_ms, false);
        exchange.status = exchange.send(i2c, now, exchange.deadline(now));
        exchange
    }

    /// Like [`once`](Self::once), but try again for a while. For commands that
    /// change nothing.
    pub fn repeatable(
        i2c: &mut impl I2c,
        chip: &'static Chip,
        command: Line<24>,
        wait_ms: u32,
        now: u64,
    ) -> Self {
        let mut exchange = Self::new(chip, command, wait_ms, true);
        exchange.send_again(i2c, now, exchange.deadline(now));
        exchange
    }

    /// Take a reading. If it can't be asked for, it's tried again for a while if
    /// `patient`. If only the answer gets lost, always.
    pub fn reading(i2c: &mut impl I2c, chip: &'static Chip, patient: bool, now: u64) -> Self {
        let command = Line::new(format_args!("R"));
        if patient {
            return Self::repeatable(i2c, chip, command, chip.reading_ms, now);
        }
        let mut exchange = Self::once(i2c, chip, command, chip.reading_ms, now);
        exchange.repeatable = true;
        exchange
    }

    fn new(chip: &'static Chip, command: Line<24>, wait_ms: u32, repeatable: bool) -> Self {
        Self {
            chip,
            command,
            wait_ms,
            repeatable,
            status: Status::NoAnswer,
            sent: false,
            again: false,
            answer: Line::empty(),
        }
    }

    fn deadline(&self, now: u64) -> u64 {
        now + u64::from(self.wait_ms) + PATIENCE_MS
    }

    /// The circuit.
    pub fn chip(&self) -> &'static Chip {
        self.chip
    }

    /// What it was told.
    pub fn command(&self) -> &str {
        self.command.as_str()
    }

    /// Time that the answer takes.
    pub fn wait_ms(&self) -> u32 {
        self.wait_ms
    }

    /// How far it is.
    pub fn status(&self) -> Status {
        self.status
    }

    /// Whether the circuit has the whole command.
    pub fn sent(&self) -> bool {
        self.sent
    }

    /// The answer, if it's done.
    pub fn answer(&self) -> &str {
        self.answer.as_str()
    }

    /// The first value of the answer, if it's a number.
    pub fn number(&self) -> Option<f64> {
        decimal(self.answer().split(',').next()?.trim())
    }

    /// Time until the answer is due.
    pub fn due_in_ms(&self, now: u64) -> Option<u64> {
        match self.status {
            Status::Running { due_ms, .. } => Some(due_ms.saturating_sub(now)),
            _ => None,
        }
    }

    /// Whether it ended without telling if the circuit carried out the command.
    pub fn is_unclear(&self) -> bool {
        match self.status {
            Status::Running { .. } | Status::Done | Status::Refused => false,
            Status::NoAnswer => self.sent,
            _ => true,
        }
    }

    /// Do what is due. Returns whether that ended it.
    pub fn poll(&mut self, i2c: &mut impl I2c, now: u64) -> bool {
        let Status::Running { due_ms, give_up_ms } = self.status else {
            return false;
        };
        if now < due_ms {
            return false;
        }
        if self.again {
            self.send_again(i2c, now, give_up_ms);
        } else {
            self.receive(i2c, now, give_up_ms);
        }
        !matches!(self.status, Status::Running { .. })
    }

    fn send(&mut self, i2c: &mut impl I2c, now: u64, give_up_ms: u64) -> Status {
        let result = i2c.write(self.chip.address, self.command.as_str().as_bytes());
        self.sent = result.is_ok();
        match result {
            Ok(()) => Status::Running {
                due_ms: now + u64::from(self.wait_ms),
                give_up_ms,
            },
            Err(error) => error.into(),
        }
    }

    fn send_again(&mut self, i2c: &mut impl I2c, now: u64, give_up_ms: u64) {
        let status = self.send(i2c, now, give_up_ms);
        self.again = !self.sent;
        self.status = or_retry(status, now, give_up_ms);
    }

    fn receive(&mut self, i2c: &mut impl I2c, now: u64, give_up_ms: u64) {
        let mut frame = [0; 40];
        let result = i2c.read(self.chip.address, &mut frame);
        let [code, answer @ ..] = &frame;
        self.status = match (result, code) {
            (Err(error), _) => or_retry(error.into(), now, give_up_ms),
            (Ok(()), 1) => {
                self.answer = Line::from_answer(answer);
                Status::Done
            }
            (Ok(()), 2) => Status::Refused,
            (Ok(()), 254) => or_retry(Status::NotReady, now, give_up_ms),
            // After a failed read, the answer may be gone.
            (Ok(()), 255) if self.repeatable => {
                self.again = true;
                or_retry(Status::NoData, now, give_up_ms)
            }
            (Ok(()), 255) => Status::NoData,
            _ => Status::Garbled,
        };
    }
}

/// Try again soon after a failure, as long as there is time.
fn or_retry(status: Status, now: u64, give_up_ms: u64) -> Status {
    match status {
        Status::Running { .. } => status,
        _ if now >= give_up_ms => status,
        _ => Status::Running {
            due_ms: now + RETRY_MS,
            give_up_ms,
        },
    }
}

/// Read a number such as `-7.46`. The one in `core` takes 1.6 KB of stack,
/// which is a lot in an interrupt.
pub fn decimal(text: &str) -> Option<f64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    // Up to here, both numbers below are exact, so the division rounds correctly.
    if whole.is_empty() || whole.len() + part.len() > 15 {
        return None;
    }
    let (mut value, mut scale) = (0u64, 1u64);
    for digit in whole.bytes().chain(part.bytes()) {
        value = value * 10 + u64::from(digit.checked_sub(b'0').filter(|d| *d < 10)?);
    }
    for _ in 0..part.len() {
        scale *= 10;
    }
    let value = value as f64 / scale as f64;
    Some(if digits == text { value } else { -value })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::decimal;

    #[test]
    fn decimals_are_read_like_in_core() {
        for text in [
            "7.46",
            "-5.003",
            "0",
            "14.000",
            "100000",
            "0.1",
            "9.",
            "123456789.012345",
        ] {
            assert_eq!(decimal(text), text.parse().ok(), "{text}");
        }
        for text in [
            "",
            "-",
            ".5",
            "--1",
            "1.2.3",
            "1e3",
            "nan",
            "+1",
            "1,2",
            "1234567890.1234567",
        ] {
            assert_eq!(decimal(text), None, "{text}");
        }
    }
}
