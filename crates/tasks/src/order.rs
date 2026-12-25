//! The order a task and the ones it depends on run in.

use std::collections::HashMap;

use crate::Task;

/// Most tasks one run may start.
const MAX_STEPS: usize = 100;

/// One task to run, once the ones before it are done.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub task: Task,
    /// The steps (by index, always lower than its own) that must be done first.
    pub after: Vec<usize>,
}

/// The steps for running the task `label`; it is the last one. Each task runs once,
/// however many depend on it.
pub fn plan(label: &str, tasks: &[Task]) -> Result<Vec<Step>, String> {
    let mut planner = Planner {
        tasks: tasks.iter().map(|t| (t.label.as_str(), t)).rev().collect(),
        steps: Vec::new(),
        planned: HashMap::new(),
        open: Vec::new(),
    };
    planner.visit(label, &[])?;
    Ok(planner.steps)
}

struct Planner<'a> {
    tasks: HashMap<&'a str, &'a Task>,
    steps: Vec<Step>,
    planned: HashMap<&'a str, usize>,
    /// The tasks being planned, each depending on the next.
    open: Vec<&'a str>,
}

impl<'a> Planner<'a> {
    /// Plans `label` to run after the steps `before`, and returns its step.
    fn visit(&mut self, label: &str, before: &[usize]) -> Result<usize, String> {
        let Some((&label, &task)) = self.tasks.get_key_value(label) else {
            return Err(match self.open.last() {
                Some(parent) => format!("“{parent}” depends on “{label}”, which does not exist."),
                None => format!("There is no task “{label}”."),
            });
        };
        if let Some(&step) = self.planned.get(label) {
            return Ok(step);
        }
        if self.open.contains(&label) {
            return Err(format!("“{label}” depends on itself."));
        }
        if self.open.len() + self.steps.len() >= MAX_STEPS {
            return Err(format!(
                "“{label}” would start more than {MAX_STEPS} tasks."
            ));
        }
        self.open.push(label);
        let mut waiting = before.to_vec();
        let mut after = before.to_vec();
        for dependency in &task.depends_on {
            let step = self.visit(dependency, &waiting)?;
            after.push(step);
            if task.in_sequence {
                waiting.push(step);
            }
        }
        self.open.pop();
        after.sort_unstable();
        after.dedup();
        self.steps.push(Step {
            task: task.clone(),
            after,
        });
        self.planned.insert(label, self.steps.len() - 1);
        Ok(self.steps.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks(text: &str) -> Vec<Task> {
        crate::parse(&format!("{{\"tasks\": [{text}]}}"))
            .unwrap()
            .tasks
    }

    fn shown(steps: &[Step]) -> Vec<(&str, Vec<usize>)> {
        steps
            .iter()
            .map(|s| (s.task.label.as_str(), s.after.clone()))
            .collect()
    }

    #[test]
    fn dependencies_run_first_and_once() {
        let list = tasks(
            r#"{"label": "all", "command": "x", "dependsOn": ["a", "b"]},
               {"label": "a", "command": "x", "dependsOn": "base"},
               {"label": "b", "command": "x", "dependsOn": "base"},
               {"label": "base", "command": "x"}, {"label": "other", "command": "x"}"#,
        );
        assert_eq!(
            shown(&plan("all", &list).unwrap()),
            [
                ("base", vec![]),
                ("a", vec![0]),
                ("b", vec![0]),
                ("all", vec![1, 2])
            ]
        );
    }

    #[test]
    fn a_sequence_waits_for_each_with_all_it_needs() {
        let list = tasks(
            r#"{"label": "all", "dependsOn": ["a", "b"], "dependsOrder": "sequence"},
               {"label": "a", "command": "x"},
               {"label": "b", "command": "x", "dependsOn": "c"}, {"label": "c", "command": "x"}"#,
        );
        assert_eq!(
            shown(&plan("all", &list).unwrap()),
            [
                ("a", vec![]),
                ("c", vec![0]),
                ("b", vec![0, 1]),
                ("all", vec![0, 2])
            ]
        );
    }

    #[test]
    fn circles_and_missing_tasks_are_refused() {
        let list = tasks(
            r#"{"label": "a", "command": "x", "dependsOn": "b"}, {"label": "b", "command": "x", "dependsOn": "a"},
               {"label": "c", "command": "x", "dependsOn": "gone"}"#,
        );
        assert!(plan("a", &list).unwrap_err().contains("itself"));
        assert!(plan("c", &list).unwrap_err().contains("does not exist"));
        assert!(plan("z", &list).unwrap_err().contains("no task"));
        let chain: Vec<String> = (0..200)
            .map(|i| {
                format!(
                    r#"{{"label": "{i}", "command": "x", "dependsOn": "{}"}}"#,
                    i + 1
                )
            })
            .collect();
        assert!(
            plan("0", &tasks(&chain.join(",")))
                .unwrap_err()
                .contains("more than")
        );
    }
}
