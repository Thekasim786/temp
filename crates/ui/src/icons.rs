//! Icons, compiled into the binary and served to GPUI through [`Assets`].
//!
//! Icons are simple 24x24 stroke SVGs drawn for this project. GPUI renders an SVG as a
//! mask and tints it with the element's text color, so one icon works in every theme.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

/// Declares every icon once: the enum variant, its served path and its embedded bytes.
macro_rules! icons {
    ($($variant:ident => $file:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon {
            $($variant,)*
        }

        impl Icon {
            pub const ALL: &'static [Icon] = &[$(Icon::$variant,)*];

            pub fn path(self) -> &'static str {
                match self {
                    $(Icon::$variant => concat!("icons/", $file),)*
                }
            }
        }

        const FILES: &[(&str, &[u8])] = &[
            $((concat!("icons/", $file), include_bytes!(concat!("../icons/", $file))),)*
        ];
    };
}

icons! {
    Files => "files.svg",
    NewFile => "new-file.svg",
    NewFolder => "new-folder.svg",
    Refresh => "refresh.svg",
    CollapseAll => "collapse-all.svg",
    Search => "search.svg",
    SourceControl => "source-control.svg",
    GitGraph => "git-graph.svg",
    Debug => "debug.svg",
    Play => "play.svg",
    DebugContinue => "debug-continue.svg",
    DebugPause => "debug-pause.svg",
    DebugStepOver => "debug-step-over.svg",
    DebugStepInto => "debug-step-into.svg",
    DebugStepOut => "debug-step-out.svg",
    DebugStop => "debug-stop.svg",
    DebugStackFrame => "debug-stackframe.svg",
    Breakpoint => "breakpoint.svg",
    Extensions => "extensions.svg",
    ExtensionViews => "extension-views.svg",
    Sparkle => "sparkle.svg",
    Settings => "settings.svg",
    PanelRight => "panel-right.svg",
    PanelLeft => "panel-left.svg",
    PanelBottom => "panel-bottom.svg",
    Selection => "selection.svg",
    Split => "split.svg",
    Preview => "preview.svg",
    Plus => "plus.svg",
    Trash => "trash.svg",
    Close => "close.svg",
    ArrowLeft => "arrow-left.svg",
    ArrowRight => "arrow-right.svg",
    ChevronRight => "chevron-right.svg",
    ChevronDown => "chevron-down.svg",
    WindowMinimize => "window-minimize.svg",
    WindowMaximize => "window-maximize.svg",
    WindowRestore => "window-restore.svg",
    WindowClose => "window-close.svg",
    Error => "error.svg",
    Warning => "warning.svg",
    Info => "info.svg",
    Minus => "minus.svg",
    Discard => "discard.svg",
    Check => "check.svg",
    ArrowUp => "arrow-up.svg",
    ArrowDown => "arrow-down.svg",
    Sync => "sync.svg",
    GoToFile => "go-to-file.svg",
    Ellipsis => "ellipsis.svg",
    DiffInline => "diff-inline.svg",
    Unchanged => "unchanged.svg",
    File => "file.svg",
    FileText => "file-text.svg",
    FileCode => "file-code.svg",
    FileBraces => "file-braces.svg",
    FileHash => "file-hash.svg",
    FileImage => "file-image.svg",
    FileMarkdown => "file-markdown.svg",
    FileTerminal => "file-terminal.svg",
    FileLock => "file-lock.svg",
    FilePackage => "file-package.svg",
    FileDatabase => "file-database.svg",
    FileArchive => "file-archive.svg",
    FileConfig => "file-config.svg",
    FileTypescript => "file-typescript.svg",
    FileJavascript => "file-javascript.svg",
    FileC => "file-c.svg",
    FileCpp => "file-cpp.svg",
    FileCsharp => "file-csharp.svg",
    FileGo => "file-go.svg",
    FileRust => "file-rust.svg",
    FilePython => "file-python.svg",
    FileJava => "file-java.svg",
    FileRuby => "file-ruby.svg",
    FileReact => "file-react.svg",
    FileVue => "file-vue.svg",
    FilePhp => "file-php.svg",
    FileFont => "file-font.svg",
    FileTable => "file-table.svg",
    FileContainer => "file-container.svg",
    FileMedia => "file-media.svg",
    Dot => "dot.svg",
    Replace => "replace.svg",
    ReplaceAll => "replace-all.svg",
}

/// The editor's built-in assets. Pass to `Application::with_assets`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_has_an_asset() {
        assert_eq!(Icon::ALL.len(), FILES.len());
        for icon in Icon::ALL {
            let bytes = Assets.load(icon.path()).unwrap();
            let bytes = bytes.unwrap_or_else(|| panic!("missing {}", icon.path()));
            assert!(bytes.starts_with(b"<svg"), "{icon:?}");
        }
    }
}
