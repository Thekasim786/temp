//! Keyboard shortcuts: the command registry, VS Code-compatible defaults, the user's
//! `keybindings.json`, and binding them all into GPUI.
//!
//! Resolution happens once at startup and again only when the user's file changes;
//! nothing here runs per keystroke or per frame.

pub mod commands;
pub mod keys;
pub mod user;
pub mod when;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use gpui::{App, Global, KeyBinding, KeyBindingContextPredicate, SharedString};

pub use commands::{COMMANDS, Command, KEEP_IN_TERMINAL, context, context_label};
pub use keys::{KeySequence, Os, Stroke};
use user::UserEntry;
use when::{Compiled, When, in_context};
pub use when::{Condition, Conditions, Fact};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    /// What a plugin asks for its own command.
    Plugin,
    User,
}

/// A command that isn't the editor's own: a plugin's. It applies in text editors.
#[derive(Clone, Debug, PartialEq)]
pub struct AddedCommand {
    /// For `keybindings.json`; differs from every one of [`COMMANDS`].
    pub id: String,
    /// As the palette lists it.
    pub title: String,
    /// The shortcut it asks for. It gets it only if the key is free.
    pub key: Option<String>,
    /// The condition it wants for that, as in `keybindings.json`.
    pub when: Option<String>,
    /// GPUI action name, and its arguments.
    pub action: &'static str,
    pub args: serde_json::Value,
}

impl AddedCommand {
    const CONTEXT: &'static str = context::TEXT;
}

#[derive(Clone, Debug)]
pub struct Binding {
    /// Index into [`COMMANDS`], and after them into the added commands. See
    /// [`Keymap::command`].
    pub command: usize,
    pub keys: KeySequence,
    /// Ready to display, e.g. "Ctrl+Shift+K".
    pub label: SharedString,
    pub source: Source,
    /// The user's condition: the shortcut applies where the command does and this holds.
    pub when: Option<When>,
}

/// The resolved shortcuts.
#[derive(Debug, Default)]
pub struct Keymap {
    /// In resolution order: defaults, then the user's entries.
    pub bindings: Vec<Binding>,
    /// For each command, indices into `bindings`.
    by_command: Vec<Vec<u32>>,
    /// Problems the user must fix (invalid file, bad keys). Shown in the status bar.
    pub errors: Vec<String>,
    /// Things worth knowing that need no action. Shown in the Keyboard Shortcuts editor.
    pub notes: Vec<String>,
    /// What the user's conditions ask the window.
    pub conditions: Conditions,
    added: Arc<[AddedCommand]>,
    /// Added commands whose own shortcut the user removed, by index.
    removed: HashSet<usize>,
}

/// Any command, the editor's own or an added one.
#[derive(Clone, Copy, Debug)]
pub enum AnyCommand<'a> {
    Own(&'static Command),
    Added(&'a AddedCommand),
}

impl<'a> AnyCommand<'a> {
    pub fn id(self) -> &'a str {
        match self {
            Self::Own(c) => c.id,
            Self::Added(c) => &c.id,
        }
    }

    pub fn title(self) -> String {
        match self {
            Self::Own(c) => c.full_title(),
            Self::Added(c) => c.title.clone(),
        }
    }

    /// Where its shortcuts apply.
    pub fn context(self) -> &'static str {
        match self {
            Self::Own(c) => c.context,
            Self::Added(_) => AddedCommand::CONTEXT,
        }
    }
}

fn any_command(index: usize, added: &[AddedCommand]) -> Option<AnyCommand<'_>> {
    match COMMANDS.get(index) {
        Some(own) => Some(AnyCommand::Own(own)),
        None => added.get(index - COMMANDS.len()).map(AnyCommand::Added),
    }
}

/// Whether a plugin may ask for `keys`: only with a modifier, or a function key, so no
/// plugin gets between the user and typing.
fn askable(keys: &KeySequence) -> bool {
    keys.0.first().is_some_and(|s| {
        let function_key = s.key.len() > 1 && s.key[1..].bytes().all(|b| b.is_ascii_digit());
        s.ctrl || s.alt || s.meta || (s.key.starts_with('f') && function_key)
    })
}

