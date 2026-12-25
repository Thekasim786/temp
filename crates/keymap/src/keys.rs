//! Key sequences in VS Code's syntax (`ctrl+shift+k`, chords as `ctrl+k ctrl+t`),
//! compared structurally, converted to GPUI's syntax, and formatted for display.

/// The OS whose shortcut conventions apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

/// One keystroke: modifiers and a key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Stroke {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Cmd on macOS, the Windows key on Windows, Super on Linux.
    pub meta: bool,
    /// Lowercase key name as GPUI reports it: `k`, `enter`, `f5`, `[`, `pageup`.
    pub key: String,
}

/// A keystroke or a chord of up to four keystrokes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeySequence(pub Vec<Stroke>);

/// Named keys GPUI understands, under the names VS Code uses.
const NAMED_KEYS: &[&str] = &[
    "enter",
    "escape",
    "tab",
    "space",
    "backspace",
    "delete",
    "insert",
    "home",
    "end",
    "pageup",
    "pagedown",
    "up",
    "down",
    "left",
    "right",
    "menu",
];

/// VS Code names that map to a different GPUI key.
fn alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "esc" => "escape",
        "return" => "enter",
        "del" => "delete",
        "ins" => "insert",
        "contextmenu" => "menu",
        "uparrow" => "up",
        "downarrow" => "down",
        "leftarrow" => "left",
        "rightarrow" => "right",
        "numpad_add" => "+",
        "numpad_subtract" => "-",
        "numpad_multiply" => "*",
        "numpad_divide" => "/",
        "numpad_decimal" => ".",
        "numpad0" => "0",
        "numpad1" => "1",
        "numpad2" => "2",
        "numpad3" => "3",
        "numpad4" => "4",
        "numpad5" => "5",
        "numpad6" => "6",
        "numpad7" => "7",
        "numpad8" => "8",
        "numpad9" => "9",
        _ => return None,
    })
}

