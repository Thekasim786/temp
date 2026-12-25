//! `when` conditions of the user's `keybindings.json`, in VS Code's language.
//!
//! A condition is parsed once, when the file is read, and compiled to a GPUI predicate,
//! so GPUI decides per keystroke. Each part is true if it holds *anywhere* on the path
//! from the window to the focused view, as in VS Code: `editorTextFocus &&
//! sideBarVisible` asks two different views.
//!
//! What a condition asks about is either a view's own context (`terminalFocus`) or a
//! *fact* the window puts into its context (`resourceExtname`). Facts are worked out only
//! if a condition uses them ([`Conditions::set`]); the tests GPUI has no operator for
//! (patterns, numbers) are done there too, and leave a mark GPUI can look for.

use std::collections::BTreeSet;

use gpui::{KeyBindingContextPredicate as Predicate, KeyContext, SharedString};
use regex::{Regex, RegexBuilder};

use crate::commands::context;

/// Longest condition, and how deep its parentheses may go.
const MAX_CHARS: usize = 2000;
const MAX_DEPTH: usize = 40;
/// Largest pattern, compiled.
const MAX_PATTERN_BYTES: usize = 256 * 1024;

/// How a key of a condition is answered.
#[derive(Clone, Copy)]
enum Known {
    /// Some view on the way to the focused one has this context.
    View(&'static str),
    /// A fact that is there or not.
    Flag,
    /// A fact with a value.
    Value,
    /// Facts about the active editor, which count only while a text editor has the focus.
    EditorFlag,
    EditorValue,
    /// Always the same in this program.
    Is(bool),
}

/// The keys conditions can use, by VS Code's names.
const KEYS: &[(&str, Known)] = &[
    ("editorFocus", Known::View(context::EDITOR)),
    ("textInputFocus", Known::View(context::EDITOR)),
    ("inputFocus", Known::View(context::EDITOR)),
    ("editorTextFocus", Known::View(context::TEXT)),
    (
        "editorHasMultipleSelections",
        Known::View(context::MULTI_CURSOR),
    ),
    ("findInputFocussed", Known::View(context::FIND_INPUT)),
    ("replaceInputFocussed", Known::View(context::REPLACE_INPUT)),
    ("inQuickOpen", Known::View(context::QUICK_INPUT)),
    ("referenceSearchVisible", Known::View(context::PEEK)),
    ("searchViewletFocus", Known::View(context::SEARCH)),
    ("searchInputBoxFocus", Known::View(context::SEARCH_INPUT)),
    ("filesExplorerFocus", Known::View(context::EXPLORER)),
    ("explorerViewletFocus", Known::View(context::EXPLORER)),
    ("explorerInputFocus", Known::View(context::EXPLORER_INPUT)),
    ("terminalFocus", Known::View(context::TERMINAL)),
    (
        "terminalTextSelected",
        Known::View(context::TERMINAL_SELECTED),
    ),
    ("scmViewFocus", Known::View(context::SCM)),
    ("scmInputFocus", Known::View("SourceControlInput")),
    ("inDebugMode", Known::View(context::DEBUGGING)),
    ("inDebugRepl", Known::View("DebugConsole")),
    ("inChatInput", Known::View("AgentInput")),
    ("inlineChatFocused", Known::View("InlineEditInput")),
    ("isInDiffEditor", Known::View("DiffEditor")),
    ("listFocus", Known::View("Explorer || PeekList")),
    (
        "sideBarFocus",
        Known::View("Explorer || SearchView || SourceControl || DebugView"),
    ),
    (
        "panelFocus",
        Known::View("Terminal || ProblemsPanel || ProcessesPanel || Output || DebugConsole"),
    ),
    ("auxiliaryBarFocus", Known::View("AgentPanel")),
    ("sideBarVisible", Known::Flag),
    ("panelVisible", Known::Flag),
    ("auxiliaryBarVisible", Known::Flag),
    ("findWidgetVisible", Known::Flag),
    ("inZenMode", Known::Flag),
    ("editorIsOpen", Known::Flag),
    ("activeEditorIsDirty", Known::Flag),
    ("multipleEditorGroups", Known::Flag),
    ("terminalIsOpen", Known::Flag),
    ("activeViewlet", Known::Value),
    ("activePanel", Known::Value),
    ("debugState", Known::Value),
    ("resourceFilename", Known::Value),
    ("resourceExtname", Known::Value),
    ("resourceDirname", Known::Value),
    ("resourcePath", Known::Value),
    ("resourceLangId", Known::Value),
    ("resourceScheme", Known::Value),
    ("workbenchState", Known::Value),
    ("workspaceFolderCount", Known::Value),
    ("editorHasSelection", Known::EditorFlag),
    ("editorReadonly", Known::EditorFlag),
    ("suggestWidgetVisible", Known::EditorFlag),
    ("parameterHintsVisible", Known::EditorFlag),
    ("editorLangId", Known::EditorValue),
    ("isWindows", Known::Is(cfg!(windows))),
    ("isMac", Known::Is(cfg!(target_os = "macos"))),
    (
        "isLinux",
        Known::Is(cfg!(not(any(windows, target_os = "macos")))),
    ),
    ("isWeb", Known::Is(false)),
];

/// Keys that say the condition's author thought of the terminal.
const TERMINAL_KEYS: &[&str] = &["terminalFocus", "terminalTextSelected", "panelFocus"];

fn known(key: &str) -> Option<Known> {
    KEYS.iter().find(|(name, _)| *name == key).map(|(_, k)| *k)
}

// -------------------------------------------------------------------------- the language

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

#[derive(Clone, Debug)]
enum Expr {
    Is(bool),
    Key(String),
    Equal(String, String),
    Compare(String, Order, String),
    Match(String, String, Regex),
    /// `key in list`: no key here holds a list.
    In(String, String),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

type Parsed<T> = Result<T, String>;

impl<'a> Parser<'a> {
    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    /// Takes `token` if it comes next.
    fn eat(&mut self, token: &str) -> bool {
        self.skip_space();
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// Takes `word` if it comes next and ends there.
    fn eat_word(&mut self, word: &str) -> bool {
        self.skip_space();
        let ends = |rest: &str| !rest.starts_with(is_word);
        match self.rest.strip_prefix(word) {
            Some(rest) if ends(rest) => {
                self.rest = rest;
                true
            }
            _ => false,
        }
    }

    fn word(&mut self) -> &'a str {
        self.skip_space();
        let end = self.rest.find(|c| !is_word(c)).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    fn or(&mut self) -> Parsed<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("it is nested too deeply".into());
        }
        let mut parts = vec![self.and()?];
        while self.eat("||") {
            parts.push(self.and()?);
        }
        self.depth -= 1;
        Ok(Expr::Or(parts))
    }

