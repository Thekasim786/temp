//! Passes the questions of Vue's server on to TypeScript's (see [`lsp::vue`]). Each gets an
//! answer, "nothing" if need be: Vue's server waits for it with everything else.

use gpui::Context;
use lsp::Client;
use lsp::vue::{self, Question};
use serde_json::Value;

use super::{Kind, LanguageServers, Program, ServerState, Sought};

/// Most questions that wait for TypeScript's server to start.
const MAX_WAITING: usize = 256;

/// What can be done with a question now.
enum Way {
    Ask(Client),
    /// TypeScript's server is being looked for, or starts.
    Wait,
    /// There is none.
    Nobody,
}

impl Sought {
    /// Finds TypeScript's server, to run with the plugin that Vue's brought.
    pub(super) fn find_for_vue(self, vue: &Sought) -> Option<Program> {
        let vue = jsonrpc::process::find_program(&vue.program)?;
        let options = vue::typescript_options(&vue);
        let mut found = self.find()?;
        if let Program::Installed { options: own, .. } = &mut found {
            *own = Some(options?);
        }
        Some(found)
    }
}

impl LanguageServers {
    pub(super) fn vue_question(&mut self, id: u64, params: Value, cx: &mut Context<Self>) {
        if self.server(id).is_none_or(|s| s.spec.id != vue::SERVER) {
            return;
        }
        match Question::read(params) {
            Ok(question) if self.questions.len() < MAX_WAITING => {
                self.questions.push((id, question));
                self.pass_questions(cx);
            }
            Ok(Question { id: question, .. }) | Err(Some(question)) => {
                self.answer_vue(id, question, Value::Null);
            }
            Err(None) => {}
        }
    }

    /// Asks the questions that wait, if TypeScript's server runs by now.
    pub(super) fn pass_questions(&mut self, cx: &mut Context<Self>) {
        for (id, question) in std::mem::take(&mut self.questions) {
            match self.way_to_typescript(id) {
                Way::Wait => self.questions.push((id, question)),
                Way::Nobody => {
                    self.answer_vue(id, question.id, Value::Null);
                    let words = "Only templates and styles of Vue files are looked at: \
                                 TypeScript's language server does not run for them. If it is \
                                 not installed, \"npm install -g typescript-language-server\" \
                                 does that; then restart the language server.";
                    self.complain(id, words.into(), Kind::Warning, cx);
                }
                Way::Ask(typescript) => {
                    let request = typescript
                        .request_raw::<Value>("workspace/executeCommand", question.command());
                    cx.spawn(async move |this, cx| {
                        let returned = request.await.unwrap_or_default();
                        this.update(cx, |this, _| this.answer_vue(id, question.id, returned))
                            .ok();
                    })
                    .detach();
                }
            }
        }
    }

    fn way_to_typescript(&self, vue: u64) -> Way {
        let Some(server) = self.server(vue) else {
            return Way::Nobody;
        };
        let docs = || server.docs.iter().filter_map(|id| self.docs.get(id));
        let typescript = docs()
            .flat_map(|doc| &doc.beside)
            .filter_map(|id| self.server(*id))
            .find(|s| s.spec.id == vue::TYPESCRIPT);
        match typescript.map(|s| &s.state) {
            Some(ServerState::Running {
                client, features, ..
            }) if features.commands.iter().any(|c| c == vue::ASK) => Way::Ask(client.clone()),
            Some(ServerState::Starting) => Way::Wait,
            Some(_) => Way::Nobody,
            None if docs().any(|doc| !doc.looked) => Way::Wait,
            None => Way::Nobody,
        }
    }

    fn answer_vue(&self, id: u64, question: Value, returned: Value) {
        if let Some(ServerState::Running { client, .. }) = self.server(id).map(|s| &s.state) {
            let _ = client.notify_raw(vue::ANSWER, vue::answer(question, returned));
        }
    }
}
