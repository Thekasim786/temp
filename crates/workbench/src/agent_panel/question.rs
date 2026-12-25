//! A set of questions from Claude, as the conversation shows them, and the answers
//! being chosen. Plain data, no rendering.

use gpui::SharedString;
use serde_json::Value;

use super::timeline::clean_title;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Questions {
    /// The prompt's id, to answer it.
    pub id: Value,
    pub items: Vec<Item>,
    /// How they were answered, in a few words; `None` while waiting.
    pub answer: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub header: SharedString,
    pub text: SharedString,
    pub multiple: bool,
    pub choices: Vec<Choice>,
    /// What the user wrote instead of choosing.
    pub written: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    /// As Claude named it: sent back unchanged.
    label: String,
    /// The same, cleaned to be shown.
    pub shown: SharedString,
    pub description: SharedString,
    pub chosen: bool,
}

impl Questions {
    pub(crate) fn new(id: Value, questions: Vec<claude_code::question::Question>) -> Self {
        let items = questions
            .into_iter()
            .map(|q| Item {
                header: clean_title(&q.header).into(),
                text: clean_title(&q.text).into(),
                multiple: q.multiple,
                choices: q
                    .choices
                    .into_iter()
                    .map(|c| Choice {
                        shown: clean_title(&c.label).into(),
                        description: clean_title(&c.description).into(),
                        label: c.label,
                        chosen: false,
                    })
                    .collect(),
                written: None,
            })
            .collect();
        Self {
            id,
            items,
            answer: None,
        }
    }

    /// Chooses (or, where several may be chosen, toggles) a choice.
    pub(crate) fn choose(&mut self, item: usize, choice: usize) {
        let Some(item) = self.items.get_mut(item) else {
            return;
        };
        if choice >= item.choices.len() {
            return;
        }
        item.written = None;
        for (i, c) in item.choices.iter_mut().enumerate() {
            c.chosen = match item.multiple {
                true => c.chosen ^ (i == choice),
                false => i == choice,
            };
        }
    }

    /// Answers the first question still open (or the last one) in the user's words.
    pub(crate) fn write(&mut self, text: &str) {
        let open = self.items.iter().position(|i| i.answer().is_none());
        let index = open.unwrap_or(self.items.len().saturating_sub(1));
        if let Some(item) = self.items.get_mut(index) {
            item.written = Some(text.to_owned());
            item.choices.iter_mut().for_each(|c| c.chosen = false);
        }
    }

    /// One answer per question, once every question has one.
    pub(crate) fn answers(&self) -> Option<Vec<String>> {
        self.items.iter().map(Item::answer).collect()
    }

    /// Whether choosing answers everything at once, without a button to press.
    pub(crate) fn immediate(&self) -> bool {
        self.items.len() == 1 && !self.items[0].multiple
    }
}

impl Item {
    fn answer(&self) -> Option<String> {
        if let Some(written) = &self.written {
            return Some(written.clone());
        }
        let chosen: Vec<_> = self
            .choices
            .iter()
            .filter(|c| c.chosen)
            .map(|c| c.label.as_str())
            .collect();
        (!chosen.is_empty()).then(|| chosen.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_code::question::{Choice as RawChoice, Question};

    fn question(text: &str, multiple: bool) -> Question {
        Question {
            header: String::new(),
            text: text.into(),
            multiple,
            choices: ["A", "B\u{202e}"]
                .map(|label| RawChoice {
                    label: label.into(),
                    description: String::new(),
                })
                .into(),
        }
    }

    #[test]
    fn answers_are_complete_or_nothing() {
        let mut q = Questions::new(
            Value::Null,
            vec![question("one", false), question("several", true)],
        );
        assert!(!q.immediate());
        q.choose(0, 0);
        q.choose(0, 1);
        assert_eq!(q.answers(), None, "the second is open");
        q.choose(1, 0);
        q.choose(1, 1);
        // Shown cleaned, answered as Claude wrote it.
        assert_eq!(q.items[0].choices[1].shown, "B\u{fffd}");
        assert_eq!(
            q.answers(),
            Some(vec!["B\u{202e}".into(), "A, B\u{202e}".into()])
        );
        q.choose(1, 0);
        q.choose(1, 1);
        assert_eq!(q.answers(), None, "toggled off again");
        q.choose(9, 9);
        q.choose(0, 9);
        assert!(q.items[0].choices[1].chosen);
    }

    #[test]
    fn a_written_answer_goes_to_the_first_open_question() {
        let mut q = Questions::new(
            Value::Null,
            vec![question("one", false), question("two", false)],
        );
        q.choose(0, 0);
        q.write("my own");
        assert_eq!(q.answers(), Some(vec!["A".into(), "my own".into()]));
        q.choose(1, 1);
        assert_eq!(q.answers().unwrap()[1], "B\u{202e}");
        assert!(Questions::new(Value::Null, vec![question("x", false)]).immediate());
    }
}
