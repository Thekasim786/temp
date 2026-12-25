//! Web pages of VS Code extensions, in the web view the system comes with (ADR-041).
//!
//! On Windows that is WebView2. It runs in processes of its own, which start with the first
//! page and end with the last one: an editor without a page pays nothing. Other systems have
//! no pages yet, and [`Page::new`] says so.
//!
//! A page is untrusted. What it gets and what it can do is decided here:
//! - Its text and its files come from this crate, under an address that exists nowhere else
//!   ([`Site`]). Files are read inside [`Options::roots`] only.
//! - Without [`Options::network`] it reaches no other address, by no way a browser has.
//! - It can't lead the page elsewhere, open windows, download, ask for the camera or the
//!   place of the user, or show dialogs that look like the system's: alerts and WebAuthn are
//!   refused. What is left is the web view's print preview, drawn inside the page's own area
//!   (nothing prints unless the user says so), and the system's file picker after a click in
//!   the page, which gives it only what the user chose.
//! - It hands out messages, links the user clicked and keys, as [`Event`]s for the editor to
//!   judge, no more of them than fit [`limits`].

pub mod limits;
mod script;
mod site;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;
use std::rc::Rc;

pub use script::Look;
pub use site::{FILES, Site};
#[cfg(windows)]
pub use windows::Page;

/// How a page is made.
pub struct Options {
    /// The native window it lies in.
    pub parent: isize,
    /// Where the web view keeps its own files. One folder for pages with the network and
    /// one for those without: they never share a process.
    pub folder: PathBuf,
    pub network: bool,
    pub site: Site,
    pub content: Content,
    /// What it stored with `setState` before.
    pub state: Option<String>,
    pub look: Look,
    /// It is the editor of a file: Undo and Redo pressed outside its fields are the
    /// editor's ([`Event::Undo`]).
    pub undo: bool,
}

/// What a page shows. New content starts it afresh.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Content {
    pub html: Rc<str>,
    pub scripts: bool,
    /// The folders whose files it may show.
    pub roots: Vec<PathBuf>,
    /// The folders those have to be in, wherever links lead.
    pub within: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `postMessage`, as JSON. `by_user`: just after a click or a key press in the page.
    Message { json: String, by_user: bool },
    /// `setState`, as JSON.
    State(String),
    /// The user clicked a link that leads out of the page.
    Link(String),
    /// A key press the editor said it takes.
    Key(Key),
    /// The keyboard goes to the page now.
    Focused,
    /// Undo (or redo) was pressed in a page that is the editor of a file, outside its
    /// fields.
    Undo { redo: bool },
    /// The page is gone; why, in words for the user.
    Failed(String),
}

/// A key press, with the names GPUI has for keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Key {
    pub key: String,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub platform: bool,
}

/// What the page asks its owner. Events come while the web view is at work, so they should
/// be put aside and handled later.
#[derive(Clone)]
pub struct Owner {
    pub event: Rc<dyn Fn(Event)>,
    /// Whether the editor takes a key press; the page does not get it then.
    pub takes: Rc<dyn Fn(&Key) -> bool>,
}

/// In pixels of the screen, from the corner of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn common(&self, other: &Area) -> Area {
        Area {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }
}

/// Where a page is, and what lies above it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// The page's own size.
    pub whole: Area,
    /// The part on the screen.
    pub seen: Area,
    /// Parts of it that belong to menus and the like: the page is cut out there, for both
    /// the eye and the mouse.
    pub holes: Vec<Area>,
    /// 1.0 is the page's own size of text.
    pub zoom: f64,
}

/// Why there are no pages, if so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Not on this system.
    System,
    /// The system's part for them is not installed.
    Runtime,
}

impl Missing {
    pub fn words(&self) -> &'static str {
        match self {
            Self::System => "Web pages of extensions work on Windows only so far.",
            Self::Runtime => {
                "Web pages need the Microsoft Edge WebView2 Runtime, which is not installed on \
                 this computer. Knurl does not install it by itself."
            }
        }
    }
}

#[cfg(not(windows))]
pub use elsewhere::Page;

#[cfg(not(windows))]
mod elsewhere {
    use super::*;

    /// A page, which this system can't have yet.
    pub enum Page {}

    impl Page {
        pub fn new(_: Options, _: Owner) -> Result<Self, Missing> {
            Err(Missing::System)
        }

        pub fn load(&self, _: Content) {
            match *self {}
        }

        pub fn post(&self, _: String) {
            match *self {}
        }

        pub fn dress(&self, _: Look) {
            match *self {}
        }

        pub fn place(&self, _: Option<Place>) {
            match *self {}
        }

        pub fn has_keyboard(&self) -> bool {
            match *self {}
        }

        pub fn take_keyboard(&self) {
            match *self {}
        }

        pub fn give_keyboard_back(&self) {
            match *self {}
        }

        pub fn is_window_hidden(&self) -> bool {
            match *self {}
        }
    }
}
