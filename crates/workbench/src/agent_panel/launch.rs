//! Which agents the panel can start: the known ones ([`KNOWN`]) found on PATH,
//! changed or added by the user's settings:
//!
//! ```json
//! "agent.servers": {
//!     "opencode": { "command": "C:\\tools\\opencode.exe" },
//!     "my-agent": { "name": "My Agent", "command": "my-agent", "args": ["--acp"],
//!                   "env": { "MY_AGENT_LOG": "debug" } }
//! }
//! ```
//!
//! Only the user's own settings file is read (never a file inside the project), so a
//! repository cannot choose a program to run. Every value is checked and bounded;
//! an entry with a problem is listed with that problem instead of being started.
//! Finding programs touches the disk, so [`resolve`] runs on a background thread.
//!
//! Claude Code is driven natively (the `claude_code` crate); every other agent speaks
//! ACP. For Claude Code, `args` from settings are added after the protocol's own
//! (`"args": ["--model", "sonnet"]`).
//!
//! Knurl's own agent is `knurl-agent acp`, found next to the editor first
//! (the installer puts both in one folder, so their versions match). It needs a
//! provider and a model, which the panel's setup form writes ([`OwnConfig`]):
//!
//! ```json
//! "agent.knurl.provider": "openrouter",
//! "agent.knurl.model": "deepseek/deepseek-chat",
//! "agent.knurl.baseUrl": "https://..."    // custom providers only
//! ```
//!
//! Its key is kept by the agent program itself (`knurl-agent key set`), in the
//! system's credential store; the editor never stores it.

use std::path::{Path, PathBuf};

use gpui::SharedString;
use serde_json::{Map, Value};

/// Agents added in settings that are listed.
const MAX_CUSTOM: usize = 16;
const MAX_ID: usize = 64;
const MAX_NAME: usize = 64;
const MAX_ARGS: usize = 64;
const MAX_ARG: usize = 4096;
const MAX_ENV: usize = 64;
const MAX_ENV_KEY: usize = 256;
const MAX_ENV_VALUE: usize = 32 * 1024;

/// How the editor talks to an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protocol {
    /// The Agent Client Protocol.
    Acp,
    /// Claude Code's own stream-json interface.
    ClaudeCode,
}

/// Arguments an agent takes from the user's settings, placed after its fixed ones;
/// or what is missing before it can start. Given the settings and the `args` the user
/// set for it.
pub(crate) type SettingsArgs = fn(&Map<String, Value>, &[String]) -> Result<Vec<String>, String>;

/// An agent the editor knows how to start. Each is a program the user installs
/// themselves (like a language server); the editor never downloads one.
pub(crate) struct Known {
    /// Stable identifier, used in settings (`agent.servers.<id>`).
    pub id: &'static str,
    pub name: &'static str,
    /// The program, looked up on PATH.
    pub program: &'static str,
    /// Default arguments; `args` in settings replaces them.
    pub args: &'static [&'static str],
    /// Arguments always given first; `args` in settings follow them.
    pub fixed_args: &'static [&'static str],
    pub protocol: Protocol,
    /// Looked for in the editor's own folder before PATH (shipped with the editor).
    pub beside_editor: bool,
    /// Where else its installer puts it, relative to the home folder.
    pub home_locations: &'static [&'static str],
    /// Looks for it elsewhere under the home folder (inside an editor's extensions).
    pub find_in_home: Option<fn(&Path) -> Option<PathBuf>>,
    /// How to install it and sign in, shown when it is not found.
    pub install: &'static str,
    /// Arguments from settings of its own (see [`SettingsArgs`]).
    pub settings_args: Option<SettingsArgs>,
}

