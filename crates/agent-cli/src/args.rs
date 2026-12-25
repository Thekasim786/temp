//! Command-line arguments. A handful of options, parsed by hand: every value is
//! checked here, so the rest of the program only sees valid ones.

use std::ffi::OsString;
use std::path::PathBuf;

use agent::policy::Mode;

use crate::provider::Provider;

pub const USAGE: &str = "\
Usage:
  knurl-agent --provider NAME --model ID [options] [PROMPT...]
  knurl-agent key (set|delete|status) --provider NAME [--base-url URL]
  knurl-agent acp --provider NAME --model ID [--mode ask|agent] [--base-url URL]
  knurl-agent edit --provider NAME --model ID [--base-url URL]
  knurl-agent mcp [--dir PATH] [--user-data-dir PATH]

Runs the agent in a folder. With a PROMPT it answers once and exits; without one it
reads the prompt from piped input, or holds a conversation in a terminal.

`acp` serves the Agent Client Protocol on standard input and output, for an editor
(Knurl's AI panel, or another ACP client): the editor chooses the folder, sends
the messages and asks you before files change. --mode is the mode sessions start in.

`edit` is the editor's inline edit: it reads some lines and an instruction as JSON from
standard input and writes what should replace them. It opens and changes no file.

`mcp` offers the tools of the editor's plugins to any other agent, as an MCP server on
standard input and output. Plugins that may read files can read the folder given with
--dir, and without it none.

Options:
  -p, --provider NAME        anthropic, openrouter, deepseek, ollama or custom
  -m, --model ID             the model to use, as the provider names it
      --base-url URL         the endpoint of a custom (OpenAI-compatible) provider
      --mode ask|agent       ask (default): read-only; agent: may change files
                             after you approve each kind of change
  -C, --dir PATH             the folder to work in (default: the current folder)
      --resume FILE          continue a saved session
      --max-output-tokens N  output tokens per request (default: the model's limit, up
                             to 32000; 8192 for a model Knurl does not know)
      --context-window N     the model's context window in tokens, for a model
                             Knurl does not know (or a server set to less)
      --max-cost USD         stop the session once it has cost this much
      --user-data-dir PATH   the editor's settings folder, where its plugins are (they
                             can bring tools), if it is not the usual one
  -h, --help                 show this help
  -V, --version              show the version

Keys come from the provider's environment variable (ANTHROPIC_API_KEY,
OPENROUTER_API_KEY, DEEPSEEK_API_KEY, or KNURL_API_KEY for custom) or from the
system's credential store (`key set`, which reads the key from a terminal without
showing it, or as one line of piped input). They are never written to a file.
`key status` exits with 0 when a key is saved and 4 when none is.

In a conversation, Ctrl+C cancels the running turn; at the prompt it quits, as do
/exit and end of input. A conversation that gets too long for the model is summarized
by itself; /compact does it now, and /context shows what takes up the space.";

/// Context windows accepted.
const CONTEXT_WINDOW: std::ops::RangeInclusive<u32> = 2_048..=100_000_000;
/// Largest cost limit accepted, in dollars.
const MAX_COST: f64 = 1_000_000.0;
/// Largest output-token limit accepted.
const MAX_OUTPUT_TOKENS: u32 = 1_000_000;

#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Version,
    Run(RunOptions),
    Key(KeyAction, Target),
    Acp(AcpOptions),
    Edit(EditOptions),
    Mcp(McpOptions),
}

/// Limits the user sets, over what is known about the model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_output_tokens: Option<u32>,
    pub context_window: Option<u32>,
    /// Billionths of a dollar.
    pub max_cost: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Set,
    Delete,
    Status,
}

/// Which endpoint: a provider, and the URL when it is a custom one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub provider: Provider,
    pub base_url: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct RunOptions {
    pub target: Target,
    pub model: String,
    pub mode: Mode,
    pub dir: Option<PathBuf>,
    pub resume: Option<PathBuf>,
    pub user_data: Option<PathBuf>,
    pub limits: Limits,
    /// Empty when no prompt was given on the command line.
    pub prompt: String,
}

/// `acp`: what a run takes, except what the editor chooses (folder and messages).
#[derive(Debug, PartialEq)]
pub struct AcpOptions {
    pub target: Target,
    pub model: String,
    pub mode: Mode,
    pub user_data: Option<PathBuf>,
    pub limits: Limits,
}

/// `mcp`: the folder that plugins may read, if any, and where the plugins are.
#[derive(Debug, PartialEq)]
pub struct McpOptions {
    pub dir: Option<PathBuf>,
    pub user_data: Option<PathBuf>,
}

/// `edit`: which model to ask, and its limits.
#[derive(Debug, PartialEq)]
pub struct EditOptions {
    pub target: Target,
    pub model: String,
    pub limits: Limits,
}

