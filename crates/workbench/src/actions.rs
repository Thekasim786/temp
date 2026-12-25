//! Actions the workbench handles. Their names are what `keymap::COMMANDS` refers to.

use gpui::actions;

actions!(
    workspace,
    [
        NewFile,
        OpenFile,
        OpenFolder,
        OpenRecent,
        ShowWelcome,
        CloseFolder,
        SaveAll,
        MarkdownPreview,
        MarkdownPreviewToSide,
        CopyPath,
        CopyRelativePath,
        RevealInOs,
        CloseWindow,
        CloseTab,
        CloseAllTabs,
        CloseSavedTabs,
        CloseOtherTabs,
        ReopenClosedTab,
        NextTab,
        PreviousTab,
        RecentTabNext,
        RecentTabPrevious,
        MoveTabLeft,
        MoveTabRight,
        OpenLastTab,
        FocusEditor,
        CommandPalette,
        QuickOpen,
        GoToLine,
        ShowAllEditors,
        NavigateBack,
        NavigateForward,
        ToggleSidebar,
        ToggleAiPanel,
        NewAgentChat,
        NewAgentChatInCopy,
        ShareAgentTask,
        SetUpCommandSandbox,
        RemoveCommandSandbox,
        LetCommandsReadFolders,
        CloseFoldersToCommands,
        CommandSandboxStatus,
        AttachFileToAgent,
        AttachSelectionToAgent,
        EditWithAi,
        ShowExplorer,
        ShowSearch,
        ShowSourceControl,
        ShowDebug,
        ShowExtensions,
        ToggleFullScreen,
        ToggleZenMode,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        OpenSettings,
        OpenSettingsFile,
        OpenSnippets,
        OpenKeyboardShortcuts,
        OpenKeybindingsFile,
        OpenDefaultKeybindings,
        SelectTheme,
        ChangeLanguageMode,
        ChangeIndentation,
        ChangeEncoding,
        ShowOutline,
        ChangeLineEndings,
        ToggleProblemsAfterLines,
        ToggleTagRenaming,
        ToggleWordWrap,
        ToggleStickyScroll,
        ToggleMinimap,
        ToggleRenderWhitespace,
        ToggleAutoSave,
        Find,
        FindReplace,
        FindNext,
        FindPrevious,
        CloseFind,
        ToggleCaseSensitive,
        ToggleWholeWord,
        ToggleRegex,
        ToggleFindInSelection,
        ReplaceNext,
        ReplaceAll,
        ReplaceInFiles,
        NextSearchResult,
        PreviousSearchResult,
        ToggleSearchCaseSensitive,
        ToggleSearchWholeWord,
        ToggleSearchRegex,
        ReplaceAllInFiles,
        ToggleSearchDetails,
        ClearSearchResults,
        SelectAllMatches,
        RunSearch,
        SplitEditor,
        SplitEditorOrthogonal,
        SplitEditorRight,
        SplitEditorDown,
        SplitEditorLeft,
        SplitEditorUp,
        FocusLeftGroup,
        FocusRightGroup,
        FocusAboveGroup,
        FocusBelowGroup,
        FocusNextGroup,
        FocusPreviousGroup,
        MoveEditorToNextGroup,
        MoveEditorToPreviousGroup,
        CloseEditorsInGroup,
        EvenEditorWidths,
        ToggleEditorGroupLayout,
        RestartLanguageServer,
        ManageWorkspaceTrust,
        ReopenWith,
        ShowProblems,
        ShowProcesses,
        ShowOutput,
        OpenView,
        NewWindow,
        ToggleInlineDiff,
        ToggleHideUnchanged,
        StartDebugging,
        RunWithoutDebugging,
        RunCode,
        RunBuildTask,
        RunTestTask,
        RunTask,
        RerunLastTask,
        TerminateTask,
        OpenTasksJson,
        StopCodeRun,
        SelectAndStartDebugging,
        DownloadJavaScriptDebugger,
        SelectDebugSession,
        ContinueDebugging,
        PauseDebugging,
        StopDebugging,
        RestartDebugging,
        StepOver,
        StepInto,
        StepOut,
        ShowDebugConsole,
        OpenLaunchJson,
        AddConditionalBreakpoint,
        AddLogPoint,
        EditBreakpoint,
        RemoveAllBreakpoints,
        EnableAllBreakpoints,
        DisableAllBreakpoints,
        AddToWatch,
        AddWatchExpression,
        GoToSymbolInEditor,
        GoToSymbolInWorkspace,
    ]
);