pub(crate) const KNOWN: &[Known] = &[
    Known {
        id: "knurl",
        name: "Knurl Agent",
        program: "knurl-agent",
        args: &[],
        fixed_args: &["acp"],
        protocol: Protocol::Acp,
        beside_editor: true,
        settings_args: Some(own_agent_args),
        home_locations: &[],
        find_in_home: None,
        install: "It comes with the editor; build it with `cargo build --release -p agent-cli` when running from source.",
    },
    Known {
        id: "claude-code",
        name: "Claude Code",
        program: claude_code::PROGRAM,
        args: &[],
        protocol: Protocol::ClaudeCode,
        fixed_args: &[],
        beside_editor: false,
        settings_args: None,
        home_locations: claude_code::HOME_LOCATIONS,
        // The extension's own copy, signed in with the extension's account.
        find_in_home: Some(claude_code::find_in_vscode),
        install: "Install Claude Code (see code.claude.com) or its VS Code extension. If you are not signed in yet, this panel asks you to when it starts.",
    },
    Known {
        id: "claude-code-acp",
        name: "Claude Code (ACP adapter)",
        program: "claude-agent-acp",
        args: &[],
        protocol: Protocol::Acp,
        fixed_args: &[],
        beside_editor: false,
        settings_args: None,
        home_locations: &[],
        find_in_home: None,
        install: "npm install -g @agentclientprotocol/claude-agent-acp, then sign in to Claude Code once by running `claude` in a terminal. The Claude Code entry above needs no adapter.",
    },
    Known {
        id: "opencode",
        name: "OpenCode",
        program: "opencode",
        args: &["acp"],
        protocol: Protocol::Acp,
        fixed_args: &[],
        beside_editor: false,
        settings_args: None,
        home_locations: &[],
        find_in_home: None,
        install: "Install OpenCode from opencode.ai, then sign in to a provider once with `opencode auth login`.",
    },
    Known {
        id: "gemini",
        name: "Gemini CLI",
        program: "gemini",
        args: &["--acp"],
        protocol: Protocol::Acp,
        fixed_args: &[],
        beside_editor: false,
        settings_args: None,
        home_locations: &[],
        find_in_home: None,
        install: "npm install -g @google/gemini-cli, then sign in once by running `gemini` in a terminal.",
    },
    Known {
        id: "codex",
        name: "Codex",
        program: "codex-acp",
        args: &[],
        protocol: Protocol::Acp,
        fixed_args: &[],
        beside_editor: false,
        settings_args: None,
        home_locations: &[],
        find_in_home: None,
        install: "npm install -g @agentclientprotocol/codex-acp, then sign in to Codex once by running `codex` in a terminal.",
    },
];

/// The providers Knurl's agent knows (`knurl-agent --help`), in the order
/// the setup form lists them.
pub(crate) const PROVIDERS: &[&str] = &["anthropic", "openrouter", "deepseek", "ollama", "custom"];

pub(crate) const OWN_PROVIDER: &str = "agent.knurl.provider";
pub(crate) const OWN_MODEL: &str = "agent.knurl.model";
pub(crate) const OWN_BASE_URL: &str = "agent.knurl.baseUrl";
/// Limits of our agent: the model's context window (for a model it does not know) and
/// the most a conversation may cost, in dollars.
const OWN_CONTEXT_WINDOW: &str = "agent.knurl.contextWindow";
const OWN_MAX_COST: &str = "agent.knurl.maxCost";
/// Longest model ID, as the agent accepts it.
const MAX_MODEL: usize = 200;

/// Knurl Agent's settings, as they are (not yet checked).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OwnConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    /// As written; checked with the rest.
    pub context_window: Option<Value>,
    pub max_cost: Option<Value>,
}