    fn and(&mut self) -> Parsed<Expr> {
        let mut parts = vec![self.not()?];
        while self.eat("&&") {
            parts.push(self.not()?);
        }
        Ok(Expr::And(parts))
    }

    fn not(&mut self) -> Parsed<Expr> {
        let mut negated = false;
        while self.eat("!") {
            negated = !negated;
        }
        let inner = self.primary()?;
        Ok(if negated { not(inner) } else { inner })
    }

    fn primary(&mut self) -> Parsed<Expr> {
        if self.eat("(") {
            let inner = self.or()?;
            return match self.eat(")") {
                true => Ok(inner),
                false => Err("a “)” is missing".into()),
            };
        }
        let key = self.word();
        match key {
            "" if self.rest.is_empty() => return Err("it ends too early".into()),
            "" => {
                let next: String = self.rest.chars().take(10).collect();
                return Err(format!("a name was expected at “{next}”"));
            }
            "true" => return Ok(Expr::Is(true)),
            "false" => return Ok(Expr::Is(false)),
            _ => {}
        }
        let key = key.to_owned();
        // Longer operators first.
        if self.eat("===") || self.eat("==") {
            return Ok(equal(key, self.value()?));
        }
        if self.eat("!==") || self.eat("!=") {
            return Ok(not(equal(key, self.value()?)));
        }
        if self.eat("=~") {
            return self.pattern(key);
        }
        for (token, order) in [
            ("<=", Order::LessOrEqual),
            ("<", Order::Less),
            (">=", Order::GreaterOrEqual),
            (">", Order::Greater),
        ] {
            if self.eat(token) {
                return Ok(Expr::Compare(key, order, self.value()?));
            }
        }
        let before = self.rest;
        let negated = self.eat_word("not");
        if self.eat_word("in") {
            let list = self.word().to_owned();
            if list.is_empty() {
                return Err("“in” needs the name of a list".into());
            }
            let inside = Expr::In(key, list);
            return Ok(if negated { not(inside) } else { inside });
        }
        self.rest = before;
        Ok(Expr::Key(key))
    }