fn is_function_key(name: &str) -> bool {
    name.strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

fn normalize_key(name: &str) -> Result<String, String> {
    if let Some(key) = alias(name) {
        return Ok(key.to_string());
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_whitespace() && !c.is_control() => {
            return Ok(c.to_lowercase().collect());
        }
        _ => {}
    }
    if NAMED_KEYS.contains(&name) || is_function_key(name) {
        Ok(name.to_string())
    } else {
        Err(format!("unknown key \"{name}\""))
    }
}

impl Stroke {
    /// Parses one keystroke such as `ctrl+shift+k` or `cmd+=`.
    pub fn parse(source: &str) -> Result<Self, String> {
        let lower = source.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Err("empty keystroke".into());
        }
        // The key itself may be "+" ("ctrl++").
        let (mods, key) = match lower.strip_suffix("++") {
            Some(mods) => (mods, "+"),
            None if lower == "+" => ("", "+"),
            None => match lower.rsplit_once('+') {
                Some((mods, key)) => (mods, key),
                None => ("", lower.as_str()),
            },
        };
        let mut stroke = Stroke {
            ctrl: false,
            shift: false,
            alt: false,
            meta: false,
            key: normalize_key(key).map_err(|e| format!("{e} in \"{source}\""))?,
        };
        for m in mods.split('+').filter(|m| !m.is_empty()) {
            let flag = match m {
                "ctrl" | "control" => &mut stroke.ctrl,
                "shift" => &mut stroke.shift,
                "alt" | "option" | "opt" => &mut stroke.alt,
                "cmd" | "meta" | "win" | "super" => &mut stroke.meta,
                other => return Err(format!("unknown modifier \"{other}\" in \"{source}\"")),
            };
            *flag = true;
        }
        Ok(stroke)
    }

    /// GPUI keystroke syntax: `ctrl-shift-k`.
    fn write_gpui(&self, out: &mut String) {
        for (on, name) in [
            (self.ctrl, "ctrl-"),
            (self.alt, "alt-"),
            (self.shift, "shift-"),
            (self.meta, "cmd-"),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(&self.key);
    }

    /// VS Code syntax for this OS, as written to `keybindings.json`.
    fn write_vscode(&self, os: Os, out: &mut String) {
        let meta = match os {
            Os::Mac => "cmd+",
            Os::Windows => "win+",
            Os::Linux => "meta+",
        };
        for (on, name) in [
            (self.ctrl, "ctrl+"),
            (self.shift, "shift+"),
            (self.alt, "alt+"),
            (self.meta, meta),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(&self.key);
    }

    /// Human-readable form: `Ctrl+Shift+K` (Windows, Linux) or `⇧⌘K` (macOS).
    fn write_label(&self, os: Os, out: &mut String) {
        let key = key_label(&self.key, os);
        if os == Os::Mac {
            for (on, symbol) in [
                (self.ctrl, "⌃"),
                (self.alt, "⌥"),
                (self.shift, "⇧"),
                (self.meta, "⌘"),
            ] {
                if on {
                    out.push_str(symbol);
                }
            }
            out.push_str(&key);
        } else {
            let meta = if os == Os::Windows { "Win+" } else { "Super+" };
            for (on, name) in [
                (self.ctrl, "Ctrl+"),
                (self.shift, "Shift+"),
                (self.alt, "Alt+"),
                (self.meta, meta),
            ] {
                if on {
                    out.push_str(name);
                }
            }
            out.push_str(&key);
        }
    }
}

fn key_label(key: &str, os: Os) -> String {
    let mac = os == Os::Mac;
    let named = match key {
        "enter" => Some(if mac { "↩" } else { "Enter" }),
        "escape" => Some(if mac { "⎋" } else { "Esc" }),
        "tab" => Some(if mac { "⇥" } else { "Tab" }),
        "space" => Some("Space"),
        "backspace" => Some(if mac { "⌫" } else { "Backspace" }),
        "delete" => Some(if mac { "⌦" } else { "Delete" }),
        "insert" => Some("Insert"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "up" => Some(if mac { "↑" } else { "UpArrow" }),
        "down" => Some(if mac { "↓" } else { "DownArrow" }),
        "left" => Some(if mac { "←" } else { "LeftArrow" }),
        "right" => Some(if mac { "→" } else { "RightArrow" }),
        _ => None,
    };
    match named {
        Some(label) => label.to_string(),
        None => key.to_uppercase(),
    }
}

impl KeySequence {
    /// Parses `ctrl+k ctrl+t` style text. Up to four keystrokes.
    pub fn parse(source: &str) -> Result<Self, String> {
        let strokes = source
            .split_whitespace()
            .map(Stroke::parse)
            .collect::<Result<Vec<_>, _>>()?;
        match strokes.len() {
            0 => Err("empty key".into()),
            1..=4 => Ok(Self(strokes)),
            _ => Err(format!("\"{source}\" has more than four keystrokes")),
        }
    }

    pub fn to_gpui(&self) -> String {
        let mut out = String::new();
        for (i, stroke) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            stroke.write_gpui(&mut out);
        }
        out
    }

    pub fn to_vscode(&self, os: Os) -> String {
        let mut out = String::new();
        for (i, stroke) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            stroke.write_vscode(os, &mut out);
        }
        out
    }

    pub fn label(&self, os: Os) -> String {
        let mut out = String::new();
        for (i, stroke) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            stroke.write_label(os, &mut out);
        }
        out
    }

    /// From GPUI's keystroke (used when recording a new shortcut).
    pub fn push_gpui(&mut self, keystroke: &gpui::Keystroke) {
        let m = &keystroke.modifiers;
        self.0.push(Stroke {
            ctrl: m.control,
            shift: m.shift,
            alt: m.alt,
            meta: m.platform,
            key: keystroke.key.to_ascii_lowercase(),
        });
    }

    /// Whether this sequence is a bare modifier press (not bindable).
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for KeySequence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_gpui())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_structurally() {
        let a = KeySequence::parse("ctrl+shift+k").unwrap();
        let b = KeySequence::parse("Shift+Ctrl+K").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.to_gpui(), "ctrl-shift-k");
        assert_eq!(a.label(Os::Windows), "Ctrl+Shift+K");
        assert_eq!(a.label(Os::Mac), "⌃⇧K");

        let chord = KeySequence::parse("ctrl+k ctrl+t").unwrap();
        assert_eq!(chord.to_gpui(), "ctrl-k ctrl-t");
        assert_eq!(chord.to_vscode(Os::Linux), "ctrl+k ctrl+t");
    }

    #[test]
    fn special_keys() {
        assert_eq!(KeySequence::parse("ctrl++").unwrap().to_gpui(), "ctrl-+");
        assert_eq!(KeySequence::parse("ctrl+-").unwrap().to_gpui(), "ctrl--");
        assert_eq!(
            KeySequence::parse("ctrl+numpad_add").unwrap().to_gpui(),
            "ctrl-+"
        );
        assert_eq!(KeySequence::parse("cmd+[").unwrap().to_gpui(), "cmd-[");
        assert_eq!(
            KeySequence::parse("shift+f12").unwrap().to_gpui(),
            "shift-f12"
        );
        assert_eq!(
            KeySequence::parse("cmd+shift+z")
                .unwrap()
                .to_vscode(Os::Mac),
            "shift+cmd+z"
        );
        assert_eq!(
            KeySequence::parse("alt+up").unwrap().label(Os::Windows),
            "Alt+UpArrow"
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(KeySequence::parse("").is_err());
        assert!(KeySequence::parse("ctrl+").is_err());
        assert!(KeySequence::parse("hyper+k").is_err());
        assert!(KeySequence::parse("ctrl+oem_102").is_err());
        assert!(KeySequence::parse("a b c d e").is_err());
    }

    #[test]
    fn every_gpui_form_parses_in_gpui() {
        for src in [
            "ctrl-+",
            "ctrl--",
            "cmd-[",
            "ctrl-shift-k",
            "alt-f4",
            "ctrl-`",
        ] {
            assert!(gpui::Keystroke::parse(src).is_ok(), "{src}");
        }
    }
}
