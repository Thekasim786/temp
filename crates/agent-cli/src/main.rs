//! `knurl-agent`: the agent in a terminal, or (`acp`) behind an editor.
//!
//! Every session is logged under the user's local data folder, so a run that is
//! interrupted (even killed) can be continued with `--resume`, and an editor can load
//! a session again over ACP by its id (the log's name). Keys come from the
//! environment or the system's credential store and are never written anywhere.

mod args;
mod edit;
mod mcp;
mod plugin_tools;
mod provider;
mod run_command;
mod server;
mod terminal;

use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use agent::policy::{Mode, Policy};
use agent::session::{self, SessionLog};
use agent::{Agent, EndpointModel, MAX_STEPS, TurnEnd, Workspace};
use agent_providers::models::ModelInfo;
use agent_providers::{ApiKey, Cancel};
use secrets::{Secret, Secrets};

use crate::args::{AcpOptions, Command, EditOptions, KeyAction, McpOptions, RunOptions, Target};
use crate::provider::{KeySource, Provider};
use crate::server::Start;
use crate::terminal::{MAX_INPUT_LINE, TerminalHost, clean, read_line};

/// Longest prompt read from piped input, in bytes.
const MAX_PIPED_PROMPT: usize = 1024 * 1024;
/// Exit code for a run stopped with Ctrl+C, as shells report it.
const EXIT_INTERRUPTED: u8 = 130;
/// Exit code for a command line that could not be understood.
const EXIT_USAGE: u8 = 2;
/// Exit code of `key status` when no key is saved (0 when one is).
const EXIT_NO_KEY: u8 = 4;

