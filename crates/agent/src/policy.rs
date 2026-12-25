//! What an agent may do without asking.
//!
//! Every tool call is decided before it runs: allowed, asked (the user approves or
//! denies, and no answer means deny), or denied. Reading the workspace is always
//! allowed; changing it depends on the mode and on what the user allowed in this
//! session. Grants only ever widen by the user's own answer. For a program that is run, one
//! covers the same call again and nothing else.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tools::Access;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Read-only: answers questions, changes nothing.
    Ask,
    /// Changes files, asking first unless allowed for the session.
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny(String),
}

/// The user's answer to an approval prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// This tool, for the rest of the session; for a program, this exact call.
    ForSession,
    /// Denied, optionally with a message to the agent ("use the other file").
    Deny(Option<String>),
    /// No one could be asked (a host without a terminal or window): not allowed.
    Unavailable,
}

#[derive(Debug)]
pub struct Policy {
    mode: Mode,
    /// Tools the user allowed for the session.
    allowed: HashSet<String>,
    /// Programs the user allowed for the session: the tool and all its arguments.
    allowed_calls: Vec<(String, Value)>,
}

impl Policy {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            allowed: HashSet::new(),
            allowed_calls: Vec::new(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn decide(&self, tool: &str, access: Access, input: &Value) -> Decision {
        match (access, self.mode) {
            (Access::Read, _) => Decision::Allow,
            (Access::Write, Mode::Ask) => Decision::Deny(
                "This session is read-only (Ask mode): no files can be changed.".into(),
            ),
            (Access::Write, Mode::Agent) if self.allowed.contains(tool) => Decision::Allow,
            (Access::Write, Mode::Agent) => Decision::Ask,
            (Access::Execute, Mode::Ask) => Decision::Deny(
                "This session is read-only (Ask mode): no programs can be run.".into(),
            ),
            (Access::Execute, Mode::Agent)
                if self
                    .allowed_calls
                    .iter()
                    .any(|(t, i)| t == tool && i == input) =>
            {
                Decision::Allow
            }
            (Access::Execute, Mode::Agent) => Decision::Ask,
        }
    }

    /// Records `answer` for the call of `tool` with `input`.
    pub fn answered(&mut self, tool: &str, access: Access, input: &Value, answer: &Approval) {
        if *answer != Approval::ForSession {
            return;
        }
        match access {
            Access::Read | Access::Write => {
                self.allowed.insert(tool.to_owned());
            }
            Access::Execute => self.allowed_calls.push((tool.to_owned(), input.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn writes_are_asked_until_allowed_for_the_session() {
        let mut policy = Policy::new(Mode::Agent);
        assert_eq!(
            policy.decide("read_file", Access::Read, &Value::Null),
            Decision::Allow
        );
        assert_eq!(
            policy.decide("edit_file", Access::Write, &Value::Null),
            Decision::Ask
        );
        policy.answered("edit_file", Access::Write, &Value::Null, &Approval::Once);
        assert_eq!(
            policy.decide("edit_file", Access::Write, &Value::Null),
            Decision::Ask
        );
        policy.answered(
            "edit_file",
            Access::Write,
            &Value::Null,
            &Approval::ForSession,
        );
        assert_eq!(
            policy.decide("edit_file", Access::Write, &Value::Null),
            Decision::Allow
        );
        assert_eq!(
            policy.decide("write_file", Access::Write, &Value::Null),
            Decision::Ask
        );
    }

    #[test]
    fn ask_mode_never_writes() {
        let mut policy = Policy::new(Mode::Ask);
        policy.answered(
            "edit_file",
            Access::Write,
            &Value::Null,
            &Approval::ForSession,
        );
        assert!(matches!(
            policy.decide("edit_file", Access::Write, &Value::Null),
            Decision::Deny(_)
        ));
        assert_eq!(
            policy.decide("grep", Access::Read, &Value::Null),
            Decision::Allow
        );
    }

    #[test]
    fn allowing_a_program_covers_that_exact_call_only() {
        let mut policy = Policy::new(Mode::Agent);
        let call =
            |argv: &[&str], seconds: u32| json!({ "argv": argv, "timeout_seconds": seconds });
        let decide = |policy: &Policy, input: &Value| policy.decide("run", Access::Execute, input);
        let test = call(&["npm", "test"], 120);
        assert_eq!(decide(&policy, &test), Decision::Ask);
        policy.answered("run", Access::Execute, &test, &Approval::Once);
        assert_eq!(decide(&policy, &test), Decision::Ask, "once is once");
        policy.answered("run", Access::Execute, &test, &Approval::ForSession);
        assert_eq!(decide(&policy, &test), Decision::Allow);
        for other in [
            call(&["npm", "publish"], 120),
            call(&["npm", "test", "--x"], 120),
            call(&["npm test"], 120),
            call(&["npm", "test"], 600),
        ] {
            assert_eq!(decide(&policy, &other), Decision::Ask, "{other}");
        }
        assert_eq!(
            policy.decide("other", Access::Execute, &test),
            Decision::Ask
        );
        assert_eq!(policy.decide("run", Access::Write, &test), Decision::Ask);
    }

    #[test]
    fn ask_mode_runs_nothing() {
        let mut policy = Policy::new(Mode::Ask);
        policy.answered("run", Access::Execute, &Value::Null, &Approval::ForSession);
        assert!(matches!(
            policy.decide("run", Access::Execute, &Value::Null),
            Decision::Deny(_)
        ));
    }
}
