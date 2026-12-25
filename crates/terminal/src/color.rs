//! Terminal colors: the theme's palette, and how a cell's color resolves against it.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// The colors a theme gives the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Black, red, green, yellow, blue, magenta, cyan, white, then their bright versions.
    pub ansi: [Rgb; 16],
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        let rgb = |v: u32| Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        };
        Self {
            ansi: [
                0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
                0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xe5e5e5,
            ]
            .map(rgb),
            foreground: rgb(0xcccccc),
            background: rgb(0x1e1e1e),
            cursor: rgb(0xcccccc),
            selection: rgb(0x264f78),
        }
    }
}

/// The six levels of each channel in the 256-color cube.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

impl Palette {
    /// Color `index` of the 256-color table (0-15 from the theme).
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                let i = index - 16;
                Rgb {
                    r: CUBE[(i / 36) as usize],
                    g: CUBE[(i / 6 % 6) as usize],
                    b: CUBE[(i % 6) as usize],
                }
            }
            232..=255 => {
                let level = 8 + (index - 232) * 10;
                Rgb {
                    r: level,
                    g: level,
                    b: level,
                }
            }
        }
    }

    /// The color a program set or asked for, with colors the program redefined
    /// (OSC 4/10/11) taking precedence over the theme.
    pub fn resolve(&self, color: Color, overrides: &Colors) -> Rgb {
        match color {
            Color::Spec(rgb) => rgb,
            Color::Indexed(index) => overrides[index as usize].unwrap_or(self.indexed(index)),
            Color::Named(name) => {
                if let Some(rgb) = overrides[name as usize] {
                    return rgb;
                }
                self.named(name)
            }
        }
    }

    fn named(&self, name: NamedColor) -> Rgb {
        use NamedColor::*;
        let index = name as usize;
        match name {
            Foreground | BrightForeground => self.foreground,
            Background => self.background,
            Cursor => self.cursor,
            DimForeground => dim(self.foreground),
            DimBlack | DimRed | DimGreen | DimYellow | DimBlue | DimMagenta | DimCyan
            | DimWhite => dim(self.ansi[index - DimBlack as usize]),
            _ if index < 16 => self.ansi[index],
            _ => self.foreground,
        }
    }

    /// A color for answering a program's color query (OSC 4/10/11/12).
    pub fn for_query(&self, index: usize) -> Rgb {
        match index {
            0..=255 => self.indexed(index as u8),
            256 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            _ => self.foreground,
        }
    }
}

/// Faint text: two thirds of the brightness.
pub fn dim(c: Rgb) -> Rgb {
    let scale = |v: u8| (v as u16 * 2 / 3) as u8;
    Rgb {
        r: scale(c.r),
        g: scale(c.g),
        b: scale(c.b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_256_color_table() {
        let p = Palette::default();
        assert_eq!(p.indexed(1), p.ansi[1]);
        assert_eq!(p.indexed(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(p.indexed(196), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(
            p.indexed(231),
            Rgb {
                r: 255,
                g: 255,
                b: 255
            }
        );
        assert_eq!(p.indexed(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(
            p.indexed(255),
            Rgb {
                r: 238,
                g: 238,
                b: 238
            }
        );
    }

    #[test]
    fn programs_can_redefine_colors() {
        let p = Palette::default();
        let mut overrides = Colors::default();
        let pink = Rgb {
            r: 255,
            g: 0,
            b: 128,
        };
        overrides[NamedColor::Red as usize] = Some(pink);
        assert_eq!(p.resolve(Color::Named(NamedColor::Red), &overrides), pink);
        assert_eq!(p.resolve(Color::Indexed(1), &overrides), pink);
        assert_eq!(
            p.resolve(Color::Named(NamedColor::Foreground), &overrides),
            p.foreground
        );
        assert_eq!(
            p.resolve(Color::Named(NamedColor::DimRed), &Colors::default()),
            dim(p.ansi[1])
        );
    }
}
