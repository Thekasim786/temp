//! Setting up Knurl Agent from the panel: its provider, model, endpoint and key.
//!
//! - The key is handed to the agent program (`knurl-agent key set`), which keeps
//!   it in the system's credential store. It goes through a pipe: never as an
//!   argument (other programs can read those), never to a file or a log. The input
//!   it was typed into is masked and is replaced (history and all) once it is saved.
//! - Provider, model and endpoint go to the user's settings ([`launch::OwnConfig`]).
//! - Everything here that runs a program or touches the disk runs on a background
//!   thread; the form only checks what it can check instantly.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gpui::{AppContext, Context, Entity, SharedString, Subscription, Window};

use editor::Editor;

use super::launch::{self, OWN_BASE_URL, OWN_MODEL, OWN_PROVIDER, OwnConfig};

/// Longest key accepted from the form (the agent applies its own rules too).
const MAX_KEY: usize = 4096;
/// Longest message from the agent shown in the form.
const MAX_MESSAGE: usize = 300;

/// How a provider uses a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyUse {
    Required,
    /// A custom endpoint may be a local server without one.
    Optional,
    /// Runs on this computer.
    None,
}

pub(crate) struct Provider {
    pub id: &'static str,
    pub label: &'static str,
    pub key: KeyUse,
    /// Shown in the empty model input ("" for none).
    pub example_model: &'static str,
}

/// The providers in [`launch::PROVIDERS`] order, with what the form needs to know.
pub(crate) const PROVIDERS: &[Provider] = &[
    Provider {
        id: "anthropic",
        label: "Anthropic",
        key: KeyUse::Required,
        example_model: "claude-opus-5-6",
    },
    Provider {
        id: "openrouter",
        label: "OpenRouter",
        key: KeyUse::Required,
        example_model: "z-ai/glm-5.3",
    },
    Provider {
        id: "deepseek",
        label: "DeepSeek",
        key: KeyUse::Required,
        example_model: "deepseek-flash",
    },
    Provider {
        id: "ollama",
        label: "Ollama",
        key: KeyUse::None,
        example_model: "qwen3",
    },
    Provider {
        id: "custom",
        label: "Custom",
        key: KeyUse::Optional,
        example_model: "",
    },
];

pub(crate) fn provider(id: &str) -> &'static Provider {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .unwrap_or(&PROVIDERS[0])
}

/// Where keys are kept on this system, in words.
pub(crate) fn key_store_name() -> &'static str {
    if cfg!(windows) {
        "Windows Credential Manager"
    } else if cfg!(target_os = "macos") {
        "the macOS keychain"
    } else {
        "the system's Secret Service"
    }
}

/// The form, while it is open.
pub(crate) struct Setup {
    /// The agent program, which keeps the keys.
    pub program: PathBuf,
    pub provider: &'static str,
    pub model: Entity<Editor>,
    pub base_url: Entity<Editor>,
    /// Masked: never drawn, copied or handed to input methods.
    pub key: Entity<Editor>,
    /// Whether a key is saved for the chosen provider and endpoint; `None` while
    /// asking, or when the agent could not say.
    pub key_saved: Option<bool>,
    pub error: Option<SharedString>,
    pub saving: bool,
    /// Redraws the form as its inputs change (their placeholders come and go).
    _watching: Vec<Subscription>,
}

impl Setup {
    pub(crate) fn new<T: 'static>(
        program: PathBuf,
        config: &OwnConfig,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let provider = config
            .provider
            .as_deref()
            .filter(|p| launch::PROVIDERS.contains(p))
            .map_or(PROVIDERS[1].id, |p| provider(p).id);
        let model = cx.new(Editor::single_line);
        let base_url = cx.new(Editor::single_line);
        let key = cx.new(Editor::masked_line);
        if let Some(text) = &config.model {
            model.update(cx, |e, cx| e.set_text(text, window, cx));
        }
        if let Some(text) = &config.base_url {
            base_url.update(cx, |e, cx| e.set_text(text, window, cx));
        }
        let _watching = [&model, &base_url, &key]
            .into_iter()
            .map(|input| cx.observe(input, |_, _, cx| cx.notify()))
            .collect();
        Self {
            program,
            provider,
            model,
            base_url,
            key,
            key_saved: None,
            error: None,
            saving: false,
            _watching,
        }
    }

    /// A new, empty key input: the old one's text and undo history go with it.
    pub(crate) fn forget_key<T: 'static>(&mut self, cx: &mut Context<T>) {
        self.key = cx.new(Editor::masked_line);
        self._watching.truncate(2);
        self._watching
            .push(cx.observe(&self.key, |_, _, cx| cx.notify()));
    }

    /// The endpoint the key belongs to: the custom URL, for a custom provider.
    pub(crate) fn base_url_text(&self, cx: &gpui::App) -> Option<String> {
        (self.provider == "custom")
            .then(|| self.base_url.read(cx).text().trim().to_owned())
            .filter(|url| !url.is_empty())
    }

    /// What to save, checked; or what is wrong.
    pub(crate) fn checked(&self, cx: &gpui::App) -> Result<Choice, String> {
        let model = self.model.read(cx).text().trim().to_owned();
        launch::check_model(&model)?;
        let base_url = self.base_url_text(cx);
        match (&base_url, self.provider) {
            (Some(url), "custom") => launch::check_base_url(url)?,
            (None, "custom") => return Err("Enter the endpoint's address.".into()),
            _ => {}
        }
        let key = self.key.read(cx).text();
        let key = key.trim();
        let uses = provider(self.provider).key;
        let key = if key.is_empty() || uses == KeyUse::None {
            if uses == KeyUse::Required && self.key_saved == Some(false) {
                return Err("Enter the API key.".into());
            }
            None
        } else {
            // A line break would end the key early on the way to the agent.
            if key.len() > MAX_KEY || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err("That is not an API key: it has spaces or line breaks.".into());
            }
            Some(key.to_owned())
        };
        Ok(Choice {
            provider: self.provider,
            model,
            base_url,
            key,
        })
    }
}

