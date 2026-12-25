//! Questions whose "yes" hands over power: trusting a folder, full access for an
//! extension, a language server deleting files.
//!
//! Such a question can open while someone is typing, and it takes the keyboard. So the
//! highlighted button, which Enter and Space press, always is the "no".

use std::future::Future;

use gpui::{App, PromptButton, PromptLevel, Window};

use crate::questions;

/// Asks; true only if `yes` was chosen. Enter, Space, Esc and closing the question mean no.
pub(crate) fn ask(
    level: PromptLevel,
    question: &str,
    detail: &str,
    yes: &str,
    no: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    let buttons = buttons(yes, no).into();
    let answer = questions::ask_with(level, question, Some(detail), buttons, NO, window, cx);
    async move { answer.await == Ok(YES) }
}

/// Where the answers are among the [`buttons`].
const YES: usize = 0;
const NO: usize = 1;

fn buttons(yes: &str, no: &str) -> [PromptButton; 2] {
    [
        PromptButton::new(yes.to_owned()),
        PromptButton::cancel(no.to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_yes_button_says_yes() {
        let buttons = buttons("Trust Folder", "Not Now");
        assert_eq!(buttons[YES].label().as_ref(), "Trust Folder");
        assert!(!buttons[YES].is_cancel(), "Esc must not press it");
        assert_eq!(buttons[NO].label().as_ref(), "Not Now");
        assert!(buttons[NO].is_cancel());
    }
}