/// Whether one of `a` and `b` can't be typed without the other: they are the same, or one
/// begins with the other.
fn in_the_way(a: &KeySequence, b: &KeySequence) -> bool {
    a.0.starts_with(&b.0) || b.0.starts_with(&a.0)
}

/// Looks up a command by its ID.
pub fn command_index(id: &str) -> Option<usize> {
    static INDEX: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            COMMANDS
                .iter()
                .enumerate()
                .map(|(i, c)| (c.id, i))
                .collect()
        })
        .get(id)
        .copied()
}

/// Whether bindings in contexts `a` and `b` can compete for the same keystroke: one
/// context is nested in the other (an editor sits inside the find box, the palette, ...).
fn overlaps(a: &str, b: &str) -> bool {
    use context::*;
    if a == b || a == WORKSPACE || b == WORKSPACE {
        return true;
    }
    let pair = |x: &str, y: &str| (a == x && b == y) || (a == y && b == x);
    pair(EDITOR, TEXT)
        || pair(EDITOR, FIND)
        || pair(EDITOR, FIND_INPUT)
        || pair(EDITOR, REPLACE_INPUT)
        || pair(EDITOR, QUICK_INPUT)
        || pair(EDITOR, QUICK_PICKS)
        || pair(QUICK_INPUT, QUICK_PICKS)
        || pair(FIND, FIND_INPUT)
        || pair(FIND, REPLACE_INPUT)
        || pair(EDITOR, SEARCH)
        || pair(EDITOR, SEARCH_INPUT)
        || pair(SEARCH, SEARCH_INPUT)
        || pair(EDITOR, MULTI_CURSOR)
        || pair(TEXT, MULTI_CURSOR)
        || pair(EDITOR, PEEK)
        || pair(TEXT, PEEK)
        || pair(MULTI_CURSOR, PEEK)
        || [EDITOR, TEXT, MULTI_CURSOR, PEEK]
            .iter()
            .any(|host| pair(host, PEEK_LIST))
        || pair(EDITOR, EXPLORER)
        || pair(EDITOR, EXPLORER_INPUT)
        || pair(EXPLORER, EXPLORER_INPUT)
        || pair(TERMINAL, TERMINAL_SELECTED)
}

impl Keymap {
    /// Defaults for `os`, then `entries` from the user's file, applied in order.
    pub fn resolve(os: Os, entries: &[UserEntry], errors: Vec<String>) -> Self {
        Self::resolve_with(os, entries, errors, Arc::default())
    }