    /// The right side of a comparison: quoted or a single word.
    fn value(&mut self) -> Parsed<String> {
        self.skip_space();
        let value = match self.rest.strip_prefix('\'') {
            Some(quoted) => {
                let end = quoted.find('\'').ok_or("a “'” is missing")?;
                self.rest = &quoted[end + 1..];
                &quoted[..end]
            }
            None => {
                let word = self.word();
                if word.is_empty() {
                    return Err("a value is missing".into());
                }
                word
            }
        };
        Ok(value.to_owned())
    }

    /// `/pattern/flags`.
    fn pattern(&mut self, key: String) -> Parsed<Expr> {
        if !self.eat("/") {
            return Err("“=~” needs a pattern such as /^a/".into());
        }
        let mut escaped = false;
        let end = self.rest.find(|c| {
            let ends = c == '/' && !escaped;
            escaped = c == '\\' && !escaped;
            ends
        });
        let end = end.ok_or("the pattern has no closing “/”")?;
        let pattern = &self.rest[..end];
        self.rest = &self.rest[end + 1..];
        let flags_end = (self.rest)
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(self.rest.len());
        let (flags, rest) = self.rest.split_at(flags_end);
        self.rest = rest;
        // JavaScript escapes "/", which means nothing here.
        let regex = RegexBuilder::new(&pattern.replace("\\/", "/"))
            .case_insensitive(flags.contains('i'))
            .multi_line(flags.contains('m'))
            .dot_matches_new_line(flags.contains('s'))
            .size_limit(MAX_PATTERN_BYTES)
            .build()
            .map_err(|_| format!("the pattern /{pattern}/ can't be used here"))?;
        Ok(Expr::Match(key, format!("/{pattern}/{flags}"), regex))
    }
}

/// Characters of names and of values without quotes.
fn is_word(c: char) -> bool {
    !c.is_whitespace()
        && !matches!(
            c,
            '(' | ')' | '!' | '=' | '<' | '>' | '~' | '&' | '|' | '\''
        )
}

fn not(expr: Expr) -> Expr {
    Expr::Not(Box::new(expr))
}

fn equal(key: String, value: String) -> Expr {
    match value.as_str() {
        "true" => Expr::Key(key),
        "false" => not(Expr::Key(key)),
        _ => Expr::Equal(key, value),
    }
}

fn parse(text: &str) -> Parsed<Expr> {
    if text.len() > MAX_CHARS {
        return Err("it is too long".into());
    }
    let mut parser = Parser {
        rest: text,
        depth: 0,
    };
    let expr = parser.or()?;
    parser.skip_space();
    if !parser.rest.is_empty() {
        let next: String = parser.rest.chars().take(10).collect();
        return Err(format!("“{next}” was not expected"));
    }
    Ok(expr)
}

// ------------------------------------------------------------------------ on given facts

/// What a key of a [`Condition`] stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    Is(bool),
    Text(String),
    List(Vec<String>),
}

impl Fact {
    fn holds(&self) -> bool {
        match self {
            Self::Is(is) => *is,
            Self::Text(text) => !text.is_empty(),
            Self::List(_) => true,
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::Is(true) => "true",
            Self::Is(false) => "false",
            Self::Text(text) => text,
            Self::List(_) => "",
        }
    }
}

/// A condition in the same language, tested on facts the caller has: those of an
/// extension's menus and views.
#[derive(Debug)]
pub struct Condition(Expr);

