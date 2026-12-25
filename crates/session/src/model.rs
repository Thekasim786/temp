//! The tabs of a window, as they are written to `session.json`.
//!
//! Read back, the file is an outside input like any other: [`Session::clean`] drops
//! whatever this program would not have written.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Editor groups restored at most.
pub const MAX_GROUPS: usize = 32;
/// Tabs kept at most, over all groups.
pub const MAX_TABS: usize = 1000;
/// Web pages of extensions kept at most, over all groups.
pub const MAX_PAGES: usize = 16;
/// Most of what a page stored (`setState`, as JSON) that is kept with it; a page that
/// stored more comes back without it.
pub const MAX_PAGE_STATE: usize = 64 * 1024;
/// Longest name of an extension or a kind of page, in bytes.
const MAX_PAGE_NAME: usize = 256;
/// Longest title of a page, in bytes (the editor keeps 120 characters).
const MAX_PAGE_TITLE: usize = 512;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub groups: Vec<Group>,
    /// Index into `groups`.
    #[serde(default)]
    pub active_group: usize,
    /// Where the groups are. Each is in it exactly once; `None` puts them in a row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Node>,
    #[serde(default)]
    pub sizes: Sizes,
}

/// How large the parts around the editor are, at 100% zoom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sizes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_bar: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Group {
    #[serde(default)]
    pub tabs: Vec<Tab>,
    /// Index into `tabs`.
    #[serde(default)]
    pub active: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The backup holding its text, when it was not saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    /// The language picked by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default)]
    pub view: View,
    /// A web page of an extension, which the extension brings back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<Page>,
    /// The file was open in an editor of an extension (and had no unsaved text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<CustomEditor>,
}

/// An editor that an extension has for some files, by its extension and its kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomEditor {
    pub extension: String,
    pub view_type: String,
}

impl CustomEditor {
    /// Whether this program could have written it.
    fn fits(&self) -> bool {
        let name = |s: &str| !s.is_empty() && s.len() <= MAX_PAGE_NAME;
        name(&self.extension) && name(&self.view_type)
    }
}

/// A web page of an extension, as its extension can bring it back (VS Code's
/// `registerWebviewPanelSerializer`). All of it was written by the extension.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub extension: String,
    pub view_type: String,
    pub title: String,
    /// What the page stored with `setState`, as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl Page {
    /// Whether this program could have written it.
    fn fits(&self) -> bool {
        let name = |s: &str| !s.is_empty() && s.len() <= MAX_PAGE_NAME;
        name(&self.extension)
            && name(&self.view_type)
            && self.title.len() <= MAX_PAGE_TITLE
            && self
                .state
                .as_ref()
                .is_none_or(|s| s.len() <= MAX_PAGE_STATE)
    }
}