    /// As [`Self::resolve`], with the commands of plugins. Their own shortcuts come last:
    /// they take no key from the editor, the user or a plugin before them.
    pub fn resolve_with(
        os: Os,
        entries: &[UserEntry],
        mut errors: Vec<String>,
        added: Arc<[AddedCommand]>,
    ) -> Self {
        let added_index: HashMap<&str, usize> = (added.iter().enumerate())
            .map(|(i, c)| (c.id.as_str(), COMMANDS.len() + i))
            .collect();
        let context_of =
            |ix: usize| any_command(ix, &added).map_or(context::WORKSPACE, AnyCommand::context);
        let mut removed = HashSet::new();
        let mut bindings: Vec<Binding> = Vec::with_capacity(COMMANDS.len() * 2);
        let binding = |command: usize, keys: KeySequence, source: Source| Binding {
            command,
            label: keys.label(os).into(),
            keys,
            source,
            when: None,
        };
        for (ix, c) in COMMANDS.iter().enumerate() {
            for key in c.default_keys(os).split('|').filter(|k| !k.is_empty()) {
                match KeySequence::parse(key) {
                    Ok(keys) => bindings.push(binding(ix, keys, Source::Default)),
                    // Defaults are checked by tests; never fail at runtime over one.
                    Err(err) => errors.push(format!("default shortcut for {}: {err}", c.id)),
                }
            }
        }

        let mut unknown: Vec<&str> = Vec::new();
        let mut conditions = Conditions::default();
        let mut unknown_keys = BTreeSet::new();
        let mut with_args = 0usize;
        for entry in entries {
            let (removal, id) = match entry.command.strip_prefix('-') {
                Some(id) => (true, id),
                None => (false, entry.command.as_str()),
            };
            let Some(ix) = command_index(id).or_else(|| added_index.get(id).copied()) else {
                unknown.push(&entry.command);
                continue;
            };
            let keys = match entry.key.as_deref().map(KeySequence::parse) {
                Some(Ok(keys)) => Some(keys),
                Some(Err(err)) => {
                    errors.push(format!("keybindings.json, {}: {err}", entry.command));
                    continue;
                }
                None if removal => None,
                None => {
                    errors.push(format!("keybindings.json, {}: no \"key\"", entry.command));
                    continue;
                }
            };
            with_args += usize::from(entry.has_args);
            // A removal's condition is not compared: a default has one shortcut per key.
            if removal {
                if let Some(own) = ix.checked_sub(COMMANDS.len()) {
                    let asked = added[own].key.as_deref().map(KeySequence::parse);
                    if keys.is_none() || asked == keys.clone().map(Ok) {
                        removed.insert(ix);
                    }
                }
                bindings.retain(|b| b.command != ix || keys.as_ref().is_some_and(|k| *k != b.keys));
                continue;
            }
            let Some(keys) = keys else { continue };
            // A key with a condition takes nothing: where it does not hold, the key does
            // what it did before.
            if let Some(when) = &entry.when {
                match conditions.compile(when, &mut unknown_keys) {
                    Ok(when) => bindings.push(Binding {
                        when: Some(when),
                        ..binding(ix, keys, Source::User)
                    }),
                    Err(err) => errors.push(format!(
                        "keybindings.json, {}: in \"when\", {err}",
                        entry.command
                    )),
                }
                continue;
            }
            // A key the user assigns is taken from whatever used it where the two could
            // compete, so it wins as in VS Code (GPUI would prefer the deeper context).
            let context = context_of(ix);
            bindings.retain(|b| b.keys != keys || !overlaps(context_of(b.command), context));
            bindings.push(binding(ix, keys, Source::User));
        }

        let mut notes = Vec::new();
        for (i, command) in added.iter().enumerate() {
            let ix = COMMANDS.len() + i;
            let Some(key) = command.key.as_deref().filter(|_| !removed.contains(&ix)) else {
                continue;
            };
            let title = &command.title;
            let keys = match KeySequence::parse(key) {
                Ok(keys) if askable(&keys) => keys,
                Ok(_) => {
                    notes.push(format!(
                        "{title} asks for the key \"{key}\", which is for typing; it has no \
                         shortcut."
                    ));
                    continue;
                }
                Err(err) => {
                    notes.push(format!(
                        "{title} asks for a shortcut that isn't one: {err}."
                    ));
                    continue;
                }
            };
            let taken = (bindings.iter()).find(|b| {
                in_the_way(&b.keys, &keys) && overlaps(context_of(b.command), AddedCommand::CONTEXT)
            });
            // The user may have given it that very key.
            if taken.is_some_and(|b| b.command == ix && b.keys == keys) {
                continue;
            }
            if let Some(taken) = taken {
                let by = any_command(taken.command, &added).map(AnyCommand::title);
                notes.push(format!(
                    "{title} asks for {}, which {} uses; it has no shortcut until you give it \
                     one.",
                    keys.label(os),
                    by.unwrap_or_default()
                ));
                continue;
            }
            let when = command
                .when
                .as_deref()
                .filter(|when| !when.trim().is_empty());
            let when = match when.map(|when| conditions.compile(when, &mut BTreeSet::new())) {
                // Names the editor does not know count as not set, as for the user's.
                Some(Ok(when)) => Some(when),
                Some(Err(_)) => {
                    notes.push(format!(
                        "{title} asks for {} under a condition this editor can't read; it has no \
                         shortcut until you give it one.",
                        keys.label(os)
                    ));
                    continue;
                }
                None => None,
            };
            bindings.push(Binding {
                when,
                ..binding(ix, keys, Source::Plugin)
            });
        }
        if !unknown.is_empty() {
            let examples: Vec<&str> = unknown.iter().take(3).copied().collect();
            notes.push(format!(
                "{} entries in keybindings.json name commands this editor does not have \
                 (such as {}); they are ignored.",
                unknown.len(),
                examples.join(", ")
            ));
        }
        if !unknown_keys.is_empty() {
            let examples: Vec<&str> = unknown_keys.iter().take(3).map(String::as_str).collect();
            notes.push(format!(
                "\"when\" conditions in keybindings.json use names this editor does not have \
                 ({}{}); they count as not set.",
                if unknown_keys.len() > 3 {
                    "such as "
                } else {
                    ""
                },
                examples.join(", ")
            ));
        }
        if with_args > 0 {
            notes.push(format!(
                "{with_args} entries have \"args\", which are not supported yet and are ignored."
            ));
        }

        let mut by_command = vec![Vec::new(); COMMANDS.len() + added.len()];
        for (i, b) in bindings.iter().enumerate() {
            by_command[b.command].push(i as u32);
        }
        Self {
            bindings,
            by_command,
            errors,
            notes,
            conditions,
            added,
            removed,
        }
    }