impl Condition {
    pub fn parse(text: &str) -> Result<Self, String> {
        parse(text).map(Self)
    }

    /// Whether it holds. What `fact` doesn't know counts as false and as empty.
    pub fn holds(&self, fact: &dyn Fn(&str) -> Option<Fact>) -> bool {
        holds(&self.0, fact)
    }
}

fn holds(expr: &Expr, fact: &dyn Fn(&str) -> Option<Fact>) -> bool {
    let text = |key: &str| fact(key).map_or_else(String::new, |f| f.text().to_owned());
    match expr {
        Expr::Is(is) => *is,
        Expr::Key(key) => fact(key).is_some_and(|f| f.holds()),
        Expr::Equal(key, value) => text(key) == *value,
        Expr::Compare(key, order, value) => {
            let (Ok(a), Ok(b)) = (text(key).parse::<f64>(), value.parse::<f64>()) else {
                return false;
            };
            match order {
                Order::Less => a < b,
                Order::LessOrEqual => a <= b,
                Order::Greater => a > b,
                Order::GreaterOrEqual => a >= b,
            }
        }
        Expr::Match(key, _, pattern) => pattern.is_match(&text(key)),
        Expr::In(key, list) => match fact(list) {
            Some(Fact::List(list)) => list.contains(&text(key)),
            _ => false,
        },
        Expr::Not(inner) => !holds(inner, fact),
        Expr::And(parts) => parts.iter().all(|part| holds(part, fact)),
        Expr::Or(parts) => parts.iter().any(|part| holds(part, fact)),
    }
}

// ------------------------------------------------------------------------ to a predicate

/// What a condition comes to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Compiled {
    Is(bool),
    Test(Predicate),
}

impl Compiled {
    pub(crate) fn not(self) -> Self {
        match self {
            Self::Is(b) => Self::Is(!b),
            // GPUI's "not" means "nowhere on the path"; twice means "somewhere".
            Self::Test(p) => Self::Test(Predicate::Not(Box::new(p))),
        }
    }

    pub(crate) fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Is(false), _) | (_, Self::Is(false)) => Self::Is(false),
            (Self::Is(true), x) | (x, Self::Is(true)) => x,
            (Self::Test(a), Self::Test(b)) => Self::Test(Predicate::And(a.into(), b.into())),
        }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Is(true), _) | (_, Self::Is(true)) => Self::Is(true),
            (Self::Is(false), x) | (x, Self::Is(false)) => x,
            (Self::Test(a), Self::Test(b)) => Self::Test(Predicate::Or(a.into(), b.into())),
        }
    }
}

/// Holds where a view on the path to the focused one matches `predicate`.
fn somewhere(predicate: Predicate) -> Compiled {
    Compiled::Test(predicate).not().not()
}

/// Holds where a view on the path to the focused one has `context` (a GPUI predicate).
pub(crate) fn in_context(context: &str) -> Compiled {
    match Predicate::parse(context) {
        Ok(predicate) => somewhere(predicate),
        Err(err) => {
            debug_assert!(false, "{context}: {err}");
            Compiled::Is(false)
        }
    }
}

/// A test on a fact's value that GPUI has no operator for.
#[derive(Clone, Debug)]
enum Test {
    Match(Regex),
    Compare(Order, f64),
}

/// The facts the conditions in use ask for.
#[derive(Clone, Debug, Default)]
pub struct Conditions {
    wanted: BTreeSet<&'static str>,
    /// Key, test, and the mark set in the context when it holds.
    tests: Vec<(&'static str, Test, SharedString)>,
}

impl Conditions {
    pub fn is_empty(&self) -> bool {
        self.wanted.is_empty()
    }