impl OwnConfig {
    pub(crate) fn read(settings: &Map<String, Value>) -> Self {
        let text = |key: &str| {
            settings
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Self {
            provider: text(OWN_PROVIDER),
            model: text(OWN_MODEL),
            base_url: text(OWN_BASE_URL),
            context_window: settings.get(OWN_CONTEXT_WINDOW).cloned(),
            max_cost: settings.get(OWN_MAX_COST).cloned(),
        }
    }

    /// The agent's arguments for this setup, or what is wrong with it. `None` when
    /// nothing is set.
    pub(crate) fn args(&self) -> Option<Result<Vec<String>, String>> {
        if self.provider.is_none() && self.model.is_none() {
            return None;
        }
        Some(self.checked())
    }

    fn checked(&self) -> Result<Vec<String>, String> {
        let provider = self.provider.as_deref().unwrap_or_default();
        if !PROVIDERS.contains(&provider) {
            return Err(format!(
                "{OWN_PROVIDER} must be one of: {}.",
                PROVIDERS.join(", ")
            ));
        }
        let model = self.model.as_deref().unwrap_or_default();
        check_model(model)?;
        let mut args = vec![
            "--provider".to_owned(),
            provider.to_owned(),
            "--model".to_owned(),
            model.to_owned(),
        ];
        match (provider, self.base_url.as_deref()) {
            ("custom", Some(url)) => {
                check_base_url(url)?;
                args.extend(["--base-url".to_owned(), url.to_owned()]);
            }
            ("custom", None) => return Err(format!("A custom provider needs {OWN_BASE_URL}.")),
            // A preset's key only ever goes to the preset's own address.
            (_, Some(_)) => return Err(format!("{OWN_BASE_URL} is only for the custom provider.")),
            (_, None) => {}
        }
        if let Some(value) = &self.context_window {
            let tokens = value
                .as_u64()
                .filter(|n| (2_048..=100_000_000).contains(n))
                .ok_or_else(|| {
                    format!("{OWN_CONTEXT_WINDOW} must be a number of tokens, 2048 or more.")
                })?;
            args.extend(["--context-window".to_owned(), tokens.to_string()]);
        }
        if let Some(value) = &self.max_cost {
            let dollars = value
                .as_f64()
                .filter(|d| *d > 0.0 && *d <= 1e6)
                .ok_or_else(|| {
                    format!("{OWN_MAX_COST} must be an amount in dollars above 0, such as 2.5.")
                })?;
            args.extend(["--max-cost".to_owned(), dollars.to_string()]);
        }
        Ok(args)
    }
}

/// A model ID as the agent accepts it: visible ASCII, no spaces, at most 200 bytes.
pub(crate) fn check_model(model: &str) -> Result<(), String> {
    if model.is_empty() {
        return Err("Choose a model.".into());
    }
    if model.len() > MAX_MODEL || !model.chars().all(|c| c.is_ascii_graphic()) {
        return Err("A model ID is up to 200 visible characters, without spaces.".into());
    }
    Ok(())
}

/// A custom endpoint: `https`, or plain `http` only on this computer (as the agent
/// requires; checked again there).
pub(crate) fn check_base_url(text: &str) -> Result<(), String> {
    let url = url::Url::parse(text).map_err(|_| format!("\"{text}\" is not a web address."))?;
    let local = match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("The address has no host.".into()),
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if local => Ok(()),
        _ => Err("Use an https address (plain http only for this computer).".into()),
    }
}

const OWN_AGENT_SETUP: &str = "Not set up yet: choose a provider and a model.";

/// Knurl Agent's provider and model, from its own settings or from `args`
/// (`--provider` / `--model`, as on its command line), but not both.
fn own_agent_args(settings: &Map<String, Value>, args: &[String]) -> Result<Vec<String>, String> {
    let has = |short: &str, long: &str| {
        args.iter().any(|a| {
            a == short || a == long || a.strip_prefix(long).is_some_and(|v| v.starts_with('='))
        })
    };
    let in_args = has("-p", "--provider") || has("-m", "--model");
    match OwnConfig::read(settings).args() {
        Some(_) if in_args => Err(format!(
            "The provider and model are set twice: in {OWN_PROVIDER} and in agent.servers.knurl.args. Keep one."
        )),
        Some(result) => result,
        None if has("-p", "--provider") && has("-m", "--model") => Ok(Vec::new()),
        None => Err(OWN_AGENT_SETUP.into()),
    }
}

fn known(id: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.id == id)
}

/// An agent the panel lists.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Launch {
    pub id: SharedString,
    pub name: SharedString,
    pub protocol: Protocol,
    /// The program found, or `None` (not installed, or a problem).
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Why it cannot be started: how to install it, or what is wrong in settings.
    pub problem: Option<SharedString>,
}

impl Launch {
    /// Found, and nothing stands in the way.
    pub(crate) fn startable(&self) -> bool {
        self.program.is_some() && self.problem.is_none()
    }
}