    /// The command that [`Binding::command`] means.
    pub fn command(&self, index: usize) -> Option<AnyCommand<'_>> {
        any_command(index, &self.added)
    }

    /// Commands of plugins, with their index.
    pub fn added(&self) -> impl Iterator<Item = (usize, &AddedCommand)> {
        (self.added.iter().enumerate()).map(|(i, c)| (COMMANDS.len() + i, c))
    }

    /// Whether the user removed the shortcut that the added command `index` asks for.
    pub fn is_removed(&self, index: usize) -> bool {
        self.removed.contains(&index)
    }

    /// The bindings of one command, defaults first.
    pub fn bindings_for(&self, command: usize) -> impl Iterator<Item = &Binding> {
        self.by_command
            .get(command)
            .into_iter()
            .flatten()
            .map(|&i| &self.bindings[i as usize])
    }

    /// The label of a command's first shortcut, for menus and the palette.
    pub fn label_for(&self, command: usize) -> Option<&SharedString> {
        self.bindings_for(command).next().map(|b| &b.label)
    }

    /// Like [`Self::label_for`], by command ID.
    pub fn label_for_id(&self, id: &str) -> Option<&SharedString> {
        let added = || self.added().find(|(_, c)| c.id == id).map(|(i, _)| i);
        self.label_for(command_index(id).or_else(added)?)
    }

    /// Other commands bound to exactly `keys`.
    pub fn conflicts(&self, keys: &KeySequence, except: usize) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .bindings
            .iter()
            .filter(|b| b.command != except && b.keys == *keys)
            .map(|b| b.command)
            .collect();
        out.dedup();
        out
    }
}

/// The active keymap, shared with every view that shows shortcuts.
struct ActiveKeymap(Arc<Keymap>);
impl Global for ActiveKeymap {}

/// The commands of plugins, for the next [`apply`].
struct Added(Arc<[AddedCommand]>);
impl Global for Added {}

/// Replaces the commands of plugins. Gives whether they changed, and with them, after the
/// next [`apply`], the keymap.
pub fn set_added(commands: Vec<AddedCommand>, cx: &mut App) -> bool {
    let same = match cx.try_global::<Added>() {
        Some(added) => *added.0 == *commands,
        None => commands.is_empty(),
    };
    if !same {
        cx.set_global(Added(commands.into()));
    }
    !same
}

/// The current keymap (empty before [`load`] has run).
pub fn current(cx: &App) -> Arc<Keymap> {
    cx.try_global::<ActiveKeymap>()
        .map(|k| k.0.clone())
        .unwrap_or_default()
}

/// Whether and where a binding with a condition applies.
fn conditional(command: AnyCommand, when: &When) -> Compiled {
    let mut applies = in_context(command.context()).and(when.compiled.clone());
    // In a terminal the key stays the shell's, unless the condition is about terminals.
    if goes_to_shell(command) && !when.terminal {
        applies = applies.and(in_context(context::TERMINAL).not());
    }
    applies
}

/// Whether a terminal with the focus gets this command's keys instead.
fn goes_to_shell(command: AnyCommand) -> bool {
    command.context() == context::WORKSPACE && !KEEP_IN_TERMINAL.contains(&command.id())
}

/// The user's `keybindings.json`, read but not yet applied.
pub struct UserKeymap {
    entries: Vec<UserEntry>,
    errors: Vec<String>,
}

/// Reads the user's file. Disk I/O: call it off the UI thread (or once at startup).
pub fn read_user() -> UserKeymap {
    let mut errors = Vec::new();
    let entries = user::load(&mut errors);
    UserKeymap { entries, errors }
}