#[derive(Default)]
struct Parsed {
    provider: Option<Provider>,
    model: Option<String>,
    base_url: Option<String>,
    mode: Option<Mode>,
    dir: Option<PathBuf>,
    resume: Option<PathBuf>,
    user_data: Option<PathBuf>,
    limits: Limits,
    words: Vec<String>,
}

pub fn parse(args: Vec<OsString>) -> Result<Command, String> {
    let mut parsed = Parsed::default();
    let mut args = args.into_iter();
    let mut only_words = false;
    while let Some(arg) = args.next() {
        if only_words {
            parsed.words.push(utf8(arg)?);
            continue;
        }
        let arg = utf8(arg)?;
        // `--name=value` and `--name value` are both accepted.
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_owned(), Some(value)),
            _ => (arg.clone(), None),
        };
        let mut value = |what: &str| -> Result<OsString, String> {
            match inline {
                Some(value) => Ok(value.into()),
                None => args.next().ok_or_else(|| format!("{name} needs {what}.")),
            }
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "-p" | "--provider" => {
                let text = utf8(value("a provider name")?)?;
                let provider = Provider::from_name(&text).ok_or_else(|| {
                    format!("Unknown provider \"{text}\": use {}.", Provider::NAMES)
                })?;
                set(&mut parsed.provider, provider, &name)?;
            }
            "-m" | "--model" => {
                let model = utf8(value("a model ID")?)?;
                check_model(&model)?;
                set(&mut parsed.model, model, &name)?;
            }
            "--base-url" => set(&mut parsed.base_url, utf8(value("a URL")?)?, &name)?,
            "--mode" => {
                let mode = match utf8(value("ask or agent")?)?.as_str() {
                    "ask" => Mode::Ask,
                    "agent" => Mode::Agent,
                    other => return Err(format!("Unknown mode \"{other}\": use ask or agent.")),
                };
                set(&mut parsed.mode, mode, &name)?;
            }
            "-C" | "--dir" => set(&mut parsed.dir, value("a folder")?.into(), &name)?,
            settings::USER_DATA_DIR => {
                set(&mut parsed.user_data, value("a folder")?.into(), &name)?;
            }
            "--resume" => set(&mut parsed.resume, value("a session file")?.into(), &name)?,
            "--max-output-tokens" => {
                let text = utf8(value("a number")?)?;
                let tokens = text
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_OUTPUT_TOKENS).contains(n))
                    .ok_or_else(|| {
                        format!("--max-output-tokens takes a number from 1 to {MAX_OUTPUT_TOKENS}.")
                    })?;
                set(&mut parsed.limits.max_output_tokens, tokens, &name)?;
            }
            "--context-window" => {
                let text = utf8(value("a number")?)?;
                let tokens = text
                    .parse::<u32>()
                    .ok()
                    .filter(|n| CONTEXT_WINDOW.contains(n))
                    .ok_or_else(|| {
                        format!(
                            "--context-window takes a number from {} to {}.",
                            CONTEXT_WINDOW.start(),
                            CONTEXT_WINDOW.end()
                        )
                    })?;
                set(&mut parsed.limits.context_window, tokens, &name)?;
            }
            "--max-cost" => {
                let text = utf8(value("an amount in dollars")?)?;
                let dollars = text
                    .parse::<f64>()
                    .ok()
                    .filter(|d| *d > 0.0 && *d <= MAX_COST)
                    .ok_or("--max-cost takes an amount in dollars above 0, such as 2.50.")?;
                let nanos = (dollars * 1e9).round() as u64;
                set(&mut parsed.limits.max_cost, nanos, &name)?;
            }
            "--" => only_words = true,
            _ if inline.is_some() || (arg.starts_with('-') && arg.len() > 1) => {
                return Err(format!("Unknown option {name}."));
            }
            _ => parsed.words.push(arg),
        }
    }
    finish(parsed)
}