/// The agents to list, from `settings` (the user's settings, `agent.servers.*` keys
/// included) and PATH as found by `find`; `home` is the user's home folder and
/// `editor_dir` the folder of the editor's own program.
pub(crate) fn resolve(
    settings: &Map<String, Value>,
    home: Option<&Path>,
    editor_dir: Option<&Path>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Launch> {
    let config = lsp::config::section(settings, "agent.servers");
    let config = config.as_object();
    let entry = |id: &str| config.and_then(|c| c.get(id));
    let mut out = Vec::new();
    for spec in KNOWN {
        let overrides = entry(spec.id);
        if overrides.and_then(|o| o.get("enabled")) == Some(&Value::Bool(false)) {
            continue;
        }
        let mut launch = Launch {
            id: spec.id.into(),
            name: spec.name.into(),
            protocol: spec.protocol,
            program: None,
            args: spec.args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            problem: None,
        };
        let command = match overrides {
            Some(o) => configure(&mut launch, o),
            None => Ok(None),
        };
        match command {
            Err(problem) => launch.problem = Some(problem.into()),
            Ok(command) => {
                launch.program = match command {
                    Some(command) => find(command),
                    None => spec
                        .beside_editor
                        .then_some(editor_dir)
                        .flatten()
                        .and_then(|dir| {
                            let name = format!("{}{}", spec.program, std::env::consts::EXE_SUFFIX);
                            find(&dir.join(name).to_string_lossy())
                        })
                        .or_else(|| find(spec.program))
                        .or_else(|| {
                            let home = home?;
                            spec.home_locations
                                .iter()
                                .find_map(|relative| find(&home.join(relative).to_string_lossy()))
                                .or_else(|| spec.find_in_home.and_then(|look| look(home)))
                        }),
                };
                let command = command.unwrap_or(spec.program);
                if launch.program.is_none() {
                    launch.problem = Some(if command == spec.program {
                        format!("Not installed. {}", spec.install).into()
                    } else {
                        format!("{command} was not found.").into()
                    });
                }
            }
        }
        // Found or not, its own settings say what they lack (the setup form needs
        // the program even when it cannot start yet).
        let mut first: Vec<String> = spec.fixed_args.iter().map(|a| a.to_string()).collect();
        if let Some(from_settings) = spec.settings_args {
            match from_settings(settings, &launch.args) {
                Ok(args) => first.extend(args),
                Err(problem) if launch.problem.is_none() => launch.problem = Some(problem.into()),
                Err(_) => {}
            }
        }
        // Its plugins are where the editor's are.
        if spec.beside_editor
            && let Some(folder) = ::settings::chosen_config_dir()
        {
            first.push(::settings::USER_DATA_DIR.into());
            first.push(folder.to_string_lossy().into_owned());
        }
        launch.args.splice(0..0, first);
        out.push(launch);
    }

    let custom = config
        .into_iter()
        .flatten()
        .filter(|(id, _)| known(id).is_none())
        .take(MAX_CUSTOM);
    for (id, value) in custom {
        if value.get("enabled") == Some(&Value::Bool(false)) {
            continue;
        }
        let shown_id: String = id.chars().take(MAX_ID).collect();
        let mut launch = Launch {
            id: shown_id.clone().into(),
            name: shown_id.into(),
            protocol: Protocol::Acp,
            program: None,
            args: Vec::new(),
            env: Vec::new(),
            problem: None,
        };
        let valid_id = !id.is_empty()
            && id.len() <= MAX_ID
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        let result = if valid_id {
            configure(&mut launch, value)
        } else {
            Err(format!(
                "\"{}\" is not a valid agent id: use letters, digits, - and _.",
                launch.id
            ))
        };
        match result {
            Err(problem) => launch.problem = Some(problem.into()),
            Ok(None) => {
                launch.problem = Some("Set \"command\" to the program that starts it.".into())
            }
            Ok(Some(command)) => {
                launch.program = find(command);
                if launch.program.is_none() {
                    launch.problem = Some(format!("{command} was not found.").into());
                }
            }
        }
        out.push(launch);
    }
    out
}

/// Applies one agent's settings (`name`, `args`, `env`) to `launch`; returns its
/// `command`, if set.
fn configure<'a>(launch: &mut Launch, value: &'a Value) -> Result<Option<&'a str>, String> {
    let Some(object) = value.as_object() else {
        return Err("Its settings must be an object.".into());
    };
    if let Some(name) = object.get("name") {
        let name = name
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .ok_or("\"name\" must be text.")?;
        launch.name = super::timeline::clean_title(name)
            .chars()
            .take(MAX_NAME)
            .collect::<String>()
            .into();
    }
    let command = match object.get("command") {
        None => None,
        Some(Value::String(c)) if !c.is_empty() && c.len() <= MAX_ARG && !c.contains('\0') => {
            Some(c.as_str())
        }
        Some(_) => return Err("\"command\" must be a program name or path.".into()),
    };
    if let Some(args) = object.get("args") {
        let list = args.as_array().ok_or("\"args\" must be a list of text.")?;
        if list.len() > MAX_ARGS {
            return Err(format!("\"args\" has more than {MAX_ARGS} items."));
        }
        launch.args = list
            .iter()
            .map(|a| match a.as_str() {
                Some(a) if a.len() <= MAX_ARG && !a.contains('\0') => Ok(a.to_string()),
                _ => Err("Every item of \"args\" must be text (at most 4096 bytes).".to_string()),
            })
            .collect::<Result<_, _>>()?;
    }
    if let Some(env) = object.get("env") {
        let map = env
            .as_object()
            .ok_or("\"env\" must be an object of names and values.")?;
        if map.len() > MAX_ENV {
            return Err(format!("\"env\" has more than {MAX_ENV} variables."));
        }
        launch.env = map
            .iter()
            .map(|(k, v)| {
                let key_ok = !k.is_empty() && k.len() <= MAX_ENV_KEY && !k.contains(['=', '\0']);
                match v.as_str() {
                    Some(v) if key_ok && v.len() <= MAX_ENV_VALUE && !v.contains('\0') => {
                        Ok((k.clone(), v.to_string()))
                    }
                    _ => Err(format!(
                        "\"env\": \"{}\" is not a valid variable.",
                        clean_key(k)
                    )),
                }
            })
            .collect::<Result<_, _>>()?;
    }
    Ok(command)
}

