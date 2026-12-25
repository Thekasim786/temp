//! Which shell a new terminal runs.
//!
//! Uses VS Code's settings so existing configurations carry over:
//! `terminal.integrated.defaultProfile.<os>` names a profile, and
//! `terminal.integrated.profiles.<os>` defines profiles as
//! `{ "path": "..." or ["...", ...], "args": [...] }`. Without settings, the platform's
//! usual shell is used (PowerShell on Windows, the login shell elsewhere).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// A shell to start: the program and its arguments, passed as an array (no shell string).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// Shown in the terminal's tab.
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[cfg(windows)]
const OS: &str = "windows";
#[cfg(target_os = "macos")]
const OS: &str = "osx";
#[cfg(all(unix, not(target_os = "macos")))]
const OS: &str = "linux";

/// The shell to start, and a problem with the settings to show the user, if any.
pub fn resolve(settings: &Map<String, Value>) -> (Shell, Option<String>) {
    resolve_with(settings, &|name| find_program(name))
}

fn resolve_with(
    settings: &Map<String, Value>,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> (Shell, Option<String>) {
    let default = || default_shell(find);
    let Some(name) = settings
        .get(&format!("terminal.integrated.defaultProfile.{OS}"))
        .and_then(Value::as_str)
    else {
        return (default(), None);
    };
    let profiles = settings
        .get(&format!("terminal.integrated.profiles.{OS}"))
        .and_then(Value::as_object);
    if let Some(profile) = profiles.and_then(|p| p.get(name)) {
        return match profile_shell(name, profile, find) {
            Ok(shell) => (shell, None),
            Err(problem) => (default(), Some(problem)),
        };
    }
    if let Some(shell) = builtin_profile(name, find) {
        return (shell, None);
    }
    (
        default(),
        Some(format!(
            "Terminal profile \"{name}\" is not defined in terminal.integrated.profiles.{OS}; using the default shell."
        )),
    )
}

fn profile_shell(
    name: &str,
    profile: &Value,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<Shell, String> {
    let paths: Vec<&str> = match profile.get("path") {
        Some(Value::String(path)) => vec![path.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => {
            // A profile may point at a detected shell instead of a path, as in VS Code.
            if let Some(source) = profile.get("source").and_then(Value::as_str)
                && let Some(mut shell) = builtin_profile(source, find)
            {
                shell.name = name.to_string();
                shell.args.extend(args_of(profile));
                return Ok(shell);
            }
            return Err(format!(
                "Terminal profile \"{name}\" needs a \"path\"; using the default shell."
            ));
        }
    };
    let program = paths.iter().find_map(|p| find(p)).ok_or_else(|| {
        format!(
            "Terminal profile \"{name}\": {} not found; using the default shell.",
            paths.join(", ")
        )
    })?;
    Ok(Shell {
        name: name.to_string(),
        program,
        args: args_of(profile),
    })
}

fn args_of(profile: &Value) -> Vec<String> {
    match profile.get("args") {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// The profiles VS Code knows without configuration.
fn builtin_profile(name: &str, find: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Shell> {
    let shell = |name: &str, program: PathBuf, args: &[&str]| Shell {
        name: name.to_string(),
        program,
        args: args.iter().map(|a| a.to_string()).collect(),
    };
    if cfg!(windows) {
        match name {
            "PowerShell" => {
                let program = find("pwsh.exe").or_else(|| find("powershell.exe"))?;
                Some(shell("PowerShell", program, &["-NoLogo"]))
            }
            "Windows PowerShell" => Some(shell(name, find("powershell.exe")?, &["-NoLogo"])),
            "Command Prompt" => Some(shell(name, find("cmd.exe")?, &[])),
            "Git Bash" => {
                let program = [
                    r"C:\Program Files\Git\bin\bash.exe",
                    r"C:\Program Files (x86)\Git\bin\bash.exe",
                ]
                .iter()
                .find_map(|p| find(p))?;
                Some(shell(name, program, &["--login", "-i"]))
            }
            _ => None,
        }
    } else {
        match name {
            "bash" | "zsh" | "fish" | "sh" | "tmux" | "pwsh" => Some(shell(name, find(name)?, &[])),
            _ => None,
        }
    }
}

fn default_shell(find: &dyn Fn(&str) -> Option<PathBuf>) -> Shell {
    if cfg!(windows) {
        return builtin_profile("PowerShell", find).unwrap_or_else(|| Shell {
            name: "PowerShell".into(),
            program: PathBuf::from("powershell.exe"),
            args: vec!["-NoLogo".into()],
        });
    }
    let login = std::env::var("SHELL")
        .ok()
        .filter(|s| Path::new(s).is_absolute() && Path::new(s).exists())
        .map(PathBuf::from);
    let program = login.unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shell".into());
    Shell {
        name,
        program,
        // A login shell on macOS, as Terminal.app and VS Code do, so PATH is complete.
        args: if cfg!(target_os = "macos") {
            vec!["-l".into()]
        } else {
            Vec::new()
        },
    }
}

/// An absolute path that exists, or a bare program name found on PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    // Only bare names are searched: a relative path would depend on the current folder.
    if path.components().count() != 1 {
        return None;
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    /// Pretends every absolute path exists and bare names live in /bin.
    fn fake_find(name: &str) -> Option<PathBuf> {
        if name.contains("missing") {
            None
        } else if Path::new(name).is_absolute() || name.starts_with("C:") {
            Some(PathBuf::from(name))
        } else {
            Some(PathBuf::from("/bin").join(name))
        }
    }

    #[test]
    fn no_settings_gives_the_platform_shell_without_complaint() {
        let (shell, problem) = resolve_with(&Map::new(), &fake_find);
        assert!(problem.is_none());
        if cfg!(windows) {
            assert_eq!(shell.name, "PowerShell");
            assert_eq!(shell.args, ["-NoLogo"]);
        }
    }

    #[test]
    fn a_user_profile_is_used_with_its_arguments() {
        let s = settings(json!({
            format!("terminal.integrated.defaultProfile.{OS}"): "mine",
            format!("terminal.integrated.profiles.{OS}"): {
                "mine": { "path": ["/missing/zsh", "/usr/bin/zsh"], "args": ["-i", 3] }
            }
        }));
        let (shell, problem) = resolve_with(&s, &fake_find);
        assert_eq!(problem, None);
        assert_eq!(shell.name, "mine");
        assert_eq!(shell.program, PathBuf::from("/usr/bin/zsh"));
        // Non-string arguments are ignored.
        assert_eq!(shell.args, ["-i"]);
    }

    #[test]
    fn bad_profiles_fall_back_and_say_why() {
        let s = settings(json!({
            format!("terminal.integrated.defaultProfile.{OS}"): "gone",
            format!("terminal.integrated.profiles.{OS}"): {
                "gone": { "path": "/missing/shell" }
            }
        }));
        let (_, problem) = resolve_with(&s, &fake_find);
        assert!(problem.unwrap().contains("not found"));

        let s = settings(json!({ format!("terminal.integrated.defaultProfile.{OS}"): "nope" }));
        let (_, problem) = resolve_with(&s, &fake_find);
        assert!(problem.unwrap().contains("not defined"));
    }

    #[test]
    fn relative_paths_are_not_searched() {
        assert_eq!(find_program("sub/dir/shell"), None);
    }
}
