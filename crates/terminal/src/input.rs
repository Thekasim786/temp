//! Turning keys, pastes and mouse events into the bytes a terminal program expects
//! (xterm conventions). Pure functions, so every rule is tested.

/// Modifier keys held during a key press or mouse event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    /// xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    fn param(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }

    fn any(self) -> bool {
        self.shift || self.alt || self.ctrl
    }
}

/// The bytes for a key press, or `None` when the key produces ordinary text, which
/// arrives through text input instead (so keyboard layouts and input methods work).
///
/// `key` is the key's name ("enter", "up", "f5", "a", ...), `key_char` the character it
/// types with the current layout, if any. `app_cursor` is the terminal's application
/// cursor mode (arrows send `ESC O A` instead of `ESC [ A`).
pub fn encode_key(
    key: &str,
    key_char: Option<&str>,
    mods: Mods,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    // AltGr arrives as Ctrl+Alt with the character it types: that is text.
    if mods.ctrl && mods.alt && key_char.is_some_and(|c| !c.is_empty() && c != key) {
        return None;
    }
    let csi = |final_byte: char| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[1;{}{final_byte}", mods.param()).into_bytes()
        } else if app_cursor {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[{code};{}~", mods.param()).into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let ss3 = |final_byte: char| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[1;{}{final_byte}", mods.param()).into_bytes()
        } else {
            format!("\x1bO{final_byte}").into_bytes()
        }
    };
    let with_alt = |bytes: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if mods.alt {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        out
    };

    let bytes = match key {
        "up" => csi('A'),
        "down" => csi('B'),
        "right" => csi('C'),
        "left" => csi('D'),
        "home" => csi('H'),
        "end" => csi('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => ss3('P'),
        "f2" => ss3('Q'),
        "f3" => ss3('R'),
        "f4" => ss3('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "enter" => with_alt(b"\r"),
        "escape" => with_alt(b"\x1b"),
        "tab" if mods.shift => b"\x1b[Z".to_vec(),
        "tab" => with_alt(b"\t"),
        "backspace" if mods.ctrl => with_alt(b"\x08"),
        "backspace" => with_alt(b"\x7f"),
        // Ctrl+Space usually also types a space on Windows; leave it to text input.
        "space" if mods.alt && !mods.ctrl => b"\x1b ".to_vec(),
        _ if mods.ctrl => {
            let control = control_byte(key)?;
            with_alt(&[control])
        }
        _ if mods.alt => {
            // Alt+key sends ESC before the character (the "meta sends escape" convention).
            let text = key_char.filter(|c| !c.is_empty()).unwrap_or(key);
            if text.chars().count() != 1 {
                return None;
            }
            with_alt(text.as_bytes())
        }
        _ => return None,
    };
    Some(bytes)
}

/// The control character for Ctrl+`key`, as terminals have always sent it.
fn control_byte(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' | '-' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

/// Pasted text as bytes for the shell.
///
/// Line breaks become carriage returns, as typing Enter would. Escape and other control
/// characters (except tab) are removed: pasted text must never be able to act as a key
/// press or end bracketed-paste mode early, which is how "paste-jacking" runs commands.
/// With `bracketed`, the text is wrapped so the shell knows it was pasted.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    let mut chars = text.chars().peekable();
    let mut buf = [0u8; 4];
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(b'\r');
            }
            '\n' => out.push(b'\r'),
            '\t' => out.push(b'\t'),
            c if c.is_control() => {}
            c => out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
        }
    }
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
    out
}

/// Whether pasting `text` would run commands right away: it has a line break and the
/// shell is not in bracketed-paste mode (which lets it hold pasted lines for review).
pub fn paste_runs_commands(text: &str, bracketed: bool) -> bool {
    !bracketed && text.trim_end_matches(['\r', '\n']).contains(['\r', '\n'])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    /// Moved with the button held.
    Drag,
}