fn clean_key(key: &str) -> String {
    super::timeline::clean_title(key)
        .chars()
        .take(MAX_ENV_KEY)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn found(name: &str) -> Option<PathBuf> {
        matches!(name, "opencode" | "my-agent" | "C:/x/claude.exe").then(|| PathBuf::from(name))
    }

    #[test]
    fn ids_are_unique_and_settings_safe() {
        for (i, agent) in KNOWN.iter().enumerate() {
            assert!(
                agent
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'-'),
                "{}",
                agent.id
            );
            assert!(KNOWN[i + 1..].iter().all(|other| other.id != agent.id));
        }
    }

    #[test]
    fn claude_code_is_also_found_where_its_installer_puts_it() {
        let home = Path::new("/home/me");
        let installed = home.join(claude_code::HOME_LOCATIONS[0]);
        let installed_text = installed.to_string_lossy().into_owned();
        let list = resolve(&Map::new(), Some(home), None, |name| {
            (name == installed_text).then(|| PathBuf::from(name))
        });
        let claude = list.iter().find(|l| l.id == "claude-code").unwrap();
        assert_eq!(claude.protocol, Protocol::ClaudeCode);
        assert_eq!(claude.program.as_deref(), Some(installed.as_path()));
        assert!(claude.problem.is_none());
    }

    #[test]
    fn known_agents_are_found_or_explain_how_to_install() {
        let list = resolve(&Map::new(), None, None, found);
        assert_eq!(list.len(), KNOWN.len());
        let opencode = list.iter().find(|l| l.id == "opencode").unwrap();
        assert_eq!(opencode.program.as_deref(), Some("opencode".as_ref()));
        assert_eq!(opencode.args, ["acp"]);
        assert!(opencode.problem.is_none());
        let claude = list.iter().find(|l| l.id == "claude-code").unwrap();
        assert!(claude.program.is_none());
        assert!(
            claude
                .problem
                .as_ref()
                .unwrap()
                .starts_with("Not installed.")
        );
    }

    #[test]
    fn settings_change_add_and_turn_off_agents() {
        // Both spellings: nested objects and dotted keys.
        let s = settings(json!({
            "agent.servers": {
                "claude-code": { "command": "C:/x/claude.exe", "env": { "DEBUG": "1" } },
                "gemini": { "enabled": false },
                "my-agent": { "name": "Mine", "command": "my-agent", "args": ["--acp"] },
            },
            "agent.servers.bad id": { "command": "x" },
            "agent.servers.nocommand": {},
            "agent.servers.badargs": { "command": "my-agent", "args": "--acp" },
            "agent.servers.badenv": { "command": "my-agent", "env": { "A=B": "1" } },
        }));
        let list = resolve(&s, None, None, found);
        let get = |id: &str| list.iter().find(|l| l.id == id);
        assert!(get("gemini").is_none());
        let claude = get("claude-code").unwrap();
        assert_eq!(claude.program.as_deref(), Some("C:/x/claude.exe".as_ref()));
        assert_eq!(claude.env, [("DEBUG".to_string(), "1".to_string())]);
        let mine = get("my-agent").unwrap();
        assert_eq!(
            (mine.name.as_ref(), mine.args.as_slice()),
            ("Mine", &["--acp".to_string()][..])
        );
        assert!(mine.problem.is_none());
        for id in ["bad id", "nocommand", "badargs", "badenv"] {
            let l = get(id).unwrap_or_else(|| panic!("{id} listed"));
            assert!(l.program.is_none() && l.problem.is_some(), "{id}");
        }
    }

    #[test]
    fn our_agent_is_found_beside_the_editor_and_needs_a_provider_and_model() {
        let editor = Path::new("/apps/knurl");
        let beside = editor
            .join(format!("knurl-agent{}", std::env::consts::EXE_SUFFIX))
            .to_string_lossy()
            .into_owned();
        let find = |name: &str| (name == beside).then(|| PathBuf::from(name));
        let own = |s: &Map<String, Value>| {
            resolve(s, None, Some(editor), find)
                .into_iter()
                .find(|l| l.id == "knurl")
                .unwrap()
        };

        // Found (so it can be set up), but not startable until it is.
        let unset = own(&Map::new());
        assert_eq!(unset.program.as_deref(), Some(Path::new(&beside)));
        assert!(!unset.startable());
        assert!(
            unset
                .problem
                .as_ref()
                .unwrap()
                .starts_with("Not set up yet")
        );

        let set = own(&settings(json!({
            "agent.knurl.provider": "deepseek",
            "agent.knurl.model": "deepseek-chat",
            "agent.servers": { "knurl": { "args": ["--mode", "agent"] } },
        })));
        assert!(set.startable(), "{:?}", set.problem);
        assert_eq!(
            set.args,
            [
                "acp",
                "--provider",
                "deepseek",
                "--model",
                "deepseek-chat",
                "--mode",
                "agent"
            ],
            "the protocol's argument, then the setup, then the user's own"
        );

        let custom = own(&settings(json!({
            "agent.knurl.provider": "custom",
            "agent.knurl.model": "m",
            "agent.knurl.baseUrl": "http://127.0.0.1:8080/v1",
        })));
        assert!(custom.startable(), "{:?}", custom.problem);
        assert_eq!(
            &custom.args[5..],
            ["--base-url", "http://127.0.0.1:8080/v1"]
        );

        let limited = own(&settings(json!({
            "agent.knurl.provider": "ollama",
            "agent.knurl.model": "m",
            "agent.knurl.contextWindow": 16384,
            "agent.knurl.maxCost": 2.5,
        })));
        assert!(
            limited
                .args
                .windows(4)
                .any(|a| a == ["--context-window", "16384", "--max-cost", "2.5"]),
            "{:?}",
            limited.args
        );

        // On the command line instead, as before.
        let in_args = own(&settings(json!({ "agent.servers": { "knurl": {
            "args": ["--provider=ollama", "-m", "qwen3"] } } })));
        assert!(in_args.startable(), "{:?}", in_args.problem);

        for (bad, expected) in [
            (
                json!({"agent.knurl.provider": "nope", "agent.knurl.model": "m"}),
                "must be one of",
            ),
            (
                json!({"agent.knurl.provider": "ollama", "agent.knurl.model": "m",
                    "agent.knurl.contextWindow": "big"}),
                "number of tokens",
            ),
            (
                json!({"agent.knurl.provider": "ollama", "agent.knurl.model": "m",
                    "agent.knurl.maxCost": -1}),
                "amount in dollars",
            ),
            (
                json!({"agent.knurl.provider": "deepseek"}),
                "Choose a model",
            ),
            (
                json!({"agent.knurl.provider": "deepseek", "agent.knurl.model": "a b"}),
                "visible",
            ),
            (
                json!({"agent.knurl.provider": "custom", "agent.knurl.model": "m"}),
                "needs",
            ),
            (
                json!({"agent.knurl.provider": "custom", "agent.knurl.model": "m",
                    "agent.knurl.baseUrl": "http://example.com/v1"}),
                "https",
            ),
            (
                json!({"agent.knurl.provider": "openrouter", "agent.knurl.model": "m",
                    "agent.knurl.baseUrl": "https://evil.example"}),
                "only for the custom",
            ),
            (
                json!({"agent.knurl.provider": "deepseek", "agent.knurl.model": "m",
                    "agent.servers": { "knurl": { "args": ["--provider", "ollama"] } }}),
                "twice",
            ),
        ] {
            let launch = own(&settings(bad.clone()));
            assert!(!launch.startable(), "{bad}");
            let problem = launch.problem.unwrap();
            assert!(problem.contains(expected), "{bad}: {problem}");
        }
    }

    #[test]
    fn custom_agents_are_bounded() {
        let mut servers = Map::new();
        for i in 0..MAX_CUSTOM + 5 {
            servers.insert(format!("a{i}"), json!({ "command": "my-agent" }));
        }
        let s = settings(json!({ "agent.servers": servers }));
        assert_eq!(
            resolve(&s, None, None, found).len(),
            KNOWN.len() + MAX_CUSTOM
        );
    }
}