fn main() -> ExitCode {
    let command = match args::parse(std::env::args_os().skip(1).collect()) {
        Ok(command) => command,
        Err(message) => {
            eprintln!(
                "knurl-agent: {}\nRun `knurl-agent --help` for usage.",
                clean(&message)
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let result = match command {
        Command::Help => {
            println!("{}", args::USAGE);
            Ok(ExitCode::SUCCESS)
        }
        Command::Version => {
            println!("knurl-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        Command::Key(action, target) => key_command(action, &target),
        Command::Run(options) => run(options),
        Command::Acp(options) => serve_acp(options),
        Command::Edit(options) => inline_edit(options),
        Command::Mcp(options) => serve_mcp(options),
    };
    result.unwrap_or_else(|message| {
        eprintln!("knurl-agent: {}", clean(&message));
        ExitCode::FAILURE
    })
}

fn key_command(action: KeyAction, target: &Target) -> Result<ExitCode, String> {
    let account = target.account()?;
    let label = account
        .strip_prefix("endpoint:")
        .unwrap_or(target.provider.name());
    let secrets = Secrets::open().map_err(|e| e.to_string())?;
    match action {
        KeyAction::Set => {
            let value = read_secret(&format!("API key for {label} (input hidden): "))?;
            let secret = Secret::new(&value).map_err(|e| e.to_string())?;
            // The provider client's own rules too, so a saved key is always usable.
            ApiKey::new(secret.expose()).map_err(|e| e.message)?;
            secrets.set(&account, &secret).map_err(|e| e.to_string())?;
            println!("Saved the key for {label} in the system's credential store.");
        }
        KeyAction::Delete => {
            if secrets.delete(&account).map_err(|e| e.to_string())? {
                println!("Removed the key for {label}.");
            } else {
                println!("No key for {label} was saved.");
            }
        }
        KeyAction::Status => {
            let saved = secrets.get(&account).map_err(|e| e.to_string())?.is_some();
            let code = if saved {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(EXIT_NO_KEY)
            };
            println!(
                "{}",
                if saved {
                    format!("A key for {label} is saved in the system's credential store.")
                } else {
                    format!("No key for {label} is saved.")
                }
            );
            if let Some(var) = target.provider.env_var()
                && std::env::var_os(var).is_some_and(|v| !v.is_empty())
            {
                println!("{var} is set, and is used before the saved key.");
            }
            return Ok(code);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads a secret without echoing it when typed at a terminal, or as one line of
/// piped input (`echo "$KEY" | knurl-agent key set ...`).
fn read_secret(prompt: &str) -> Result<String, String> {
    if io::stdin().is_terminal() {
        rpassword::prompt_password(prompt).map_err(|e| format!("The key could not be read: {e}."))
    } else {
        match read_line(&mut io::stdin().lock(), secrets::MAX_SECRET_LEN * 2) {
            Ok(Some(line)) => Ok(line),
            Ok(None) => Err("No key was given on standard input.".into()),
            Err(e) => Err(format!("The key could not be read: {e}.")),
        }
    }
}

/// Uses the editor's settings folder that was given, if one was.
fn use_settings_folder(folder: Option<&Path>) -> Result<(), String> {
    folder.map_or(Ok(()), |folder| {
        settings::set_config_dir(folder)
            .map_err(|e| format!("{} can't be used: {e}.", folder.display()))
    })
}

fn run(options: RunOptions) -> Result<ExitCode, String> {
    use_settings_folder(options.user_data.as_deref())?;
    let dir = match &options.dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir()
            .map_err(|e| format!("The current folder cannot be read: {e}."))?,
    };
    let workspace = Workspace::new(&dir)?;
    let found = provider::find_key(
        &options.target,
        |var| std::env::var(var).ok(),
        |account| Secrets::open()?.get(account),
    )?;
    let (key, key_source) = found.unzip();
    let endpoint = options.target.endpoint(key)?;
    let provider = options.target.provider;
    let (info, note) = provider::model_info(provider, &endpoint, &options.model, &options.limits);
    provider::check_cost_limit(provider, &info, &options.limits)?;
    let model = EndpointModel {
        endpoint,
        model: options.model.clone(),
        info,
        max_output_tokens: options.limits.max_output_tokens,
    };

    // The prompt is read before anything is created, so a bad one leaves no session.
    let piped = !io::stdin().is_terminal();
    let prompt = if !options.prompt.is_empty() {
        Some(options.prompt.clone())
    } else if piped {
        Some(read_piped_prompt()?)
    } else {
        None
    };

    let mut tools = plugin_tools::registry();
    let commands = run_command::add_to(&mut tools);
    let (log, events) = match &options.resume {
        Some(path) => SessionLog::resume(path)?,
        None => SessionLog::create(
            &new_session_path(None)?,
            &options.model,
            options.mode,
            workspace.root(),
        )?,
    };
    let session = log.path().to_path_buf();
    let mut agent = Agent::new(
        Box::new(model),
        workspace,
        Policy::new(options.mode),
        tools,
        log,
        events,
    )
    .with_cost_limit(options.limits.max_cost);

    let host = TerminalHost::new();
    let key_note = match key_source {
        Some(KeySource::Environment(var)) => format!(", key from {var}"),
        Some(KeySource::CredentialStore) => ", key from the credential store".to_owned(),
        None => String::new(),
    };
    let mode = match options.mode {
        Mode::Ask => "ask mode (read-only)",
        Mode::Agent => "agent mode",
    };
    host.status(&format!(
        "{} · {} · {mode}{key_note}\nfolder: {}\nsession: {}",
        target_label(&options.target),
        options.model,
        dir.display(),
        session.display()
    ));
    if let (Mode::Agent, Err(why)) = (options.mode, commands) {
        host.status(&format!("commands can't be run: {why}"));
    }
    if let Some(note) = note {
        host.status(&note);
    }

    let running = install_interrupt_handler()?;
    if let Some(prompt) = prompt {
        let end = turn(&mut agent, &prompt, &host, &running);
        return Ok(exit_code(&end));
    }

    loop {
        eprint!("> ");
        let _ = io::stderr().flush();
        let line = match read_line(&mut io::stdin().lock(), MAX_INPUT_LINE) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(e) => {
                host.status(&format!("That message was not sent: {e}."));
                continue;
            }
        };
        match line.trim() {
            "" => {}
            "/exit" | "/quit" => break,
            "/compact" => compact(&mut agent, &host, &running),
            "/context" => host.status(&agent.context_report()),
            text => {
                turn(&mut agent, text, &host, &running);
            }
        }
    }
    host.status(&format!("session saved: {}", session.display()));
    Ok(ExitCode::SUCCESS)
}

/// Serves ACP until the editor closes the connection. Each session gets its own
/// agent and log; the key is looked up per session, so one saved meanwhile is used.
fn serve_mcp(options: McpOptions) -> Result<ExitCode, String> {
    use_settings_folder(options.user_data.as_deref())?;
    let tools = mcp::PluginTools {
        tools: plugin_tools::installed(),
        root: mcp::root(options.dir.as_deref())?,
    };
    mcp::serve(io::stdin().lock(), io::stdout(), tools)?;
    Ok(ExitCode::SUCCESS)
}

fn serve_acp(options: AcpOptions) -> Result<ExitCode, String> {
    use_settings_folder(options.user_data.as_deref())?;
    let serial = AtomicU64::new(1);
    // Asked once: the model is the same for every session.
    let known: OnceLock<ModelInfo> = OnceLock::new();
    let new_agent = |cwd: &Path, mode: Mode, start: Start| -> Result<Agent, String> {
        let workspace = Workspace::new(cwd)?;
        // An earlier session first, so one that can't be continued says so before
        // anything else is asked for. Its id is checked before it names a file, and it
        // is looked for in the sessions folder only.
        let loaded = match start {
            Start::New => None,
            Start::Load(id) => Some(session::resume_session(
                &sessions_dir()?,
                id,
                workspace.root(),
            )?),
        };
        let found = provider::find_key(
            &options.target,
            |var| std::env::var(var).ok(),
            |account| Secrets::open()?.get(account),
        )?;
        let endpoint = options.target.endpoint(found.map(|(key, _)| key))?;
        let info = *known.get_or_init(|| {
            let provider = options.target.provider;
            let (info, note) =
                provider::model_info(provider, &endpoint, &options.model, &options.limits);
            if let Some(note) = note {
                eprintln!("knurl-agent: {}", clean(&note));
            }
            info
        });
        provider::check_cost_limit(options.target.provider, &info, &options.limits)?;
        let model = EndpointModel {
            endpoint,
            model: options.model.clone(),
            info,
            max_output_tokens: options.limits.max_output_tokens,
        };
        // Asked for each chat, so a sandbox that was set up meanwhile is used. Without one
        // there is no such tool; the editor's Command Sandbox Status says why.
        let mut tools = plugin_tools::registry();
        let _ = run_command::add_to(&mut tools);
        let (log, events) = match loaded {
            Some(loaded) => loaded,
            None => {
                let path = new_session_path(Some(serial.fetch_add(1, Ordering::Relaxed)))?;
                SessionLog::create(&path, &options.model, mode, workspace.root())?
            }
        };
        Ok(Agent::new(
            Box::new(model),
            workspace,
            Policy::new(mode),
            tools,
            log,
            events,
        )
        .with_cost_limit(options.limits.max_cost))
    };
    eprintln!(
        "knurl-agent: serving ACP · {} · {}",
        target_label(&options.target),
        options.model
    );
    server::serve(
        io::stdin().lock(),
        Box::new(io::stdout()),
        options.mode,
        &new_agent,
    )?;
    Ok(ExitCode::SUCCESS)
}

/// Answers one inline edit of the editor.
fn inline_edit(options: EditOptions) -> Result<ExitCode, String> {
    let found = provider::find_key(
        &options.target,
        |var| std::env::var(var).ok(),
        |account| Secrets::open()?.get(account),
    )?;
    let endpoint = options.target.endpoint(found.map(|(key, _)| key))?;
    let provider = options.target.provider;
    let (info, _) = provider::model_info(provider, &endpoint, &options.model, &options.limits);
    provider::check_cost_limit(provider, &info, &options.limits)?;
    let model = EndpointModel {
        endpoint,
        model: options.model,
        info,
        max_output_tokens: options.limits.max_output_tokens,
    };
    edit::run(
        io::stdin().lock(),
        io::stdout().lock(),
        &model,
        options.limits.max_cost,
    )?;
    Ok(ExitCode::SUCCESS)
}

fn target_label(target: &Target) -> String {
    match target.provider {
        Provider::Custom => target.url().to_owned(),
        provider => provider.name().to_owned(),
    }
}

/// The running turn's cancel handle, shared with the Ctrl+C handler.
type Running = Arc<Mutex<Option<Cancel>>>;

fn lock(running: &Running) -> MutexGuard<'_, Option<Cancel>> {
    // The guarded value is a handle; a panic elsewhere cannot leave it half-set.
    running
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Ctrl+C cancels the running turn; with none running, or a second time, it quits.
/// Quitting at any point is safe: every event is already in the session log, and
/// file changes are written atomically.
fn install_interrupt_handler() -> Result<Running, String> {
    let running: Running = Arc::default();
    let handle = running.clone();
    ctrlc::set_handler(move || match lock(&handle).as_ref() {
        Some(cancel) if !cancel.is_cancelled() => {
            cancel.cancel();
            eprintln!("\ncancelling… (Ctrl+C again to quit)");
        }
        _ => {
            eprintln!();
            std::process::exit(EXIT_INTERRUPTED.into());
        }
    })
    .map_err(|e| format!("Ctrl+C cannot be handled: {e}."))?;
    Ok(running)
}

fn turn(agent: &mut Agent, text: &str, host: &TerminalHost, running: &Running) -> TurnEnd {
    let cancel = Cancel::default();
    *lock(running) = Some(cancel.clone());
    let end = agent.run_turn(text, host, &cancel);
    *lock(running) = None;
    host.end_turn();
    match &end {
        TurnEnd::Done => {}
        TurnEnd::Cancelled => host.status("cancelled"),
        TurnEnd::MaxTokens => {
            host.status("stopped: the answer reached the output limit (see --max-output-tokens)")
        }
        TurnEnd::ContentFilter => host.status("stopped by the provider's content filter"),
        TurnEnd::StepLimit => host.status(&format!(
            "stopped after {MAX_STEPS} steps; send another message to let it continue"
        )),
        TurnEnd::CostLimit => {
            host.status("stopped: the session reached its cost limit (--max-cost)")
        }
        TurnEnd::Failed(message) => host.status(&format!("error: {message}")),
    }
    end
}

/// Summarizes the older part of the conversation because the user asked for it.
fn compact(agent: &mut Agent, host: &TerminalHost, running: &Running) {
    let cancel = Cancel::default();
    *lock(running) = Some(cancel.clone());
    let done = agent.compact(host, &cancel);
    *lock(running) = None;
    host.end_turn();
    match done {
        Ok(true) => {}
        Ok(false) => host.status("there is nothing to summarize yet"),
        Err(message) => host.status(&format!("error: {message}")),
    }
}

fn exit_code(end: &TurnEnd) -> ExitCode {
    match end {
        TurnEnd::Done => ExitCode::SUCCESS,
        TurnEnd::Cancelled => ExitCode::from(EXIT_INTERRUPTED),
        _ => ExitCode::FAILURE,
    }
}

fn read_piped_prompt() -> Result<String, String> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_PIPED_PROMPT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("The prompt could not be read: {e}."))?;
    if bytes.len() > MAX_PIPED_PROMPT {
        return Err(format!(
            "The prompt is longer than {} MB.",
            MAX_PIPED_PROMPT / (1024 * 1024)
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| "The prompt is not valid UTF-8.")?;
    let text = text.trim();
    if text.is_empty() {
        return Err(
            "No prompt: give one as words after the options, or through standard input.".into(),
        );
    }
    Ok(text.to_owned())
}

/// A new log file in the user's local data folder, named by the UTC time it was
/// started (sortable), this process's ID (unique among concurrent runs) and, when
/// one process keeps several sessions, the session's number.
fn new_session_path(serial: Option<u64>) -> Result<PathBuf, String> {
    let dir = sessions_dir()?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "The system clock is set before 1970.")?
        .as_secs();
    let serial = serial.map(|n| format!("-{n}")).unwrap_or_default();
    Ok(dir.join(format!(
        "{}-{}{serial}.jsonl",
        utc_stamp(seconds),
        std::process::id()
    )))
}

/// Where sessions are logged: the user's local data folder, never the project.
fn sessions_dir() -> Result<PathBuf, String> {
    Ok(dirs::data_local_dir()
        .ok_or("This system has no local data folder to keep sessions in.")?
        .join("knurl")
        .join("sessions"))
}

/// `YYYYMMDD-HHMMSS` in UTC for seconds since 1970 (proleptic Gregorian calendar).
fn utc_stamp(seconds: u64) -> String {
    let days = seconds / 86_400;
    let time = seconds % 86_400;
    // Days since 1970-01-01 to a civil date, counted in 400-year eras from 0000-03-01.
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        time / 3_600,
        time % 3_600 / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_stamps_are_calendar_dates() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(951_782_400), "20000229-000000");
        assert_eq!(utc_stamp(951_868_799), "20000229-235959");
        assert_eq!(utc_stamp(1_798_675_200), "20261231-000000");
        assert_eq!(utc_stamp(1_798_761_599), "20261231-235959");
        assert_eq!(utc_stamp(4_107_542_400), "21000301-000000");
    }

    #[test]
    fn a_new_log_is_named_by_a_session_id() {
        let path = new_session_path(Some(3)).unwrap();
        let id = session::id_of(&path).unwrap();
        assert!(id.ends_with(&format!("-{}-3", std::process::id())), "{id}");
        assert_eq!(session::log_path(&sessions_dir().unwrap(), id), Some(path));
    }

    #[test]
    fn turn_ends_map_to_exit_codes() {
        assert_eq!(exit_code(&TurnEnd::Done), ExitCode::SUCCESS);
        assert_eq!(
            exit_code(&TurnEnd::Cancelled),
            ExitCode::from(EXIT_INTERRUPTED)
        );
        assert_eq!(exit_code(&TurnEnd::Failed("x".into())), ExitCode::FAILURE);
    }
}
