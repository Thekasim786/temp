//! The command line: `knurl [--user-data-dir DIR] [FILE | FOLDER]`.

use std::ffi::OsString;
use std::path::PathBuf;

use workbench::NEW_WINDOW;

/// Keeps settings, shortcuts, recent and trusted folders in another folder (VS Code's
/// name for it), for a second profile or for tests.
const USER_DATA_DIR: &str = settings::USER_DATA_DIR;

#[derive(Debug, Default, PartialEq)]
pub struct Arguments {
    /// Opened from another window.
    pub new_window: bool,
    pub user_data_dir: Option<PathBuf>,
    /// The file or folder to open.
    pub path: Option<PathBuf>,
    /// What was not understood, to tell the user.
    pub problem: Option<String>,
}

impl Arguments {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Self {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        let mut only_paths = false;
        while let Some(arg) = args.next() {
            let text = arg.to_str().filter(|t| !only_paths && t.starts_with("--"));
            match text {
                Some("--") => only_paths = true,
                Some(NEW_WINDOW) => parsed.new_window = true,
                Some(USER_DATA_DIR) => match args.next() {
                    Some(dir) if !dir.is_empty() => parsed.user_data_dir = Some(dir.into()),
                    _ => parsed.problem(format!("{USER_DATA_DIR} needs a folder.")),
                },
                Some(option) => parsed.problem(format!("Unknown option {option}.")),
                None if parsed.path.is_none() => parsed.path = Some(arg.into()),
                None => parsed.problem("Only the first file or folder was opened.".into()),
            }
        }
        parsed
    }

    fn problem(&mut self, problem: String) {
        self.problem.get_or_insert(problem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Arguments {
        Arguments::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn options_and_paths() {
        assert_eq!(parse(&[]), Arguments::default());
        let all = parse(&["--new-window", "--user-data-dir", "profile", "a b.txt"]);
        assert!(all.new_window && all.problem.is_none());
        assert_eq!(all.user_data_dir, Some("profile".into()));
        assert_eq!(all.path, Some("a b.txt".into()));
        assert_eq!(parse(&["--", "--odd"]).path, Some("--odd".into()));
    }

    #[test]
    fn mistakes_are_told_and_the_rest_works() {
        let unknown = parse(&["--wait", "a.txt"]);
        assert_eq!(unknown.path, Some("a.txt".into()));
        assert!(unknown.problem.unwrap().contains("--wait"));
        assert!(parse(&["--user-data-dir"]).problem.is_some());
        assert_eq!(parse(&["a", "b"]).path, Some("a".into()));
    }
}
