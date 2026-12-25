//! Slash commands in the message box: which ones fit what is typed, and the few the
//! panel carries out itself because they concern the panel, not the conversation.

use claude_code::catalog::Command;

use super::timeline::clean_title;

/// Commands listed at once; typing narrows them down.
pub(super) const MAX_LISTED: usize = 8;
/// Commands kept from one agent.
const MAX_COMMANDS: usize = 500;

/// A command the panel carries out itself for Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Local {
    NewChat,
    SignIn,
    SignOut,
    Model,
}

/// `text` as a command of the panel's own, if it is exactly one.
pub(super) fn local(text: &str) -> Option<Local> {
    match text.trim() {
        "/clear" | "/new" | "/reset" => Some(Local::NewChat),
        "/login" => Some(Local::SignIn),
        "/logout" => Some(Local::SignOut),
        "/model" | "/effort" => Some(Local::Model),
        _ => None,
    }
}

/// Claude Code's commands with the panel's own, sorted, ready to show.
pub(super) fn with_local(commands: Vec<Command>) -> Vec<Command> {
    let own = [
        ("clear", "Start a new conversation"),
        ("model", "Choose the model and how hard it thinks"),
        ("login", "Sign in, or switch to another account"),
        ("logout", "Sign out of Claude Code on this computer"),
    ];
    let own = own.map(|(name, description)| Command {
        name: name.into(),
        description: description.into(),
        hint: String::new(),
    });
    let theirs = commands
        .into_iter()
        .filter(|c| !own.iter().any(|o| o.name == c.name))
        .collect::<Vec<_>>();
    listed(own.iter().cloned().chain(theirs))
}

/// An agent's commands, cleaned, bounded and sorted by name.
pub(super) fn listed(commands: impl IntoIterator<Item = Command>) -> Vec<Command> {
    let mut commands: Vec<_> = commands
        .into_iter()
        .take(MAX_COMMANDS)
        .filter(|c| !c.name.is_empty() && !c.name.chars().any(|c| c.is_whitespace()))
        .map(|c| Command {
            name: clean_title(&c.name),
            description: clean_title(&c.description),
            hint: clean_title(&c.hint),
        })
        .collect();
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    commands
}

/// The commands that fit `text`, best first, while a command's name is being typed
/// (a slash at the very start and no space yet). Empty otherwise.
pub(super) fn matching<'a>(text: &str, commands: &'a [Command]) -> Vec<&'a Command> {
    let Some(typed) = text.strip_prefix('/') else {
        return Vec::new();
    };
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let typed = typed.to_lowercase();
    let starts = |c: &&Command| c.name.to_lowercase().starts_with(&typed);
    let contains = |c: &&Command| c.name.to_lowercase().contains(&typed) && !starts(c);
    commands
        .iter()
        .filter(starts)
        .chain(commands.iter().filter(contains))
        .take(MAX_LISTED)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> Command {
        Command {
            name: name.into(),
            description: String::new(),
            hint: String::new(),
        }
    }

    fn names(text: &str, commands: &[Command]) -> Vec<String> {
        matching(text, commands)
            .iter()
            .map(|c| c.name.clone())
            .collect()
    }

    #[test]
    fn typing_narrows_the_list() {
        let all = listed(["review", "compact", "code-review", "context"].map(command));
        assert_eq!(
            names("/", &all),
            ["code-review", "compact", "context", "review"]
        );
        assert_eq!(names("/co", &all), ["code-review", "compact", "context"]);
        assert_eq!(names("/RE", &all), ["review", "code-review"]);
        assert!(names("/review ", &all).is_empty(), "its arguments");
        assert!(names("a/b", &all).is_empty());
        assert!(names("", &all).is_empty());
        assert!(names("/nothing", &all).is_empty());
    }

    #[test]
    fn the_panels_own_commands_are_listed_once() {
        let all = with_local(vec![command("clear"), command("usage")]);
        let names: Vec<_> = all.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["clear", "login", "logout", "model", "usage"]);
        assert_eq!(local("/clear "), Some(Local::NewChat));
        assert_eq!(local("/logout"), Some(Local::SignOut));
        assert_eq!(local("/logout now"), None);
        assert_eq!(local("login"), None);
    }

    #[test]
    fn lists_are_bounded_and_clean() {
        let many = listed((0..2000).map(|i| command(&format!("c{i}"))));
        assert_eq!(many.len(), MAX_COMMANDS);
        assert_eq!(matching("/", &many).len(), MAX_LISTED);
        assert!(listed([command("two words"), command("")]).is_empty());
    }
}
