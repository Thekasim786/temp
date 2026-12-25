//! Claude's questions to the user (its `AskUserQuestion` tool): a few questions with
//! options to choose from. They arrive as a permission prompt for the tool and are
//! answered by allowing it with the answers filled in.

use serde_json::{Map, Value};

use crate::tools::cut;

pub const TOOL: &str = "AskUserQuestion";
const MAX_QUESTIONS: usize = 8;
const MAX_CHOICES: usize = 12;
const MAX_TEXT: usize = 2000;

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// A few words naming it, or empty.
    pub header: String,
    pub text: String,
    /// Whether several choices may be made.
    pub multiple: bool,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

fn raw_questions(input: &Value) -> &[Value] {
    input
        .get("questions")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The questions in the tool's input. `None` if any of them cannot be shown whole:
/// an answer to half a question would mislead Claude.
pub(crate) fn read(input: &Value) -> Option<Vec<Question>> {
    let raw = raw_questions(input);
    if raw.is_empty() || raw.len() > MAX_QUESTIONS {
        return None;
    }
    raw.iter()
        .map(|q| {
            let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
            let choices = q.get("options").and_then(Value::as_array)?;
            if choices.len() > MAX_CHOICES {
                return None;
            }
            Some(Question {
                header: cut(&text(q, "header").unwrap_or_default(), 100).to_owned(),
                text: text(q, "question").filter(|t| !t.is_empty() && t.len() <= MAX_TEXT)?,
                multiple: q.get("multiSelect") == Some(&Value::Bool(true)),
                choices: choices
                    .iter()
                    .map(|c| {
                        Some(Choice {
                            label: text(c, "label")
                                .filter(|t| !t.is_empty() && t.len() <= MAX_TEXT)?,
                            description: cut(&text(c, "description").unwrap_or_default(), MAX_TEXT)
                                .to_owned(),
                        })
                    })
                    .collect::<Option<_>>()?,
            })
        })
        .collect()
}

/// The tool's input with the answers, one per question in order.
pub(crate) fn answered(mut input: Value, answers: &[String]) -> Value {
    let answers: Map<String, Value> = raw_questions(&input)
        .iter()
        .zip(answers)
        .filter_map(|(q, a)| {
            let question = q.get("question")?.as_str()?;
            Some((question.to_owned(), Value::String(a.clone())))
        })
        .collect();
    if let Some(input) = input.as_object_mut() {
        input.insert("answers".into(), Value::Object(answers));
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input() -> Value {
        json!({"questions": [
            {"question": "Which one?", "header": "Pick", "multiSelect": false,
             "options": [{"label": "A", "description": "first"}, {"label": "B"}]},
            {"question": "What else?", "multiSelect": true, "options": [{"label": "C"}]}
        ]})
    }

    #[test]
    fn questions_are_read_and_answered() {
        let questions = read(&input()).unwrap();
        assert_eq!(questions[0].header, "Pick");
        assert_eq!(questions[0].choices[0].description, "first");
        assert!(!questions[0].multiple && questions[1].multiple);
        let answer = answered(input(), &["A".into(), "C".into()]);
        assert_eq!(
            answer["answers"],
            json!({"Which one?": "A", "What else?": "C"})
        );
        assert_eq!(answer["questions"], input()["questions"], "kept as it was");
    }

    #[test]
    fn questions_that_cannot_be_shown_whole_are_not_shown() {
        assert_eq!(read(&json!({})), None);
        assert_eq!(read(&json!({"questions": []})), None);
        assert_eq!(read(&json!({"questions": [{"question": "x"}]})), None);
        assert_eq!(
            read(
                &json!({"questions": [{"question": "x", "options": [{"description": "no label"}]}]})
            ),
            None
        );
        let many = vec![json!({"label": "a"}); MAX_CHOICES + 1];
        assert_eq!(
            read(&json!({"questions": [{"question": "x", "options": many}]})),
            None
        );
    }
}