fn finish(parsed: Parsed) -> Result<Command, String> {
    // A prompt that is this word alone always has a provider with it.
    if parsed.provider.is_none() && parsed.words == ["mcp"] {
        let others = parsed.model.is_some()
            || parsed.base_url.is_some()
            || parsed.mode.is_some()
            || parsed.resume.is_some()
            || parsed.limits != Limits::default();
        return match others {
            true => Err("`mcp` takes only --dir and --user-data-dir: it asks no model.".into()),
            false => Ok(Command::Mcp(McpOptions {
                dir: parsed.dir,
                user_data: parsed.user_data,
            })),
        };
    }
    let provider = parsed
        .provider
        .ok_or_else(|| format!("Choose a provider with --provider ({}).", Provider::NAMES))?;
    match (provider, &parsed.base_url) {
        (Provider::Custom, None) => {
            return Err("A custom provider needs --base-url.".into());
        }
        (Provider::Custom, Some(_)) | (_, None) => {}
        // A preset's key is meant for the preset's own host only.
        (_, Some(_)) => {
            return Err(
                "--base-url is only for --provider custom: a provider's key is only ever sent to that provider."
                    .into(),
            );
        }
    }
    let target = Target {
        provider,
        base_url: parsed.base_url,
    };

    if parsed.words.first().map(String::as_str) == Some("key") {
        let action = match parsed.words.get(1).map(String::as_str) {
            Some("set") => KeyAction::Set,
            Some("delete") => KeyAction::Delete,
            Some("status") => KeyAction::Status,
            _ => return Err("Use `key set`, `key delete` or `key status`.".into()),
        };
        if parsed.words.len() > 2 {
            return Err("`key` takes no further words.".into());
        }
        let run_only = parsed.model.is_some()
            || parsed.mode.is_some()
            || parsed.dir.is_some()
            || parsed.resume.is_some()
            || parsed.user_data.is_some()
            || parsed.limits != Limits::default();
        if run_only {
            return Err("`key` takes only --provider and --base-url.".into());
        }
        return Ok(Command::Key(action, target));
    }

    let model = parsed
        .model
        .ok_or("Choose a model with --model (for example --model deepseek-chat).")?;
    if parsed.words.first().map(String::as_str) == Some("acp") {
        if parsed.words.len() > 1 {
            return Err("`acp` takes no prompt: the editor sends the messages.".into());
        }
        if parsed.dir.is_some() || parsed.resume.is_some() {
            return Err("`acp` takes no --dir or --resume: the editor chooses the folder.".into());
        }
        return Ok(Command::Acp(AcpOptions {
            target,
            model,
            mode: parsed.mode.unwrap_or(Mode::Ask),
            user_data: parsed.user_data,
            limits: parsed.limits,
        }));
    }
    if parsed.words.first().map(String::as_str) == Some("edit") && parsed.words.len() == 1 {
        // --mode is let through: the editor passes the arguments its conversations use.
        if parsed.dir.is_some() || parsed.resume.is_some() {
            return Err("`edit` takes no --dir or --resume: it works on no folder.".into());
        }
        return Ok(Command::Edit(EditOptions {
            target,
            model,
            limits: parsed.limits,
        }));
    }
    Ok(Command::Run(RunOptions {
        target,
        model,
        mode: parsed.mode.unwrap_or(Mode::Ask),
        dir: parsed.dir,
        resume: parsed.resume,
        user_data: parsed.user_data,
        limits: parsed.limits,
        prompt: parsed.words.join(" "),
    }))
}

fn set<T>(slot: &mut Option<T>, value: T, name: &str) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{name} is given twice."));
    }
    Ok(())
}

fn utf8(arg: OsString) -> Result<String, String> {
    arg.into_string()
        .map_err(|arg| format!("{} is not valid Unicode.", arg.to_string_lossy()))
}