/// Reads the user's file and applies it. For startup, before the first frame.
pub fn load(cx: &mut App) -> Vec<String> {
    apply(read_user(), cx)
}

/// Resolves the keymap and replaces all key bindings. Returns the problems the user
/// should see.
pub fn apply(user: UserKeymap, cx: &mut App) -> Vec<String> {
    let added = (cx.try_global::<Added>()).map_or_else(Arc::default, |a| a.0.clone());
    let keymap = Keymap::resolve_with(Os::current(), &user.entries, user.errors, added);

    let mut predicates: HashMap<&'static str, Rc<KeyBindingContextPredicate>> = HashMap::new();
    let mut gpui_bindings = Vec::with_capacity(keymap.bindings.len());
    // These match at the full depth of the focused view, where GPUI prefers the last one:
    // after everything else, in the order of the file.
    let mut conditional_bindings = Vec::new();
    let mut problems = keymap.errors.clone();
    for b in &keymap.bindings {
        let Some(command) = keymap.command(b.command) else {
            continue;
        };
        let (name, args) = match command {
            AnyCommand::Own(c) => (c.action, c.args.and_then(|a| serde_json::from_str(a).ok())),
            AnyCommand::Added(c) => (c.action, Some(c.args.clone())),
        };
        let action = match cx.build_action(name, args) {
            Ok(action) => action,
            Err(err) => {
                let id = command.id();
                debug_assert!(false, "{id} -> {name}: {err}");
                problems.push(format!("internal: {id} is unavailable ({err})"));
                continue;
            }
        };
        if let Some(when) = &b.when {
            if let Compiled::Test(predicate) = conditional(command, when) {
                let predicate = Some(Rc::new(predicate));
                match KeyBinding::load(&b.keys.to_gpui(), action, predicate, false, None, cx) {
                    Ok(binding) => conditional_bindings.push(binding),
                    Err(err) => problems.push(format!("{}: {err}", b.label)),
                }
            }
            continue;
        }
        let predicate = match predicates.get(command.context()) {
            Some(p) => p.clone(),
            None => match KeyBindingContextPredicate::parse(command.context()) {
                Ok(p) => {
                    let p = Rc::new(p);
                    predicates.insert(command.context(), p.clone());
                    p
                }
                Err(err) => {
                    debug_assert!(false, "{}: {err}", command.context());
                    continue;
                }
            },
        };
        match KeyBinding::load(&b.keys.to_gpui(), action, Some(predicate), false, None, cx) {
            Ok(binding) => gpui_bindings.push(binding),
            Err(err) => problems.push(format!("{}: {err}", b.label)),
        }
    }
    // In a terminal, window-wide shortcuts go to the shell unless the command is one of
    // the few that must keep working there. A `NoAction` binding in the deeper
    // "Terminal" context hides the window-wide one, so the key reaches the terminal.
    if let Ok(terminal) = KeyBindingContextPredicate::parse(context::TERMINAL) {
        let terminal = Rc::new(terminal);
        for b in &keymap.bindings {
            if b.when.is_some() || !keymap.command(b.command).is_some_and(goes_to_shell) {
                continue;
            }
            if let Ok(binding) = KeyBinding::load(
                &b.keys.to_gpui(),
                Box::new(gpui::NoAction),
                Some(terminal.clone()),
                false,
                None,
                cx,
            ) {
                gpui_bindings.push(binding);
            }
        }
    }
    gpui_bindings.extend(conditional_bindings);
    cx.clear_key_bindings();
    cx.bind_keys(gpui_bindings);
    cx.set_global(ActiveKeymap(Arc::new(keymap)));
    problems
}