    /// Puts the fact `key` into the window's context, if a condition uses it. `value` is
    /// asked only then; `None` and "" mean it has none.
    pub fn set<V: Into<SharedString>>(
        &self,
        context: &mut KeyContext,
        key: &str,
        value: impl FnOnce() -> Option<V>,
    ) {
        debug_assert!(known(key).is_some(), "{key}");
        if !self.wanted.contains(key) {
            return;
        }
        let Some(value) = value().map(Into::into).filter(|v| !v.is_empty()) else {
            return;
        };
        for (_, test, mark) in self.tests.iter().filter(|(k, ..)| *k == key) {
            let holds = match test {
                Test::Match(regex) => regex.is_match(&value),
                Test::Compare(order, right) => value.parse::<f64>().is_ok_and(|left| match order {
                    Order::Less => left < *right,
                    Order::LessOrEqual => left <= *right,
                    Order::Greater => left > *right,
                    Order::GreaterOrEqual => left >= *right,
                }),
            };
            if holds {
                context.add(mark.clone());
            }
        }
        context.set(key.to_owned(), value);
    }

    /// Like [`Self::set`], for facts that are there or not.
    pub fn set_flag(&self, context: &mut KeyContext, key: &str, on: impl FnOnce() -> bool) {
        self.set(context, key, || on().then_some("true"));
    }

    /// Compiles `text`. Names nobody here answers count as not set, as in VS Code; they
    /// are added to `unknown`.
    pub(crate) fn compile(&mut self, text: &str, unknown: &mut BTreeSet<String>) -> Parsed<When> {
        let expr = parse(text)?;
        let mut terminal = false;
        let compiled = self.lower(&expr, unknown, &mut terminal);
        Ok(When {
            text: text.trim().to_owned().into(),
            compiled,
            terminal,
        })
    }

    fn lower(
        &mut self,
        expr: &Expr,
        unknown: &mut BTreeSet<String>,
        terminal: &mut bool,
    ) -> Compiled {
        match expr {
            Expr::Is(b) => Compiled::Is(*b),
            Expr::Not(inner) => self.lower(inner, unknown, terminal).not(),
            Expr::And(parts) => parts.iter().fold(Compiled::Is(true), |all, part| {
                all.and(self.lower(part, unknown, terminal))
            }),
            Expr::Or(parts) => parts.iter().fold(Compiled::Is(false), |any, part| {
                any.or(self.lower(part, unknown, terminal))
            }),
            Expr::Key(key) => {
                *terminal |= TERMINAL_KEYS.contains(&key.as_str());
                match known(key) {
                    Some(Known::View(context)) => in_context(context),
                    Some(Known::Is(b)) => Compiled::Is(b),
                    _ => self.fact(key, unknown, |_, name| Predicate::Identifier(name.into())),
                }
            }
            Expr::Equal(key, value) => self.fact(key, unknown, |_, name| {
                Predicate::Equal(name.into(), value.clone().into())
            }),
            Expr::Match(key, source, regex) => self.fact(key, unknown, |tests, name| {
                let mark = format!("{name} =~ {source}");
                Predicate::Identifier(add_test(tests, name, Test::Match(regex.clone()), mark))
            }),
            Expr::Compare(key, order, right) => {
                let Ok(number) = right.parse::<f64>() else {
                    return Compiled::Is(false);
                };
                self.fact(key, unknown, |tests, name| {
                    let mark = format!("{name} {order:?} {number}");
                    let test = Test::Compare(*order, number);
                    Predicate::Identifier(add_test(tests, name, test, mark))
                })
            }
            Expr::In(key, list) => {
                for name in [key, list] {
                    if known(name).is_none() {
                        unknown.insert(name.clone());
                    }
                }
                Compiled::Is(false)
            }
        }
    }

