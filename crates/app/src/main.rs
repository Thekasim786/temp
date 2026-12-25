// Hide the console window in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod arguments;
mod crash;

use gpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, actions, point, prelude::*, px, size,
};
use gpui_platform::application;

use settings::{Recent, Settings};
use ui::theme;
use workbench::Workspace;

actions!(app, [Quit]);

/// Quits after every window agreed to close (each asks about its unsaved files first).
fn quit(cx: &mut App) {
    let mut all_agree = true;
    for window in cx.windows() {
        if let Some(window) = window.downcast::<Workspace>() {
            let agreed = window
                .update(cx, |workspace, _, cx| workspace.should_close(cx))
                .unwrap_or(true);
            all_agree &= agreed;
        }
    }
    if all_agree {
        cx.quit();
    }
}

fn main() {
    crash::install();
    let crashed_before = crash::take_previous();
    let args = arguments::Arguments::parse(std::env::args_os().skip(1));
    let (new_window, path, mut problem) = (args.new_window, args.path, args.problem);
    if let Some(dir) = &args.user_data_dir
        && let Err(err) = settings::set_config_dir(dir)
    {
        problem.get_or_insert(format!("{} can't be used: {err}.", dir.display()));
    }
    // The folders of the editor's old name come along, before anything is read.
    if let Some(moved) = settings::move_old_folders() {
        problem.get_or_insert(moved);
    }

    // Apply the saved theme before the first frame, so the window never flashes another one.
    let (settings, mut startup_message) = Settings::load();
    let zoom = settings.zoom();
    if let Some(problem) = workbench::apply_editor_settings(&settings) {
        startup_message.get_or_insert(problem);
    }
    let show_welcome = settings.show_welcome_on_startup();
    let first_run = !settings.setup_completed;
    let recent = Recent::load();
    // An extension's theme is needed by the first frame; otherwise they load later.
    let built_in = |name: &String| theme::theme_by_name(name).is_some();
    let mut extensions = match &settings.color_theme {
        Some(name) if !built_in(name) => Some(workbench::load_extensions()),
        _ => None,
    };
    if let Some(loaded) = &mut extensions {
        loaded.publish_themes();
    }
    if let Some(name) = &settings.color_theme {
        match theme::theme_by_name(name) {
            Some(chosen) => theme::set_active(chosen),
            None => {
                startup_message = Some(format!("Theme \"{name}\" not found; using the default."))
            }
        }
    }

    if problem.is_some() {
        startup_message = problem;
    }
    if let Some(report) = crashed_before {
        startup_message = Some(format!(
            "Knurl closed unexpectedly last time. The report is in {} (it stays on this computer).",
            report.display()
        ));
    }

    application()
        .with_assets(ui::Assets)
        .run(move |cx: &mut App| {
            let keymap_problems = keymap::load(cx);
            workbench::init_output(cx);
            // Before any window: editors ask it for language features.
            workbench::init_language_servers(&settings, cx);
            workbench::init_debugger(cx);
            workbench::init_extensions(extensions, cx);
            cx.on_action(|_: &Quit, cx| quit(cx));
            if cfg!(target_os = "macos") {
                cx.set_menus(workbench::menus::native_menus(cx));
            }
            // A process has one window (New Window starts another process).
            cx.on_window_closed(|cx, _| cx.quit()).detach();

            let mut bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
            if new_window {
                // Not exactly over the window it was opened from.
                bounds.origin += point(px(32.), px(32.));
            }
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    // The workbench draws its own title bar (menus, command center).
                    titlebar: Some(TitlebarOptions {
                        title: Some("Knurl".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(12.), px(11.))),
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    let workspace = cx.new(|cx| {
                        let mut workspace = Workspace::new(window, cx);
                        workspace.set_initial_zoom(zoom, window);
                        workspace.set_startup_state(recent, show_welcome);
                        // Without an argument, reopen the last folder. (Not the current
                        // directory: from a desktop launcher that can be a system folder.)
                        let opened_file = match &path {
                            Some(p) if p.is_dir() => {
                                workspace.set_root(p.clone(), window, cx);
                                false
                            }
                            Some(p) => {
                                workspace.start_session(false, window, cx);
                                workspace.open_path(p, window, cx);
                                true
                            }
                            None => {
                                match workspace.last_folder().filter(|_| !new_window) {
                                    Some(folder) => workspace.set_root(folder, window, cx),
                                    None => workspace.start_session(!new_window, window, cx),
                                }
                                false
                            }
                        };
                        if first_run {
                            workspace.show_welcome(window, cx);
                        } else if show_welcome && !opened_file {
                            workspace.welcome_unless_restored(window, cx);
                        }
                        if first_run {
                            workspace.save_setting(|s| s.setup_completed = true, cx);
                        }
                        let problem = keymap_problems
                            .first()
                            .map(|p| format!("keybindings.json: {p}"));
                        if let Some(message) = startup_message.or(problem) {
                            workspace.notify_message(message, cx);
                        }
                        workspace
                    });
                    let for_close = workspace.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        for_close.update(cx, |workspace, cx| workspace.should_close(cx))
                    });
                    workspace
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