/// A checked setup, ready to save.
pub(crate) struct Choice {
    pub provider: &'static str,
    pub model: String,
    pub base_url: Option<String>,
    /// A new key to save; `None` keeps the saved one.
    pub key: Option<String>,
}

impl std::fmt::Debug for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the key itself, even in a debug print.
        f.debug_struct("Choice")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("key", &self.key.as_ref().map(|_| "(hidden)"))
            .finish()
    }
}

fn key_command(program: &Path, action: &str, provider: &str, base_url: Option<&str>) -> Command {
    let mut command = Command::new(program);
    command.args(["key", action, "--provider", provider]);
    if let Some(url) = base_url {
        command.args(["--base-url", url]);
    }
    procs::configure(&mut command);
    command
}

/// Asks the agent whether a key is saved: `Some(true)` or `Some(false)`, or `None`
/// when it cannot tell (no key is used, or the program failed). Blocking.
pub(crate) fn key_saved(program: &Path, id: &str, base_url: Option<&str>) -> Option<bool> {
    if provider(id).key == KeyUse::None {
        return None;
    }
    let status = key_command(program, "status", id, base_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(4) => Some(false),
        _ => None,
    }
}

/// Saves `choice`: the key through the agent program first (so a refused key
/// changes nothing), then the settings. Blocking.
pub(crate) fn save(program: &Path, choice: Choice) -> Result<(), String> {
    if let Some(key) = &choice.key {
        save_key(program, choice.provider, choice.base_url.as_deref(), key)?;
    }
    settings::Settings::update(|s| {
        s.other.insert(OWN_PROVIDER.into(), choice.provider.into());
        s.other
            .insert(OWN_MODEL.into(), choice.model.clone().into());
        match &choice.base_url {
            Some(url) => s.other.insert(OWN_BASE_URL.into(), url.clone().into()),
            None => s.other.remove(OWN_BASE_URL),
        };
    })
    .map_err(|e| format!("The settings could not be saved: {e:#}"))
}

fn save_key(
    program: &Path,
    provider: &str,
    base_url: Option<&str>,
    key: &str,
) -> Result<(), String> {
    let mut child = key_command(program, "set", provider, base_url)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("knurl-agent could not be started: {e}."))?;
    // One line, then end of input; the pipe is closed when `stdin` is dropped.
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin
            .write_all(key.as_bytes())
            .and_then(|()| stdin.write_all(b"\n")),
        None => Err(std::io::Error::other("no input pipe")),
    };
    let output = child
        .wait_with_output()
        .map_err(|e| format!("knurl-agent did not finish: {e}."))?;
    if output.status.success() && written.is_ok() {
        return Ok(());
    }
    Err(agent_message(&output.stderr).unwrap_or_else(|| "The key was not saved.".to_owned()))
}

/// The agent's own explanation: its last line of error output, without its name,
/// cleaned of control characters and bounded.
fn agent_message(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let line = line.strip_prefix("knurl-agent:").unwrap_or(line).trim();
    Some(
        line.chars()
            .filter(|c| !c.is_control())
            .take(MAX_MESSAGE)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_lists_exactly_the_agents_providers() {
        let ids: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
        assert_eq!(ids, launch::PROVIDERS);
        assert_eq!(provider("ollama").key, KeyUse::None);
        assert_eq!(provider("unknown").id, PROVIDERS[0].id);
    }

    #[test]
    fn agent_errors_are_shown_cleanly() {
        assert_eq!(
            agent_message(b"knurl-agent: The key is too long.\r\n").as_deref(),
            Some("The key is too long.")
        );
        assert_eq!(
            agent_message(b"first\nknurl-agent: bad \x1b[31mkey\n\n").as_deref(),
            Some("bad [31mkey")
        );
        assert_eq!(agent_message(b" \n"), None);
        assert_eq!(
            agent_message("x".repeat(1000).as_bytes()).unwrap().len(),
            MAX_MESSAGE
        );
    }

    #[test]
    fn a_choice_never_prints_its_key() {
        let choice = Choice {
            provider: "openrouter",
            model: "m".into(),
            base_url: None,
            key: Some("sk-secret-value".into()),
        };
        let printed = format!("{choice:?}");
        assert!(!printed.contains("sk-secret"), "{printed}");
        assert!(printed.contains("(hidden)"));
    }
}
