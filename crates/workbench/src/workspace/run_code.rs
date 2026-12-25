//! Run Code in the window: which file (or selection) to run, trust, saving first, and
//! handing the steps to the Run terminal. What to run is decided in
//! [`crate::run_code`].

use std::path::{Path, PathBuf};

use settings::Settings;

use super::*;
use crate::language_servers::LanguageServers;
use crate::panel_tabs::PanelView;
use crate::run_code::{self, CWD, Plan, SAVE_FIRST, Target, Tools};

/// Largest selection Run Code runs on its own.
const MAX_SELECTION_BYTES: usize = 1 << 20;

/// What the background part found out.
struct Prepared {
    plan: Plan,
    helper: PathBuf,
    save_first: bool,
    /// settings.json could not be read: defaults were used, and this says why.
    settings_problem: Option<String>,
}

impl Workspace {
    /// Ctrl+Alt+N: runs the active file, or the selected code on its own.
    pub(super) fn run_code(&mut self, _: &RunCode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return self.show_message("Open a file to run it.".into(), cx);
        };
        let (source, selection, too_large) = {
            let e = editor.read(cx);
            let range = e.primary().range();
            // Measured before it is copied: a huge selection is refused without copying it.
            let slice = (!range.is_empty()).then(|| e.rope().slice(range));
            let too_large = slice.is_some_and(|slice| slice.len_bytes() > MAX_SELECTION_BYTES);
            let selection = (slice.filter(|_| !too_large))
                .map(|slice| slice.to_string())
                .filter(|s| !s.trim().is_empty());
            (e.doc(cx).path.clone(), selection, too_large)
        };
        if too_large {
            return self.show_message(
                "The selection is too large to run on its own (1 MB at most).".into(),
                cx,
            );
        }
        let Some(source) = source else {
            return self.show_message(
                "Save the file first: Run Code runs files that are on disk.".into(),
                cx,
            );
        };
        let workspace = self.root(cx);
        // A file from elsewhere needs its own folder trusted, not just the open one.
        let folder = workspace
            .clone()
            .filter(|w| source.starts_with(w))
            .or_else(|| source.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| source.clone());
        // Running a file runs code from the folder (and its settings may name the
        // programs): only in a trusted folder, as for debugging.
        let trusted =
            LanguageServers::global(cx).is_some_and(|s| s.read(cx).trusted_by(&folder).is_some());
        if !trusted {
            self.show_message(
                "Run Code runs programs from this folder: trust it first.".into(),
                cx,
            );
            let asked = folder.clone();
            self.ask_trust_then(folder, true, window, cx, move |this, window, cx| {
                // Only if trust took, so the question never comes back in a loop.
                if LanguageServers::global(cx)
                    .is_some_and(|s| s.read(cx).trusted_by(&asked).is_some())
                {
                    this.run_code(&RunCode, window, cx);
                }
            });
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            // Settings, PATH lookups and writing the selection touch the disk.
            let prepared = cx
                .background_spawn(async move { prepare(&source, workspace.as_deref(), selection) })
                .await;
            this.update_in(cx, |this, window, cx| match prepared {
                Err(message) => this.show_message(message, cx),
                Ok(prepared) => {
                    if let Some(problem) = prepared.settings_problem {
                        this.show_message(problem, cx);
                    }
                    if prepared.save_first && editor.update(cx, |e, cx| e.save_if_dirty(cx)) {
                        // Still unsaved: the save was refused (changed on disk) or failed,
                        // and the editor says why.
                        return this.show_message(
                            "The file could not be saved, so it was not run.".into(),
                            cx,
                        );
                    }
                    let name = editor.read(cx).doc(cx).file_name();
                    let program = ::terminal::Shell {
                        name: format!("Run: {name}"),
                        program: prepared.helper,
                        args: run_code::helper_args(&prepared.plan),
                    };
                    let panel = this.terminal_panel(window, cx);
                    this.panel_visible = true;
                    this.panel_view = PanelView::Terminal;
                    let cwd = prepared.plan.cwd;
                    panel.update(cx, |p, cx| p.run_code(program, cwd, window, cx));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Ctrl+Alt+M: stops what Run Code started.
    pub(super) fn stop_code_run(&mut self, _: &StopCodeRun, cx: &mut Context<Self>) {
        let stopped = self
            .terminal_panel
            .as_ref()
            .is_some_and(|(panel, _)| panel.update(cx, |p, cx| p.stop_code(cx)));
        if !stopped {
            self.show_message("Nothing started by Run Code is running.".into(), cx);
        }
    }

    /// Whether a program Run Code started is still running (for the tab bar's button).
    pub(super) fn code_running(&self, cx: &App) -> bool {
        self.terminal_panel
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).code_running(cx))
    }
}

/// Reads the settings and works out the steps, off the UI thread. A selection is
/// written to a file of its own (with the source's extension) and run instead.
fn prepare(
    source: &Path,
    workspace: Option<&Path>,
    selection: Option<String>,
) -> Result<Prepared, String> {
    let (settings, settings_problem) = Settings::load();
    let settings = &settings.other;
    // Checked first so a bad value is reported rather than quietly ignored.
    if let Some(cwd) = settings.get(CWD)
        && !matches!(cwd.as_str(), Some("fileDirectory" | "workspaceFolder"))
    {
        return Err(format!(
            "{CWD} must be \"fileDirectory\" or \"workspaceFolder\"."
        ));
    }
    let helper = helper_path()?;
    let run_dir = dirs::data_local_dir()
        .ok_or("There is no folder for local data to build programs in.")?
        .join("knurl")
        .join("run");
    std::fs::create_dir_all(&run_dir)
        .map_err(|e| format!("Could not make {}: {e}", run_dir.display()))?;
    let file = match &selection {
        Some(text) => {
            let ext = source.extension().map(|e| e.to_string_lossy().into_owned());
            let stem = run_code::output_path(&run_dir, source);
            let mut name = stem
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            name.insert_str(0, "selection-");
            if let Some(ext) = ext {
                name.push('.');
                name.push_str(&ext);
            }
            let path = run_dir.join(name);
            std::fs::write(&path, text)
                .map_err(|e| format!("Could not write the selection to {}: {e}", path.display()))?;
            path
        }
        None => source.to_path_buf(),
    };
    let output = run_code::output_path(&run_dir, &file);
    let plan = run_code::plan(
        &Target {
            file: &file,
            source,
            workspace,
            output: &output,
        },
        settings,
        &Tools {
            find: &procs::find_program,
            env: &|name| std::env::var_os(name),
            home: dirs::home_dir(),
        },
    )?;
    let save_first = settings
        .get(SAVE_FIRST)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    Ok(Prepared {
        plan,
        helper,
        save_first,
        settings_problem,
    })
}

/// `knurl-run`, installed next to the editor.
pub(super) fn helper_path() -> Result<PathBuf, String> {
    crate::child_process::beside_editor("knurl-run", "run-helper")
}