/// Where the user was in a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// The main selection, in chars.
    #[serde(default)]
    pub anchor: usize,
    #[serde(default)]
    pub head: usize,
    /// Rows scrolled out at the top (rows, so that it holds at any font size).
    #[serde(default)]
    pub top: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Node {
    /// Index into `Session::groups`.
    Group(usize),
    Row(Vec<Child>),
    Column(Vec<Child>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Child {
    pub weight: f32,
    pub node: Node,
}

impl Session {
    pub fn is_empty(&self) -> bool {
        self.groups.iter().all(|g| g.tabs.is_empty())
    }

    /// Whether `other` has the same tabs in the same places, wherever the cursors are.
    pub fn same_tabs(&self, other: &Self) -> bool {
        let still = |session: &Self| {
            let mut session = session.clone();
            for tab in session.groups.iter_mut().flat_map(|g| &mut g.tabs) {
                tab.view = View::default();
            }
            session
        };
        still(self) == still(other)
    }

    /// Drops what this program would not have written.
    pub(crate) fn clean(mut self) -> Self {
        let sizes = &mut self.sizes;
        for size in [&mut sizes.side_bar, &mut sizes.agent, &mut sizes.panel] {
            *size = size.filter(|size| (1. ..=10_000.).contains(size));
        }
        let mut left = MAX_TABS;
        let mut pages = MAX_PAGES;
        let whole = self.groups.len();
        self.groups.truncate(MAX_GROUPS);
        for group in &mut self.groups {
            // An editor of an extension is for a file on the disk, with nothing unsaved.
            for tab in &mut group.tabs {
                let of_file = tab.path.is_some() && tab.backup.is_none() && tab.page.is_none();
                if !of_file || tab.custom.as_ref().is_some_and(|custom| !custom.fits()) {
                    tab.custom = None;
                }
            }
            let active = group.active;
            let mut index = 0;
            let mut shown = 0;
            group.tabs.retain(|tab| {
                let keep = left > 0
                    && match (&tab.path, &tab.backup, &tab.page) {
                        (None, None, Some(page)) => pages > 0 && page.fits(),
                        (_, _, Some(_)) => false,
                        (Some(path), _, None) => path.is_absolute(),
                        (None, backup, None) => backup.is_some(),
                    };
                left -= usize::from(keep);
                pages -= usize::from(keep && tab.page.is_some());
                shown += usize::from(keep && index < active);
                index += 1;
                keep
            });
            group.active = shown.min(group.tabs.len().saturating_sub(1));
            for tab in &mut group.tabs {
                if !tab.view.top.is_finite() || tab.view.top < 0. {
                    tab.view.top = 0.;
                }
            }
        }
        self.active_group = self.active_group.min(self.groups.len().saturating_sub(1));
        let each_once = |node: &Node| {
            let mut seen = Vec::new();
            node.valid(&mut seen) && {
                seen.sort_unstable();
                seen.iter().copied().eq(0..whole)
            }
        };
        if whole > MAX_GROUPS || !self.layout.as_ref().is_some_and(each_once) {
            self.layout = None;
        }
        self
    }
}

impl Node {
    /// Collects the groups; false if a split or a size makes no sense.
    fn valid(&self, groups: &mut Vec<usize>) -> bool {
        match self {
            Node::Group(index) => {
                groups.push(*index);
                groups.len() <= MAX_GROUPS
            }
            Node::Row(children) | Node::Column(children) => {
                children.len() >= 2
                    && children.iter().all(|child| {
                        // Bounded both ways: shares are computed from the sum.
                        (1e-3..=1e6).contains(&child.weight) && child.node.valid(groups)
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(name: &str) -> Tab {
        Tab {
            path: Some(std::env::temp_dir().join(name)),
            ..Tab::default()
        }
    }

    fn two_groups(layout: Node) -> Session {
        Session {
            groups: vec![
                Group {
                    tabs: vec![tab("a")],
                    active: 0,
                },
                Group {
                    tabs: vec![tab("b")],
                    active: 0,
                },
            ],
            layout: Some(layout),
            ..Session::default()
        }
    }

    fn child(node: Node, weight: f32) -> Child {
        Child { weight, node }
    }

    #[test]
    fn a_good_session_stays_as_it_is() {
        let row = Node::Row(vec![child(Node::Group(1), 1.), child(Node::Group(0), 2.5)]);
        let session = two_groups(row);
        assert_eq!(session.clone().clean(), session);
        let text = serde_json::to_string(&session).unwrap();
        assert_eq!(serde_json::from_str::<Session>(&text).unwrap(), session);
    }

    #[test]
    fn tabs_that_lead_nowhere_are_dropped_and_the_shown_one_kept() {
        let relative = Tab {
            path: Some("../../etc/passwd".into()),
            ..Tab::default()
        };
        let session = Session {
            groups: vec![Group {
                tabs: vec![relative, Tab::default(), tab("a"), tab("b")],
                active: 3,
            }],
            active_group: 9,
            ..Session::default()
        }
        .clean();
        assert_eq!(session.groups[0].tabs, [tab("a"), tab("b")]);
        assert_eq!((session.groups[0].active, session.active_group), (1, 0));
    }

    #[test]
    fn a_size_that_makes_no_sense_is_dropped() {
        let sizes = Sizes {
            side_bar: Some(300.),
            agent: Some(f32::NAN),
            panel: Some(1e9),
        };
        let session = Session {
            sizes,
            ..Session::default()
        };
        let kept = Sizes {
            side_bar: Some(300.),
            ..Sizes::default()
        };
        assert_eq!(session.clean().sizes, kept);
    }

    #[test]
    fn a_layout_that_makes_no_sense_is_dropped() {
        let bad = [
            Node::Group(0),
            Node::Row(vec![child(Node::Group(0), 1.)]),
            Node::Row(vec![child(Node::Group(0), 1.), child(Node::Group(0), 1.)]),
            Node::Row(vec![child(Node::Group(0), 1.), child(Node::Group(7), 1.)]),
            Node::Row(vec![child(Node::Group(0), 0.), child(Node::Group(1), 1.)]),
            Node::Row(vec![
                child(Node::Group(0), f32::INFINITY),
                child(Node::Group(1), 1.),
            ]),
        ];
        for layout in bad {
            assert_eq!(two_groups(layout).clean().layout, None);
        }
    }

    #[test]
    fn pages_of_extensions_come_back_only_as_written() {
        let page = |view_type: &str, state: Option<usize>| Tab {
            page: Some(Page {
                extension: "me.ext".into(),
                view_type: view_type.into(),
                title: "Preview".into(),
                state: state.map(|n| "x".repeat(n)),
            }),
            ..Tab::default()
        };
        let mut tabs = vec![
            page("a", Some(10)),
            page("", None),
            page("b", Some(MAX_PAGE_STATE + 1)),
        ];
        // A page and a file in one tab: not something this program writes.
        tabs.push(Tab {
            path: Some(std::env::temp_dir().join("a")),
            ..page("c", None)
        });
        tabs.extend((0..MAX_PAGES + 3).map(|_| page("d", None)));
        let session = Session {
            groups: vec![Group { tabs, active: 0 }],
            ..Session::default()
        }
        .clean();
        let kept = &session.groups[0].tabs;
        assert_eq!(kept.len(), MAX_PAGES);
        assert_eq!(kept[0], page("a", Some(10)));
        assert!(kept[1..].iter().all(|tab| *tab == page("d", None)));
        // Written and read back as it was.
        let json = serde_json::to_string(&session).unwrap();
        assert!(json.contains("\"viewType\":\"a\""));
        assert_eq!(serde_json::from_str::<Session>(&json).unwrap(), session);
    }

    #[test]
    fn editors_of_extensions_come_back_only_for_saved_files() {
        let custom = |extension: &str| {
            Some(CustomEditor {
                extension: extension.into(),
                view_type: "draw.io".into(),
            })
        };
        let file = std::env::temp_dir().join("plan.drawio");
        let tabs = vec![
            Tab {
                path: Some(file.clone()),
                custom: custom("me.ext"),
                ..Tab::default()
            },
            // With unsaved text it is a plain file again; without a name, or a file, nothing.
            Tab {
                path: Some(file.clone()),
                backup: Some("b1".into()),
                custom: custom("me.ext"),
                ..Tab::default()
            },
            Tab {
                path: Some(file.clone()),
                custom: custom(""),
                ..Tab::default()
            },
        ];
        let session = Session {
            groups: vec![Group { tabs, active: 0 }],
            ..Session::default()
        }
        .clean();
        let kept = &session.groups[0].tabs;
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0].custom, custom("me.ext"));
        assert!(kept[1..].iter().all(|tab| tab.custom.is_none()));
        let json = serde_json::to_string(&session).unwrap();
        assert!(json.contains(r#""custom":{"extension":"me.ext","viewType":"draw.io"}"#));
        assert_eq!(serde_json::from_str::<Session>(&json).unwrap(), session);
    }

    #[test]
    fn moving_the_cursor_is_not_a_change_of_tabs() {
        let one = two_groups(Node::Group(0));
        let mut other = one.clone();
        other.groups[0].tabs[0].view.head = 12;
        assert!(one.same_tabs(&other));
        other.groups[0].tabs.push(tab("c"));
        assert!(!one.same_tabs(&other));
    }
}