/// `keybindings.json`-style text listing every default shortcut, for reading.
pub fn default_keybindings_json(os: Os) -> String {
    let mut out = String::from(
        "// Default keyboard shortcuts. Copy entries into your keybindings.json to change them.\n[\n",
    );
    for c in COMMANDS {
        let keys: Vec<&str> = c
            .default_keys(os)
            .split('|')
            .filter(|k| !k.is_empty())
            .collect();
        if keys.is_empty() {
            continue;
        }
        for key in keys {
            let key = KeySequence::parse(key)
                .map(|k| k.to_vscode(os))
                .unwrap_or_else(|_| key.to_string());
            let when = match context_label(c.context) {
                "" => String::new(),
                when => format!(", \"when\": {}", serde_json::Value::from(when)),
            };
            out.push_str(&format!(
                "    {{ \"key\": {}, \"command\": {}{when} }},\n",
                serde_json::Value::from(key),
                serde_json::Value::from(c.id)
            ));
        }
    }
    out.push_str("]\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, command: &str) -> UserEntry {
        UserEntry {
            key: Some(key.into()),
            command: command.into(),
            when: None,
            has_args: false,
        }
    }

    fn keys_of<'a>(map: &'a Keymap, id: &str) -> Vec<&'a str> {
        map.bindings_for(command_index(id).unwrap())
            .map(|b| b.label.as_ref())
            .collect()
    }

    /// Ctrl+Enter commits in the commit message box, but still inserts a line below in
    /// code editors: the commit binding comes later at the same depth, and GPUI lets
    /// the later binding win.
    #[test]
    fn ctrl_enter_commits_only_in_the_commit_box() {
        let map = Keymap::resolve(Os::Windows, &[], Vec::new());
        let position = |id: &str| {
            let ix = command_index(id).unwrap();
            map.bindings.iter().position(|b| b.command == ix).unwrap()
        };
        assert!(position("git.commitFromInput") > position("editor.action.insertLineAfter"));

        gpui::actions!(keymap_test, [InsertBelow, Commit]);
        let keymap = gpui::Keymap::new(vec![
            gpui::KeyBinding::new("ctrl-enter", InsertBelow, Some(context::TEXT)),
            gpui::KeyBinding::new("ctrl-enter", Commit, Some(context::SCM_INPUT)),
        ]);
        let stack = |contexts: &[&str]| -> Vec<gpui::KeyContext> {
            contexts
                .iter()
                .map(|c| gpui::KeyContext::parse(c).unwrap())
                .collect()
        };
        let key = [gpui::Keystroke::parse("ctrl-enter").unwrap()];
        let (found, _) = keymap.bindings_for_input(
            &key,
            &stack(&[
                "Workspace",
                "SourceControl",
                "SourceControlInput",
                "Editor mode = full",
            ]),
        );
        assert!(found[0].action().as_any().is::<Commit>());
        let (found, _) =
            keymap.bindings_for_input(&key, &stack(&["Workspace", "Editor mode = full"]));
        assert_eq!(found.len(), 1);
        assert!(found[0].action().as_any().is::<InsertBelow>());
    }

    #[test]
    fn defaults_resolve() {
        let map = Keymap::resolve(Os::Windows, &[], Vec::new());
        assert!(map.errors.is_empty(), "{:?}", map.errors);
        assert_eq!(keys_of(&map, "editor.action.deleteLines"), ["Ctrl+Shift+K"]);
        assert_eq!(keys_of(&map, "redo"), ["Ctrl+Y", "Ctrl+Shift+Z"]);
        let mac = Keymap::resolve(Os::Mac, &[], Vec::new());
        assert_eq!(keys_of(&mac, "editor.action.deleteLines"), ["⇧⌘K"]);
    }

    #[test]
    fn user_entries_override_remove_and_take_over_keys() {
        let entries = [
            // Rebind delete-line; remove its default.
            entry("ctrl+shift+d", "editor.action.deleteLines"),
            entry("ctrl+shift+k", "-editor.action.deleteLines"),
            // Take Ctrl+/ (comment, editor context) for a workspace command.
            entry("ctrl+/", "workbench.action.showCommands"),
            entry("ctrl+x", "no.such.command"),
        ];
        let map = Keymap::resolve(Os::Windows, &entries, Vec::new());
        assert_eq!(keys_of(&map, "editor.action.deleteLines"), ["Ctrl+Shift+D"]);
        assert!(keys_of(&map, "editor.action.commentLine").is_empty());
        assert!(keys_of(&map, "workbench.action.showCommands").contains(&"Ctrl+/"));
        assert_eq!(map.notes.len(), 1);
        // Cut keeps Ctrl+X: the unknown command took nothing.
        assert!(keys_of(&map, "editor.action.clipboardCutAction").contains(&"Ctrl+X"));
    }

    #[test]
    fn a_key_in_an_unrelated_context_is_not_taken() {
        // Enter in the palette must survive the user binding Enter in text editors.
        let map = Keymap::resolve(
            Os::Windows,
            &[entry("enter", "editor.action.insertLineAfter")],
            Vec::new(),
        );
        assert!(keys_of(&map, "quickInput.accept").contains(&"Enter"));
        assert!(
            keys_of(&map, "editor.action.insertNewline")
                .iter()
                .all(|k| *k != "Enter")
        );
    }

    fn entry_when(key: &str, command: &str, when: &str) -> UserEntry {
        UserEntry {
            when: Some(when.into()),
            ..entry(key, command)
        }
    }

    #[test]
    fn conditions_take_nothing_and_are_reported() {
        let entries = [
            entry_when("ctrl+w", "undo", "editorTextFocus && vim.active"),
            entry_when("ctrl+w", "redo", "editorTextFocus &&"),
        ];
        let map = Keymap::resolve(Os::Windows, &entries, Vec::new());
        assert!(keys_of(&map, "workbench.action.closeActiveEditor").contains(&"Ctrl+W"));
        assert_eq!(keys_of(&map, "undo"), ["Ctrl+Z", "Ctrl+W"]);
        assert!(!keys_of(&map, "redo").contains(&"Ctrl+W"));
        assert_eq!(map.errors.len(), 1);
        assert!(map.errors[0].contains("ends too early"), "{:?}", map.errors);
        assert!(map.notes[0].contains("vim.active"), "{:?}", map.notes);
    }

    /// Which command GPUI runs, as `apply` binds the keys.
    #[test]
    fn the_last_condition_that_holds_wins() {
        let entries = [
            entry_when("ctrl+w", "undo", "editorTextFocus"),
            entry_when("ctrl+w", "redo", "editorTextFocus && inDebugMode"),
            entry_when("f4", "workbench.action.closeActiveEditor", "!inDebugMode"),
            entry_when("f6", "workbench.action.closeActiveEditor", "terminalFocus"),
            entry_when("f7", "undo", "false"),
        ];
        let map = Keymap::resolve(Os::Windows, &entries, Vec::new());
        assert!(map.errors.is_empty());
        gpui::actions!(keymap_when_test, [Default, One, Two, Three, Four, Five]);
        let mut bindings = vec![
            gpui::KeyBinding::new("ctrl-w", Default, Some(context::WORKSPACE)),
            gpui::KeyBinding::new("ctrl-w", gpui::NoAction, Some(context::TERMINAL)),
        ];
        let users = map.bindings.iter().filter(|b| b.source == Source::User);
        for (i, binding) in users.enumerate() {
            let when = binding.when.as_ref().unwrap();
            if let Compiled::Test(p) = conditional(map.command(binding.command).unwrap(), when) {
                let p = p.to_string();
                bindings.push(match i {
                    0 => gpui::KeyBinding::new("ctrl-w", One, Some(&p)),
                    1 => gpui::KeyBinding::new("ctrl-w", Two, Some(&p)),
                    2 => gpui::KeyBinding::new("f4", Three, Some(&p)),
                    3 => gpui::KeyBinding::new("f6", Four, Some(&p)),
                    _ => gpui::KeyBinding::new("f7", Five, Some(&p)),
                });
            }
        }
        let keymap = gpui::Keymap::new(bindings);
        let runs = |key: &'static str, stack: &[&str]| {
            let stack: Vec<_> = (stack.iter())
                .map(|c| gpui::KeyContext::parse(c).unwrap())
                .collect();
            let key = [gpui::Keystroke::parse(key).unwrap()];
            let (found, _) = keymap.bindings_for_input(&key, &stack);
            found.first().map(|b| b.action().name().to_owned())
        };
        let name = |name: &str| Some(format!("keymap_when_test::{name}"));
        let editor = "Editor mode = full";
        assert_eq!(runs("ctrl-w", &["Workspace", editor]), name("One"));
        assert_eq!(
            runs("ctrl-w", &["Workspace debugging", editor]),
            name("Two")
        );
        assert_eq!(runs("ctrl-w", &["Workspace", "Explorer"]), name("Default"));
        assert_eq!(runs("ctrl-w", &["Workspace", "Terminal"]), None);
        // A window-wide command: the shell keeps the key unless the condition says so.
        assert_eq!(runs("f4", &["Workspace", editor]), name("Three"));
        assert_eq!(runs("f4", &["Workspace", "Terminal"]), None);
        assert_eq!(runs("f6", &["Workspace", "Terminal"]), name("Four"));
        assert_eq!(runs("f7", &["Workspace", editor]), None);
    }

    fn added(id: &str, key: &str) -> AddedCommand {
        AddedCommand {
            id: format!("plugin.{id}"),
            title: format!("Plugin: {id}"),
            key: Some(key.into()),
            when: None,
            action: "test::Run",
            args: serde_json::Value::Null,
        }
    }

    #[test]
    fn plugins_get_only_free_keys() {
        let commands: Arc<[AddedCommand]> = Arc::new([
            added("free", "ctrl+alt+shift+f9"),
            added("same", "ctrl+alt+shift+f9"),
            added("save", "ctrl+s"),
            added("chord", "ctrl+k"),
            added("typing", "a"),
            added("enter", "shift+enter"),
            added("bad", "ctrl+bogus"),
            added("users", "ctrl+alt+shift+f10"),
            added("unwanted", "ctrl+alt+shift+f11"),
        ]);
        let entries = [
            entry("ctrl+alt+shift+f10", "undo"),
            entry("ctrl+alt+shift+f11", "-plugin.unwanted"),
            // The user may give a plugin any key.
            entry("ctrl+d", "plugin.save"),
        ];
        let map = Keymap::resolve_with(Os::Windows, &entries, Vec::new(), commands);
        let keys = |id: &str| -> Vec<&str> {
            let (ix, _) = map
                .added()
                .find(|(_, c)| c.id == format!("plugin.{id}"))
                .unwrap();
            map.bindings_for(ix).map(|b| b.label.as_ref()).collect()
        };
        assert_eq!(keys("free"), ["Ctrl+Shift+Alt+F9"]);
        for id in [
            "same", "chord", "typing", "enter", "bad", "users", "unwanted",
        ] {
            assert!(keys(id).is_empty(), "{id}: {:?}", keys(id));
        }
        assert_eq!(keys("save"), ["Ctrl+D"]);
        let next_match = "editor.action.addSelectionToNextFindMatch";
        assert!(!keys_of(&map, next_match).contains(&"Ctrl+D"));
        assert!(keys_of(&map, "workbench.action.files.save").contains(&"Ctrl+S"));
        assert!(map.errors.is_empty(), "{:?}", map.errors);
        // One for each that got nothing, but not for what the user removed.
        assert_eq!(map.notes.len(), 7, "{:#?}", map.notes);
        assert_eq!(
            map.label_for_id("plugin.free").map(|l| l.as_ref()),
            Some("Ctrl+Shift+Alt+F9")
        );
    }

    #[test]
    fn an_added_command_keeps_its_condition() {
        let with = |id: &str, key: &str, when: &str| AddedCommand {
            when: Some(when.into()),
            ..added(id, key)
        };
        let map = Keymap::resolve_with(
            Os::Windows,
            &[],
            Vec::new(),
            Arc::new([
                with(
                    "text",
                    "ctrl+alt+shift+f9",
                    "editorTextFocus && !editorReadonly",
                ),
                with("bad", "ctrl+alt+shift+f10", "(("),
            ]),
        );
        let bindings = |id: &str| {
            let (ix, _) = map.added().find(|(_, c)| c.id == id).unwrap();
            map.bindings_for(ix)
                .map(|b| b.when.is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(bindings("plugin.text"), [true]);
        assert!(bindings("plugin.bad").is_empty());
        assert!(map.notes[0].contains("condition"), "{:?}", map.notes);
    }

    #[test]
    fn bad_user_keys_are_reported_not_fatal() {
        let map = Keymap::resolve(Os::Linux, &[entry("ctrl+bogus", "undo")], Vec::new());
        assert_eq!(map.errors.len(), 1);
        assert_eq!(keys_of(&map, "undo"), ["Ctrl+Z"]);
    }

    #[test]
    fn default_json_parses() {
        let text = default_keybindings_json(Os::Windows);
        let items: Vec<serde_json::Value> = settings::jsonc::parse(&text).unwrap();
        assert!(items.len() > 150);
        assert!(items.iter().any(|i| i["when"] == "editorTextFocus"));
    }
}