/// A mouse report for a program that asked for mouse input (`col`, `row` from 0).
/// `sgr` selects the modern encoding, which has no coordinate limit; the old one can
/// only describe cells up to 222, so events beyond that are not sent.
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    col: usize,
    row: usize,
    mods: Mods,
    sgr: bool,
) -> Option<Vec<u8>> {
    let mut code: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    if action == MouseAction::Drag {
        code += 32;
    }
    code += 4 * mods.shift as u32 + 8 * mods.alt as u32 + 16 * mods.ctrl as u32;
    if sgr {
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{};{}{end}", col + 1, row + 1).into_bytes());
    }
    if action == MouseAction::Release {
        // The old encoding cannot say which button was released.
        code = 3 + (code & !3 & !64);
    }
    let (x, y) = (col + 1 + 32, row + 1 + 32);
    if x > 255 || y > 255 {
        return None;
    }
    Some(vec![0x1b, b'[', b'M', (32 + code) as u8, x as u8, y as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: false,
    };
    const CTRL: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: true,
    };
    const ALT: Mods = Mods {
        shift: false,
        alt: true,
        ctrl: false,
    };
    const SHIFT: Mods = Mods {
        shift: true,
        alt: false,
        ctrl: false,
    };

    fn key(k: &str, c: Option<&str>, m: Mods) -> Option<Vec<u8>> {
        encode_key(k, c, m, false)
    }

    #[test]
    fn printable_keys_are_left_to_text_input() {
        assert_eq!(key("a", Some("a"), NONE), None);
        assert_eq!(key("a", Some("A"), SHIFT), None);
        assert_eq!(key("space", Some(" "), NONE), None);
        // AltGr+Q types @ on a German layout.
        let altgr = Mods {
            ctrl: true,
            alt: true,
            shift: false,
        };
        assert_eq!(key("q", Some("@"), altgr), None);
    }

    #[test]
    fn special_keys() {
        assert_eq!(key("enter", None, NONE).unwrap(), b"\r");
        assert_eq!(key("backspace", None, NONE).unwrap(), b"\x7f");
        assert_eq!(key("backspace", None, CTRL).unwrap(), b"\x08");
        assert_eq!(key("tab", None, SHIFT).unwrap(), b"\x1b[Z");
        assert_eq!(key("escape", None, NONE).unwrap(), b"\x1b");
        assert_eq!(key("delete", None, NONE).unwrap(), b"\x1b[3~");
        assert_eq!(key("f1", None, NONE).unwrap(), b"\x1bOP");
        assert_eq!(key("f5", None, NONE).unwrap(), b"\x1b[15~");
        assert_eq!(key("f12", None, NONE).unwrap(), b"\x1b[24~");
    }

    #[test]
    fn arrows_follow_cursor_mode_and_modifiers() {
        assert_eq!(key("up", None, NONE).unwrap(), b"\x1b[A");
        assert_eq!(encode_key("up", None, NONE, true).unwrap(), b"\x1bOA");
        assert_eq!(key("left", None, CTRL).unwrap(), b"\x1b[1;5D");
        assert_eq!(key("right", None, SHIFT).unwrap(), b"\x1b[1;2C");
        assert_eq!(key("pageup", None, SHIFT).unwrap(), b"\x1b[5;2~");
    }

    #[test]
    fn control_and_alt_combinations() {
        assert_eq!(key("c", Some("c"), CTRL).unwrap(), [0x03]);
        assert_eq!(key("z", Some("z"), CTRL).unwrap(), [0x1a]);
        assert_eq!(key("[", Some("["), CTRL).unwrap(), [0x1b]);
        assert_eq!(key("2", Some("2"), CTRL).unwrap(), [0x00]);
        assert_eq!(key("b", Some("b"), ALT).unwrap(), b"\x1bb");
        assert_eq!(key("enter", None, ALT).unwrap(), b"\x1b\r");
        // Keys with no control character are not sent.
        assert_eq!(key("f13", None, NONE), None);
        assert_eq!(key("ü", Some("ü"), CTRL), None);
    }

    #[test]
    fn pastes_cannot_inject_keys() {
        assert_eq!(encode_paste("ls\r\ncd x\n", false), b"ls\rcd x\r");
        // An embedded end-of-paste marker and other control characters are dropped.
        assert_eq!(
            encode_paste("a\x1b[201~rm -rf /\x03b", true),
            b"\x1b[200~a[201~rm -rf /b\x1b[201~"
        );
        assert_eq!(encode_paste("tab\there", false), b"tab\there");
        assert_eq!(encode_paste("é漢", false), "é漢".as_bytes());
    }

    #[test]
    fn multi_line_pastes_are_flagged_only_without_bracketed_paste() {
        assert!(paste_runs_commands("a\nb", false));
        assert!(!paste_runs_commands("a\nb", true));
        assert!(!paste_runs_commands("one line\n", false));
        assert!(!paste_runs_commands("word", false));
    }

    #[test]
    fn mouse_reports() {
        use MouseAction::*;
        use MouseButton::*;
        assert_eq!(
            encode_mouse(Left, Press, 0, 0, NONE, true).unwrap(),
            b"\x1b[<0;1;1M"
        );
        assert_eq!(
            encode_mouse(Left, Release, 9, 4, NONE, true).unwrap(),
            b"\x1b[<0;10;5m"
        );
        assert_eq!(
            encode_mouse(WheelDown, Press, 2, 3, CTRL, true).unwrap(),
            b"\x1b[<81;3;4M"
        );
        assert_eq!(
            encode_mouse(Left, Drag, 1, 1, NONE, true).unwrap(),
            b"\x1b[<32;2;2M"
        );
        assert_eq!(
            encode_mouse(Left, Press, 0, 0, NONE, false).unwrap(),
            [0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(
            encode_mouse(Right, Release, 0, 0, NONE, false).unwrap(),
            [0x1b, b'[', b'M', 35, 33, 33]
        );
        // Too far right for the old encoding.
        assert_eq!(encode_mouse(Left, Press, 300, 0, NONE, false), None);
    }
}
