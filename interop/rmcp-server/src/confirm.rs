//! Questions to a person that are waiting for an answer. Each approves one
//! action, once. They are kept here rather than signed and sent to the client,
//! since the server has to remember which ones are used anyway.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use mcp_device::validate::Args;

const TTL: Duration = Duration::from_secs(5 * 60);
const MAX_OPEN: usize = 32;

/// What the person is asked to approve.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub args: Args<'static>,
    pub idempotency_key: Option<String>,
}

#[derive(Default)]
pub struct Confirmations(VecDeque<Question>);

struct Question {
    state: String,
    action: Action,
    asked: Instant,
}

impl Confirmations {
    /// Returns the `requestState` that identifies the question.
    pub fn issue(&mut self, action: Action, now: Instant) -> Result<String, getrandom::Error> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id)?;
        let state = format!("{:032x}", u128::from_be_bytes(id));
        if self.0.len() == MAX_OPEN {
            self.0.pop_front();
        }
        self.0.push_back(Question {
            state: state.clone(),
            action,
            asked: now,
        });
        Ok(state)
    }

    /// Whether this question was asked about this action and is still open.
    /// If so, it's used up.
    pub fn take(&mut self, state: &str, action: &Action, now: Instant) -> bool {
        self.0
            .retain(|question| now.duration_since(question.asked) < TTL);
        let found = self
            .0
            .iter()
            .position(|question| question.state == state && question.action == *action);
        found.and_then(|i| self.0.remove(i)).is_some()
    }
}

#[cfg(test)]
mod tests {
    use mcp_device::Tool;
    use mcp_device::validate::validate;

    use super::*;

    static TOOL: Tool = Tool::observe("strobe", "Strobe", "Flash.");

    fn action(key: Option<&str>) -> Action {
        Action {
            args: validate(&TOOL, []).unwrap(),
            idempotency_key: key.map(Into::into),
        }
    }

    #[test]
    fn an_approval_expires() {
        let (mut open, start) = (Confirmations::default(), Instant::now());
        let early = open.issue(action(None), start).unwrap();
        let late = open.issue(action(None), start).unwrap();
        assert!(open.take(
            &early,
            &action(None),
            start + TTL - Duration::from_millis(1)
        ));
        assert!(!open.take(&late, &action(None), start + TTL));
    }

    #[test]
    fn an_approval_is_for_one_call_with_the_same_controls() {
        let (mut open, now) = (Confirmations::default(), Instant::now());
        let state = open.issue(action(Some("a")), now).unwrap();
        assert!(!open.take(&state, &action(Some("b")), now));
        assert!(!open.take(&state, &action(None), now));
        assert!(!open.take("", &action(Some("a")), now));
        assert!(open.take(&state, &action(Some("a")), now));
        assert!(!open.take(&state, &action(Some("a")), now));
    }

    #[test]
    fn only_the_newest_questions_stay_open() {
        let (mut open, now) = (Confirmations::default(), Instant::now());
        let states: Vec<_> = (0..=MAX_OPEN)
            .map(|_| open.issue(action(None), now).unwrap())
            .collect();
        assert!(!open.take(&states[0], &action(None), now));
        assert!(open.take(&states[1], &action(None), now));
    }
}
