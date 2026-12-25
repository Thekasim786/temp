//! Crash reports, kept on this computer only.
//!
//! A release build on Windows has no console, so a panic would otherwise leave no
//! trace. The panic hook writes one report (the first panic of a run, which is
//! usually the cause of the rest) to the local data folder; the next start moves it
//! aside and tells the user where it is. Nothing is ever sent anywhere.

use std::backtrace::Backtrace;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Largest report written.
const MAX_REPORT: usize = 64 * 1024;
const REPORT: &str = "crash.log";
const PREVIOUS: &str = "crash-previous.log";

/// The folder for reports: `knurl/logs` in the local data folder.
fn folder() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("knurl").join("logs"))
}

/// Installs the panic hook; the default hook still runs after it.
pub fn install() {
    let Some(folder) = folder() else {
        return;
    };
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let report = report(
            &info.to_string(),
            thread.name().unwrap_or("unnamed"),
            &Backtrace::force_capture().to_string(),
        );
        // A report that cannot be written is not worth a second panic.
        let _ = save(&folder, &report);
        default(info);
    }));
}

/// Moves the report of a crash in an earlier run aside; returns where it is now.
pub fn take_previous() -> Option<PathBuf> {
    take_previous_in(&folder()?)
}

fn take_previous_in(folder: &Path) -> Option<PathBuf> {
    let report = folder.join(REPORT);
    if !report.is_file() {
        return None;
    }
    let previous = folder.join(PREVIOUS);
    // Replaces an older one: only the last crash is kept.
    std::fs::rename(&report, &previous).ok()?;
    Some(previous)
}

fn report(panic: &str, thread: &str, backtrace: &str) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut text = format!(
        "Knurl {} closed unexpectedly.\n\
         Time: {seconds} (seconds since 1970, UTC)\n\
         System: {} {}\n\
         Thread: {thread}\n\n\
         {panic}\n\n\
         Backtrace:\n{backtrace}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    if text.len() > MAX_REPORT {
        let mut end = MAX_REPORT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (cut)\n");
    }
    text
}

/// Writes `report` unless this run already wrote one.
fn save(folder: &Path, report: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join(REPORT))?;
    file.write_all(report.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("knurl-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_first_report_of_a_run_is_kept_and_moved_aside_next_time() {
        let dir = folder("keep");
        assert_eq!(take_previous_in(&dir), None);
        save(&dir, "first").unwrap();
        assert!(
            save(&dir, "second").is_err(),
            "a later panic keeps the first report"
        );
        let previous = take_previous_in(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&previous).unwrap(), "first");
        assert_eq!(take_previous_in(&dir), None, "told once");
        save(&dir, "next run").unwrap();
        take_previous_in(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&previous).unwrap(), "next run");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reports_are_bounded_and_say_what_crashed() {
        let text = report(
            "panicked at src/a.rs:1:1:\nboom",
            "main",
            &"é".repeat(MAX_REPORT),
        );
        assert!(text.len() <= MAX_REPORT + 16);
        assert!(text.contains("boom") && text.contains("Thread: main"));
        assert!(text.starts_with(&format!("Knurl {}", env!("CARGO_PKG_VERSION"))));
    }
}