/// Model IDs are sent in requests and written to logs: printable, no spaces.
fn check_model(model: &str) -> Result<(), String> {
    let valid =
        !model.is_empty() && model.len() <= 200 && model.chars().all(|c| c.is_ascii_graphic());
    if valid {
        Ok(())
    } else {
        Err("A model ID is up to 200 visible ASCII characters, without spaces.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_checked() {
        let args = |limits: &[&'static str]| {
            let mut args = vec!["-p", "ollama", "-m", "m"];
            args.extend(limits);
            args.push("hi");
            parse_str(&args)
        };
        let Ok(Command::Run(options)) = args(&[
            "--context-window",
            "16384",
            "--max-cost=2.5",
            "--max-output-tokens",
            "100",
        ]) else {
            panic!("expected a run");
        };
        assert_eq!(
            options.limits,
            Limits {
                max_output_tokens: Some(100),
                context_window: Some(16_384),
                max_cost: Some(2_500_000_000),
            }
        );
        for bad in [
            ["--context-window", "10"],
            ["--context-window", "many"],
            ["--max-cost", "0"],
            ["--max-cost", "-1"],
            ["--max-cost", "NaN"],
            ["--max-cost", "inf"],
        ] {
            assert!(args(&bad).is_err(), "{bad:?}");
        }
    }

    fn parse_str(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from).collect())
    }

    fn run(args: &[&str]) -> RunOptions {
        match parse_str(args) {
            Ok(Command::Run(options)) => options,
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    #[test]
    fn a_run_is_parsed() {
        let options = run(&[
            "-p",
            "openrouter",
            "--model=z-ai/glm-4.6",
            "--mode",
            "agent",
            "-C",
            "proj",
            "fix",
            "the",
            "bug",
        ]);
        assert_eq!(options.target.provider, Provider::OpenRouter);
        assert_eq!(options.model, "z-ai/glm-4.6");
        assert_eq!(options.mode, Mode::Agent);
        assert_eq!(options.dir, Some(PathBuf::from("proj")));
        assert_eq!(options.prompt, "fix the bug");

        let options = run(&[
            "--provider",
            "ollama",
            "-m",
            "qwen3",
            "--",
            "--not-an-option",
        ]);
        assert_eq!(options.mode, Mode::Ask);
        assert_eq!(options.prompt, "--not-an-option");
        assert_eq!(options.limits, Limits::default());
    }

    #[test]
    fn key_commands_are_parsed() {
        assert_eq!(
            parse_str(&["key", "set", "-p", "deepseek"]),
            Ok(Command::Key(
                KeyAction::Set,
                Target {
                    provider: Provider::DeepSeek,
                    base_url: None
                }
            ))
        );
        assert!(parse_str(&["key", "show", "-p", "deepseek"]).is_err());
        assert!(parse_str(&["key", "set", "-p", "deepseek", "-m", "x"]).is_err());
    }

    #[test]
    fn the_tool_server_is_parsed() {
        assert_eq!(
            parse_str(&["mcp", "--dir", "proj", "--user-data-dir", "data"]),
            Ok(Command::Mcp(McpOptions {
                dir: Some("proj".into()),
                user_data: Some("data".into()),
            }))
        );
        assert!(parse_str(&["mcp", "-m", "x"]).is_err());
        assert!(parse_str(&["mcp", "--mode", "agent"]).is_err());
        // With a provider it is a prompt.
        assert_eq!(run(&["-p", "ollama", "-m", "m", "mcp"]).prompt, "mcp");
    }

    #[test]
    fn mistakes_are_explained() {
        for (args, expected) in [
            (&["-m", "x"][..], "Choose a provider"),
            (&["-p", "openrouter"][..], "Choose a model"),
            (&["-p", "nope", "-m", "x"][..], "Unknown provider"),
            (&["-p", "custom", "-m", "x"][..], "needs --base-url"),
            (
                &[
                    "-p",
                    "openrouter",
                    "--base-url",
                    "https://evil.example",
                    "-m",
                    "x",
                ][..],
                "only for --provider custom",
            ),
            (
                &["-p", "openrouter", "-m", "x", "-m", "y"][..],
                "given twice",
            ),
            (&["-p", "openrouter", "-m", "a b"][..], "model ID"),
            (
                &["-p", "openrouter", "-m", "x", "--mode", "yolo"][..],
                "Unknown mode",
            ),
            (
                &["-p", "openrouter", "-m", "x", "--max-output-tokens", "0"][..],
                "from 1 to",
            ),
            (
                &["-p", "openrouter", "-m", "x", "--frobnicate"][..],
                "Unknown option",
            ),
            (&["-p", "openrouter", "-m"][..], "needs a model ID"),
        ] {
            let error = parse_str(args).expect_err(&format!("{args:?}"));
            assert!(error.contains(expected), "{args:?}: {error}");
        }
    }

    #[test]
    fn acp_is_parsed() {
        assert_eq!(
            parse_str(&[
                "acp",
                "-p",
                "deepseek",
                "-m",
                "deepseek-chat",
                "--mode",
                "agent",
                "--user-data-dir",
                "profile"
            ]),
            Ok(Command::Acp(AcpOptions {
                target: Target {
                    provider: Provider::DeepSeek,
                    base_url: None
                },
                model: "deepseek-chat".into(),
                mode: Mode::Agent,
                user_data: Some("profile".into()),
                limits: Limits::default(),
            }))
        );
        assert!(
            parse_str(&["acp", "-p", "deepseek"]).is_err(),
            "a model is needed"
        );
        assert!(parse_str(&["acp", "hello", "-p", "deepseek", "-m", "x"]).is_err());
        assert!(parse_str(&["acp", "-C", "dir", "-p", "deepseek", "-m", "x"]).is_err());
    }

    #[test]
    fn edit_is_parsed() {
        assert!(matches!(
            parse_str(&["edit", "-p", "deepseek", "-m", "x", "--max-cost", "1"]),
            Ok(Command::Edit(EditOptions { limits, .. })) if limits.max_cost.is_some()
        ));
        assert!(parse_str(&["edit", "-p", "deepseek", "-m", "x", "-C", "dir"]).is_err());
        // A prompt that starts with the word is still a prompt.
        assert_eq!(
            run(&["-p", "deepseek", "-m", "x", "edit", "the", "readme"]).prompt,
            "edit the readme"
        );
    }

    #[test]
    fn help_and_version_stop_parsing() {
        assert_eq!(parse_str(&["--help", "-p", "nope"]), Ok(Command::Help));
        assert_eq!(parse_str(&["-V"]), Ok(Command::Version));
    }
}
