//! The font of code and of the terminal, which the user can choose.
//!
//! What is wanted is a list like VS Code's (`Fira Code, 'JetBrains Mono', monospace`).
//! Which of them is installed is looked up once, when text is first drawn with it, and
//! only when a font was chosen: the names of all fonts take a moment to read.

use std::sync::RwLock;

use gpui::{App, SharedString};

use crate::theme::{FONT_FAMILY, FONT_SIZE, LINE_HEIGHT};

pub const MIN_SIZE: f32 = 6.;
pub const MAX_SIZE: f32 = 100.;
const MAX_LINE_HEIGHT: f32 = 300.;
/// As in VS Code: smaller line heights are a multiple of the font size.
const SMALLEST_IN_PIXELS: f32 = 8.;
/// Names after this many are not looked for.
const MAX_FAMILIES: usize = 20;

/// Sizes are at 100% zoom: draw with [`crate::theme::scaled`].
#[derive(Clone, Debug, PartialEq)]
pub struct CodeFont {
    pub family: SharedString,
    pub size: f32,
    pub line_height: f32,
}

struct State {
    /// The names asked for. Empty for the default.
    wanted: Vec<String>,
    /// Which is used; not known until text is drawn.
    family: Option<SharedString>,
    size: f32,
    line_height: f32,
    terminal_size: f32,
}

static STATE: RwLock<State> = RwLock::new(State {
    wanted: Vec::new(),
    family: None,
    size: FONT_SIZE,
    line_height: LINE_HEIGHT,
    terminal_size: FONT_SIZE,
});

/// Chooses the font. `line_height` is 0 to follow the size, a multiple of it below 8,
/// else pixels. Numbers out of range are brought into it. Text changes on the next frame.
pub fn set(families: &str, size: Option<f64>, line_height: f64, terminal_size: Option<f64>) {
    let wanted = names(families);
    let size = in_range(size);
    let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
    if state.wanted != wanted {
        state.wanted = wanted;
        state.family = None;
    }
    state.size = size;
    state.line_height = pixels(line_height as f32, size);
    state.terminal_size = in_range(terminal_size);
}

/// The font of code.
pub fn code(cx: &App) -> CodeFont {
    let (family, size, line_height) = read(cx, |s| (s.size, s.line_height));
    CodeFont {
        family,
        size,
        line_height,
    }
}

/// The font of the terminal, and its size.
pub fn terminal(cx: &App) -> (SharedString, f32) {
    let (family, size, _) = read(cx, |s| (s.terminal_size, 0.));
    (family, size)
}

/// What is wrong with the choice: none of the fonts is installed.
pub fn problem(cx: &App) -> Option<String> {
    let used = code(cx).family;
    let state = STATE.read().unwrap_or_else(|p| p.into_inner());
    let first = state.wanted.first()?;
    let found = (state.wanted.iter()).any(|name| is_generic(name) || same(name, &used));
    (!found).then(|| format!("The font \"{first}\" is not installed: {used} is used."))
}

fn read(cx: &App, sizes: impl Fn(&State) -> (f32, f32)) -> (SharedString, f32, f32) {
    {
        let state = STATE.read().unwrap_or_else(|p| p.into_inner());
        let (size, line_height) = sizes(&state);
        if let Some(family) = &state.family {
            return (family.clone(), size, line_height);
        }
    }
    let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
    let family = match state.wanted.is_empty() {
        true => FONT_FAMILY.into(),
        false => choose(&state.wanted, &cx.text_system().all_font_names()),
    };
    state.family = Some(family.clone());
    let (size, line_height) = sizes(&state);
    (family, size, line_height)
}

/// The names in a list as CSS has them.
fn names(families: &str) -> Vec<String> {
    (families.split(','))
        .map(|name| name.trim().trim_matches(['"', '\'']).trim())
        .filter(|name| !name.is_empty())
        .take(MAX_FAMILIES)
        .map(str::to_owned)
        .collect()
}

/// The first font that is installed, under the name it is installed with.
fn choose(wanted: &[String], installed: &[String]) -> SharedString {
    for name in wanted {
        if is_generic(name) {
            break;
        }
        if let Some(found) = installed.iter().find(|i| same(i, name)) {
            return found.clone().into();
        }
    }
    FONT_FAMILY.into()
}

/// CSS's name for any font of this kind, which is ours.
fn is_generic(name: &str) -> bool {
    name.eq_ignore_ascii_case("monospace")
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn in_range(size: Option<f64>) -> f32 {
    match size {
        Some(size) if size.is_finite() => (size as f32).clamp(MIN_SIZE, MAX_SIZE),
        _ => FONT_SIZE,
    }
}

fn pixels(line_height: f32, size: f32) -> f32 {
    let automatic = (size * LINE_HEIGHT / FONT_SIZE).round();
    let height = match line_height {
        h if !h.is_finite() || h <= 0. => automatic,
        h if h < SMALLEST_IN_PIXELS => (h * size).round(),
        h => h,
    };
    height.clamp(SMALLEST_IN_PIXELS, MAX_LINE_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_fonts_is_read_like_css() {
        assert_eq!(
            names(" Fira Code, 'JetBrains Mono',\"Cascadia\" ,, monospace"),
            ["Fira Code", "JetBrains Mono", "Cascadia", "monospace"]
        );
        assert!(names("").is_empty() && names(" , ''").is_empty());
        assert_eq!(names(&"a,".repeat(1000)).len(), MAX_FAMILIES);
    }

    #[test]
    fn the_first_installed_font_is_used() {
        let installed = ["Arial", "JetBrains Mono"].map(str::to_owned);
        let choose = |list: &str| choose(&names(list), &installed).to_string();
        assert_eq!(choose("Fira Code, jetbrains mono, Arial"), "JetBrains Mono");
        assert_eq!(choose("Fira Code"), FONT_FAMILY);
        assert_eq!(choose("Fira Code, monospace, Arial"), FONT_FAMILY);
    }

    #[test]
    fn sizes_stay_in_range() {
        assert_eq!(in_range(None), FONT_SIZE);
        assert_eq!(in_range(Some(f64::NAN)), FONT_SIZE);
        assert_eq!(in_range(Some(1e300)), MAX_SIZE);
        assert_eq!(in_range(Some(0.)), MIN_SIZE);
        assert_eq!(in_range(Some(1000.)), MAX_SIZE);
        assert_eq!(pixels(0., FONT_SIZE), LINE_HEIGHT);
        assert_eq!(pixels(-3., FONT_SIZE), LINE_HEIGHT);
        assert_eq!(pixels(1.5, 20.), 30.);
        assert_eq!(pixels(25., 14.), 25.);
        assert_eq!(pixels(0.01, 14.), SMALLEST_IN_PIXELS);
        assert_eq!(pixels(1e9, 14.), MAX_LINE_HEIGHT);
    }
}
