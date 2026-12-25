use super::*;
use text::{DiskStatus, Rope};

/// A folder of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("knurl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("project")).unwrap();
        Self(text::normalize_path(&dir))
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn base(&self) -> PathBuf {
        self.0.join("sessions")
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.project().join(name);
        fs::write(&path, text).unwrap();
        path
    }

    fn restore(&self) -> (Store, Restored) {
        Store::open(&self.base(), Some(&self.project()), Opening::Restore).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn untitled(text: &str) -> Document {
    Document {
        rope: Rope::from_str(text),
        dirty: true,
        ..Document::empty()
    }
}

fn texts(restored: &Restored) -> Vec<String> {
    let mut texts: Vec<String> = restored
        .documents
        .iter()
        .map(|(_, doc)| doc.rope.to_string())
        .collect();
    texts.sort();
    texts
}

#[test]
fn unsaved_text_comes_back_as_it_was() {
    let dir = Dir::new("session-back");
    let path = dir.file("a.txt", "one\r\ntwo\r\n");
    let mut doc = Document::open(&path).unwrap();
    doc.rope.insert(0, "new \u{1F600}\n");
    doc.dirty = true;
    let id = BackupId::unique();
    let session = Session {
        groups: vec![Group {
            tabs: vec![Tab {
                path: Some(path.clone()),
                backup: Some(id.as_str().into()),
                view: View {
                    anchor: 2,
                    head: 5,
                    top: 1.5,
                },
                ..Tab::default()
            }],
            active: 0,
        }],
        ..Session::default()
    };
    {
        let (store, found) = dir.restore();
        assert!(found.session.is_empty() && found.documents.is_empty());
        store.back_up(&id, &untitled("an older version")).unwrap();
        store.back_up(&id, &doc).unwrap();
        store.save_session(&session).unwrap();
    }
    let (_store, found) = dir.restore();
    assert_eq!(found.session, session);
    let [(found_id, back)] = &found.documents[..] else {
        panic!("one document");
    };
    assert_eq!(found_id, &id);
    assert_eq!(back.rope, doc.rope);
    assert_eq!(back.path.as_deref(), Some(path.as_path()));
    assert!(back.dirty && back.crlf && !back.lossy);
    assert_eq!(back.disk_status(), DiskStatus::Unchanged);
}

#[test]
fn a_file_changed_meanwhile_is_noticed_and_a_saved_one_not_restored() {
    let dir = Dir::new("session-changed");
    let (path, saved) = (dir.file("a.txt", "one"), dir.file("b.txt", "b"));
    {
        let (store, _) = dir.restore();
        for path in [&path, &saved] {
            let mut doc = Document::open(path).unwrap();
            doc.rope.insert(0, "mine ");
            store.back_up(&BackupId::unique(), &doc).unwrap();
        }
    }
    fs::write(&path, "someone else's").unwrap();
    fs::write(&saved, "mine b").unwrap();
    let (store, found) = dir.restore();
    assert_eq!(texts(&found), ["mine one"]);
    assert_eq!(found.documents[0].1.disk_status(), DiskStatus::Modified);
    assert_eq!(backups(&store.dir).unwrap().len(), 1);
}

/// The same text with line endings changed but not saved yet is still unsaved (review
/// finding: the backup was taken for saved and removed).
#[test]
fn a_change_of_line_endings_alone_is_still_restored() {
    let dir = Dir::new("session-line-endings");
    let path = dir.file("a.txt", "one\ntwo\n");
    {
        let (store, _) = dir.restore();
        let mut doc = Document::open(&path).unwrap();
        assert!(!doc.crlf);
        doc.crlf = true;
        doc.dirty = true;
        store.back_up(&BackupId::unique(), &doc).unwrap();
    }
    let (_, found) = dir.restore();
    assert_eq!(found.documents.len(), 1);
    assert!(found.documents[0].1.crlf);
}

/// A damaged list of tabs is reported once and kept aside; unsaved text still comes back.
#[test]
fn a_damaged_list_of_tabs_is_reported_and_kept_aside() {
    let dir = Dir::new("session-damaged-tabs");
    let slot = {
        let (store, _) = dir.restore();
        store
            .back_up(&BackupId::unique(), &untitled("kept"))
            .unwrap();
        fs::write(store.dir.join(SESSION_FILE), "{ not json").unwrap();
        store.dir.clone()
    };
    let (_, found) = dir.restore();
    assert_eq!(texts(&found), ["kept"]);
    assert!(
        found.problems.iter().any(|p| p.contains("open tabs")),
        "{:?}",
        found.problems
    );
    assert!(slot.join("session.json.bad").is_file());
    let (_, again) = dir.restore();
    assert!(!again.problems.iter().any(|p| p.contains("open tabs")));
}

#[test]
fn two_windows_do_not_share_and_what_one_left_is_found_by_the_next() {
    let dir = Dir::new("session-two");
    {
        let (first, _) = dir.restore();
        let (second, _) = dir.restore();
        assert_ne!(first.dir, second.dir);
        let nowhere = Store::open(&dir.base(), None, Opening::Restore).unwrap().0;
        first.back_up(&BackupId::unique(), &untitled("1")).unwrap();
        second.back_up(&BackupId::unique(), &untitled("2")).unwrap();
        (nowhere.back_up(&BackupId::unique(), &untitled("3"))).unwrap();
        // All are in use: nothing to take, nothing waiting.
        assert!(texts(&dir.restore().1).is_empty());
        assert!(waiting(&dir.base()).is_empty());
    }
    assert_eq!(
        waiting(&dir.base()),
        [dir.project().to_string_lossy().into_owned()]
    );
    let (store, found) = dir.restore();
    assert_eq!(texts(&found), ["1", "2", "3"]);
    drop(store);
    // They stay until they are saved or closed, and are found once.
    let (store, found) = dir.restore();
    assert_eq!(texts(&found), ["1", "2", "3"]);
    store.forget(&found.documents[0].0).unwrap();
    store.forget(&found.documents[0].0).unwrap();
    drop(store);
    assert_eq!(dir.restore().1.documents.len(), 2);
    dir.restore().0.forget_all().unwrap();
    assert!(waiting(&dir.base()).is_empty());
}

#[test]
fn a_fresh_window_leaves_unsaved_text_alone() {
    let dir = Dir::new("session-fresh");
    let open = |opening| Store::open(&dir.base(), None, opening).unwrap();
    let id = BackupId::unique();
    open(Opening::Restore)
        .0
        .back_up(&id, &untitled("x"))
        .unwrap();
    assert!(open(Opening::Fresh).1.documents.is_empty());
    assert_eq!(texts(&open(Opening::Restore).1), ["x"]);
}

#[test]
fn damaged_files_are_reported_once_and_kept() {
    let dir = Dir::new("session-damaged");
    {
        let (store, _) = dir.restore();
        let good = BackupId::unique();
        store.back_up(&good, &untitled("good")).unwrap();
        for (name, content) in [
            ("a", &b""[..]),
            ("b", b"{\"version\":1"),
            ("c", b"{\"version\":1,\"encoding\":\"UTF-8\"}\n\xff\xfe"),
            ("d", b"{\"version\":2,\"encoding\":\"UTF-8\"}\ntext"),
            ("e", b"{\"version\":1,\"encoding\":\"nonsense\"}\ntext"),
        ] {
            let path = store.dir.join(name).with_extension(BACKUP);
            fs::write(path, content).unwrap();
        }
        fs::write(store.dir.join("..x.backup"), "no name of ours").unwrap();
        fs::write(store.dir.join(SESSION_FILE), "{\"groups\": 5").unwrap();
    }
    let (store, found) = dir.restore();
    assert_eq!(texts(&found), ["good"]);
    // Five backups and the list of tabs.
    assert_eq!(found.problems.len(), 6);
    assert!(store.dir.join("c.damaged").exists());
    drop(store);
    assert!(dir.restore().1.problems.is_empty());
}

#[test]
fn a_backup_cannot_name_a_relative_file() {
    let dir = Dir::new("session-relative");
    {
        let (store, _) = dir.restore();
        let header = r#"{"version":1,"encoding":"UTF-8","path":"..\\..\\x"}"#;
        fs::write(store.dir.join("a.backup"), format!("{header}\ntext")).unwrap();
    }
    assert_eq!(dir.restore().1.documents[0].1.path, None);
}

#[test]
fn tabs_of_missing_files_are_left_out() {
    let dir = Dir::new("session-missing");
    let tab = |path: PathBuf| Tab {
        path: Some(path),
        ..Tab::default()
    };
    let (here, gone) = (dir.file("a.txt", "a"), dir.project().join("gone.txt"));
    let session = Session {
        groups: vec![Group {
            tabs: vec![tab(gone), tab(here.clone())],
            active: 1,
        }],
        ..Session::default()
    };
    dir.restore().0.save_session(&session).unwrap();
    let group = &dir.restore().1.session.groups[0];
    assert_eq!((group.tabs.as_slice(), group.active), (&[tab(here)][..], 0));
}

#[test]
fn a_text_that_is_too_large_is_refused_and_leaves_nothing() {
    let dir = Dir::new("session-large");
    let (store, _) = dir.restore();
    let doc = untitled(&"x".repeat(MAX_BACKUP_BYTES + 1));
    assert!(store.back_up(&BackupId::unique(), &doc).is_err());
    assert_eq!(fs::read_dir(&store.dir).unwrap().count(), 1);
}

#[test]
fn only_old_folders_without_unsaved_text_are_forgotten() {
    let dir = Dir::new("session-prune");
    let keep = dir.restore().0;
    keep.back_up(&BackupId::unique(), &untitled("x")).unwrap();
    drop(keep);
    for i in 0..MAX_FOLDERS + 5 {
        fs::create_dir_all(dir.base().join(format!("f{i}")).join("0")).unwrap();
    }
    prune(&dir.base());
    let left = homes(&dir.base()).count();
    // The one with text is over the limit if it was among the oldest.
    assert!((MAX_FOLDERS..=MAX_FOLDERS + 1).contains(&left), "{left}");
    assert_eq!(texts(&dir.restore().1), ["x"]);
}

#[test]
fn every_spelling_of_a_folder_is_the_same_folder() {
    let dir = Dir::new("session-key");
    let other = dir.project().join("..").join("project");
    assert_eq!(key(Some(&dir.project())), key(Some(&other)));
    assert_ne!(key(Some(&dir.project())), key(None));
}

#[test]
fn a_folder_file_belongs_to_one_window_at_a_time() {
    let dir = Dir::new("folder-file");
    let (base, project) = (dir.base(), dir.project());
    let mut one = FolderFile::new(&base, &project, "team");
    let mut two = FolderFile::new(&base, &project, "team");
    assert_eq!(one.read(100).unwrap(), Found::Nothing);
    // Nobody has it while there is none.
    assert_eq!(two.read(100).unwrap(), Found::Nothing);
    one.write(b"{\"a\": 1}").unwrap();
    assert_eq!(two.read(100).unwrap(), Found::Elsewhere);
    assert!(two.write(b"{}").is_err());
    assert!(two.remove().is_err());
    assert_eq!(one.read(100).unwrap(), Found::Bytes(b"{\"a\": 1}".to_vec()));
    // Too large: an error, never a part of it.
    assert!(one.read(3).is_err());
    // Another spelling of the folder is the same file.
    let home = base.join(key(Some(&project)));
    assert!(home.join("team.json").is_file());
    assert_eq!(
        fs::read_to_string(home.join(FOLDER_FILE)).unwrap(),
        project.to_string_lossy()
    );

    // A window that ends lets go of it.
    drop(one);
    assert_eq!(two.read(100).unwrap(), Found::Bytes(b"{\"a\": 1}".to_vec()));
    two.remove().unwrap();
    assert!(!home.join("team.json").exists());
    let mut three = FolderFile::new(&base, &project, "team");
    three.write(b"{}").unwrap();
    two.remove().unwrap_err();
    drop(three);
}

#[test]
fn folders_with_a_folder_file_are_not_forgotten() {
    let dir = Dir::new("folder-file-prune");
    let base = dir.base();
    let kept = dir.0.join("kept");
    fs::create_dir_all(&kept).unwrap();
    FolderFile::new(&base, &kept, "team").write(b"{}").unwrap();
    for i in 0..MAX_FOLDERS + 2 {
        let folder = dir.0.join(format!("f{i}"));
        fs::create_dir_all(&folder).unwrap();
        let (store, _) = Store::open(&base, Some(&folder), Opening::Restore).unwrap();
        // Used more lately than the one with the file.
        store.save_session(&Session::default()).unwrap();
    }
    prune(&base);
    assert!(base.join(key(Some(&kept))).join("team.json").is_file());
    assert_eq!(homes(&base).count(), MAX_FOLDERS);
}