    /// A test of the fact `key`, noting that it is wanted.
    fn fact(
        &mut self,
        key: &str,
        unknown: &mut BTreeSet<String>,
        test: impl FnOnce(&mut Tests, &'static str) -> Predicate,
    ) -> Compiled {
        let Some((name, known)) = KEYS.iter().find(|(name, _)| *name == key) else {
            unknown.insert(key.to_owned());
            return Compiled::Is(false);
        };
        match known {
            // These are true or false; they have no value to compare.
            Known::View(_) | Known::Is(_) => Compiled::Is(false),
            Known::Flag | Known::Value | Known::EditorFlag | Known::EditorValue => {
                self.wanted.insert(name);
                let holds = somewhere(test(&mut self.tests, name));
                match known {
                    Known::EditorFlag | Known::EditorValue => in_context(context::TEXT).and(holds),
                    _ => holds,
                }
            }
        }
    }
}

type Tests = Vec<(&'static str, Test, SharedString)>;

/// Adds a test unless it is there already; returns its mark.
fn add_test(tests: &mut Tests, key: &'static str, test: Test, mark: String) -> SharedString {
    if let Some((.., there)) = tests.iter().find(|(.., m)| *m == mark) {
        return there.clone();
    }
    let mark = SharedString::from(mark);
    tests.push((key, test, mark.clone()));
    mark
}

/// A user's condition, ready to use.
#[derive(Clone, Debug)]
pub struct When {
    /// As written.
    pub text: SharedString,
    pub(crate) compiled: Compiled,
    /// It says something about the terminal having the focus.
    pub(crate) terminal: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{COMMANDS, context_label};

    /// Whether `when` holds in a window with `facts`, on the path of `views`.
    fn holds(when: &str, facts: &[(&str, &str)], views: &[&str]) -> bool {
        let mut conditions = Conditions::default();
        let when = conditions.compile(when, &mut BTreeSet::new()).unwrap();
        let mut stack: Vec<KeyContext> = (views.iter())
            .map(|v| KeyContext::parse(v).unwrap())
            .collect();
        for (key, value) in facts {
            conditions.set(&mut stack[0], key, || Some(value.to_string()));
        }
        match when.compiled {
            Compiled::Is(b) => b,
            // At any depth or none: conditions are about the whole path.
            Compiled::Test(p) => {
                let depth = p.depth_of(&stack);
                assert!(depth.is_none_or(|d| d == stack.len()));
                depth.is_some()
            }
        }
    }

    const EDITOR: &[&str] = &["Workspace", "Editor mode = full"];
    const TERMINAL: &[&str] = &["Workspace debugging", "Terminal"];

    #[test]
    fn conditions_look_at_the_whole_path() {
        assert!(holds("editorTextFocus", &[], EDITOR));
        assert!(!holds("editorTextFocus", &[], TERMINAL));
        assert!(holds("inDebugMode && terminalFocus", &[], TERMINAL));
        assert!(!holds("inDebugMode && !terminalFocus", &[], TERMINAL));
        assert!(holds("!inDebugMode && !terminalFocus", &[], EDITOR));
        assert!(holds("!(inDebugMode || terminalFocus)", &[], EDITOR));
        assert!(holds("terminalFocus || editorFocus && !isWeb", &[], EDITOR));
        assert!(holds("editorTextFocus == true", &[], EDITOR));
        assert!(holds("terminalFocus != true", &[], EDITOR));
        assert!(holds("terminalFocus==false", &[], EDITOR));
        assert_eq!(holds("isWindows", &[], EDITOR), cfg!(windows));
    }

    #[test]
    fn facts_are_compared() {
        let facts = [
            ("resourceExtname", ".tsx"),
            ("resourceFilename", "my file.tsx"),
            ("editorLangId", "typescriptreact"),
            ("workspaceFolderCount", "1"),
            ("sideBarVisible", "true"),
        ];
        let yes = |when| assert!(holds(when, &facts, EDITOR), "{when}");
        let no = |when| assert!(!holds(when, &facts, EDITOR), "{when}");
        yes("resourceExtname == .tsx");
        yes("resourceExtname == '.tsx' && sideBarVisible");
        yes("resourceFilename == 'my file.tsx'");
        yes("resourceFilename && !panelVisible");
        no("resourceExtname != .tsx");
        yes("debugState != 'running'");
        yes(r"resourceExtname =~ /^\.(ts|js)x?$/");
        yes(r"resourceExtname =~ /TSX/i && editorTextFocus");
        no(r"resourceExtname =~ /TSX/");
        yes("workspaceFolderCount >= 1 && workspaceFolderCount < 2");
        no("workspaceFolderCount > 1");
        no("workspaceFolderCount > many");
        yes("editorLangId == typescriptreact");
        // About the editor only while it has the focus.
        assert!(!holds("editorLangId == typescriptreact", &facts, TERMINAL));
        assert!(holds("resourceExtname == .tsx", &facts, TERMINAL));
    }

    #[test]
    fn unknown_names_are_not_set_and_are_reported() {
        assert!(holds("editorTextFocus && !vim.active", &[], EDITOR));
        assert!(!holds("config.editor.wordWrap == 'on'", &[], EDITOR));
        assert!(holds("resourceFilename not in some.list", &[], EDITOR));
        let mut unknown = BTreeSet::new();
        let text = "vim.active && x in list && editorFocus && y =~ /a/";
        Conditions::default().compile(text, &mut unknown).unwrap();
        assert_eq!(
            unknown.into_iter().collect::<Vec<_>>(),
            ["list", "vim.active", "x", "y"]
        );
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |text: &str| parse(text).unwrap_err();
        assert_eq!(error("editorFocus &&"), "it ends too early");
        assert_eq!(error("(editorFocus"), "a “)” is missing");
        assert_eq!(error("a == 'b"), "a “'” is missing");
        assert_eq!(error("a b"), "“b” was not expected");
        assert_eq!(error("a =~ /(/"), "the pattern /(/ can't be used here");
        assert_eq!(error("a =~ /x"), "the pattern has no closing “/”");
        assert_eq!(error("a & b"), "“& b” was not expected");
        assert!(error(&"(".repeat(1000)).contains("deeply"));
        assert!(error(&"a".repeat(MAX_CHARS + 1)).contains("long"));
        // No pattern takes long to match or much memory.
        assert!(parse("a =~ /(((x{100}){100}){100}){100}/").is_err());
        // Not split inside a character.
        for text in ["é", "a == é", "a =~ /é/é", "é in é", "'é'"] {
            let _ = parse(text);
        }
    }

    #[test]
    fn only_facts_in_use_are_worked_out() {
        let mut conditions = Conditions::default();
        assert!(conditions.is_empty());
        let mut unknown = BTreeSet::new();
        let twice = "resourceExtname =~ /a/ || resourceExtname =~ /a/";
        conditions.compile(twice, &mut unknown).unwrap();
        assert_eq!(conditions.tests.len(), 1);
        let mut context = KeyContext::default();
        conditions.set(&mut context, "resourcePath", || -> Option<String> {
            panic!("not wanted")
        });
        assert!(context.is_empty());
    }

    /// The conditions shown for the default shortcuts can be pasted into the file.
    #[test]
    fn default_conditions_are_understood() {
        for command in COMMANDS {
            let label = context_label(command.context);
            assert!(!label.is_empty() || command.context == context::WORKSPACE);
            if !label.is_empty() {
                let mut unknown = BTreeSet::new();
                let when = Conditions::default().compile(label, &mut unknown).unwrap();
                assert!(unknown.is_empty(), "{label}");
                assert!(matches!(when.compiled, Compiled::Test(_)), "{label}");
            }
        }
        for (key, known) in KEYS {
            if let Known::View(context) = known {
                assert!(Predicate::parse(context).is_ok(), "{key}");
            }
        }
    }

    #[test]
    fn conditions_are_tested_on_given_facts() {
        let fact = |key: &str| match key {
            "resourceExtname" => Some(Fact::Text(".html".into())),
            "count" => Some(Fact::Text("3".into())),
            "ready" => Some(Fact::Is(true)),
            "kinds" => Some(Fact::List(vec![".html".into(), ".xml".into()])),
            _ => None,
        };
        let holds = |text: &str| Condition::parse(text).unwrap().holds(&fact);
        for yes in [
            "ready",
            "resourceExtname == .html && !other",
            r"resourceExtname =~ /\.(html|xml)$/ && count > 2",
            "resourceExtname in kinds",
            "other || ready == true",
            "other != 'x'",
        ] {
            assert!(holds(yes), "{yes}");
        }
        for no in [
            "other",
            "count < 3",
            "other in kinds",
            "ready in other",
            "!ready",
            "other > 1",
        ] {
            assert!(!holds(no), "{no}");
        }
        assert!(Condition::parse("a &&").is_err());
    }
}