/// Ctrl+1..8: focus the editor group at `index` (0-based, in reading order), making
/// a new one beside the active group if there are fewer.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct FocusGroupAt {
    pub index: usize,
}

/// Runs a command of a plugin, for its shortcut.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct RunPlugin {
    pub plugin: String,
    pub command: String,
}

/// Runs a command of an extension's program, by the extension's id.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct RunExtension {
    pub extension: String,
    pub command: String,
}

/// Alt+1..9: switch to the tab at `index` (0-based).
#[derive(Clone, Debug, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct OpenTabAt {
    pub index: usize,
}

/// List navigation in pickers (command palette, Go to File, theme picker, ...).
pub mod picker {
    gpui::actions!(
        picker,
        [
            SelectNext,
            SelectPrevious,
            PageDown,
            PageUp,
            Confirm,
            Tick,
            Cancel
        ]
    );
}

/// The Explorer: file operations and keyboard navigation in the file tree.
pub mod explorer {
    gpui::actions!(
        explorer,
        [
            NewFile,
            NewFolder,
            Rename,
            Delete,
            Refresh,
            CollapseAll,
            FocusNext,
            FocusPrevious,
            Expand,
            Collapse,
            Open,
            AcceptInput,
            CancelInput,
            CopyPath,
            CopyRelativePath,
            RevealInOs,
            CutFile,
            CopyFile,
            PasteFile
        ]
    );
}

/// The list of places in a peek (Peek Definition, Peek References).
pub mod peek {
    gpui::actions!(peek, [SelectNext, SelectPrevious, Open]);
}

/// The instruction of an inline edit (Edit with AI).
pub mod inline_edit {
    gpui::actions!(inline_edit, [Submit, Accept]);
}

/// The integrated terminal and the panel that holds it.
pub mod terminal {
    gpui::actions!(
        terminal,
        [
            Toggle,
            New,
            TogglePanel,
            Kill,
            Focus,
            FocusNext,
            FocusPrevious,
            Copy,
            Paste,
            SelectAll,
            Clear,
            ScrollUp,
            ScrollDown,
            ScrollPageUp,
            ScrollPageDown,
            ScrollToTop,
            ScrollToBottom
        ]
    );
}

/// Source Control (git). Named so it does not hide the `git` crate in glob imports.
pub mod git_cmd {
    gpui::actions!(
        git,
        [
            Commit,
            StageFile,
            StageAll,
            UnstageFile,
            UnstageAll,
            DiscardFile,
            Refresh,
            Checkout,
            CreateBranch,
            Pull,
            Push,
            Fetch,
            Sync,
            Clone,
            Init,
            OpenChange,
            OpenFile,
            Stash,
            StashIncludeUntracked,
            StashApplyLatest,
            StashPopLatest,
            StashApply,
            StashPop,
            StashDrop,
            Merge,
            AbortMerge,
            DeleteBranch,
            UndoCommit,
            ToggleBlameEditorDecoration,
            ToggleBlameStatusBarItem,
            ViewFileHistory,
            ShowGraph,
            OpenBlameCommit,
            Rebase,
            ContinueRebase,
            AbortRebase,
            AbortPick,
            CreateTag,
            DeleteTag,
            PushTag
        ]
    );
}
