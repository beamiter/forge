//! App-side keybinding table: forge's `Action` set and its default
//! chords.
//!
//! The chord type itself — grammar, parsing, display and canonical
//! spelling — lives in [`jterm_core::keybindings`] and is shared by the
//! whole jterm family. This module only maps chords to forge actions.
//! Translating GTK key events into [`Chord`]s (ISO_Left_Tab folding,
//! modifier-mask extraction, keypad handling) is the frontend's job and
//! lives beside the window key controller in `main.rs`.

use jterm_core::keybindings::{is_unbind_token, parse, Chord};
use std::collections::HashMap;

const LAST_USED_TAB_CHORD: &str = "Ctrl+Alt+P";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeybindingOverrideIssue {
    /// Key inside `[keybindings]`, without the table prefix.
    pub(crate) key: String,
    pub(crate) message: String,
}

#[derive(Clone, Debug)]
struct ParsedOverride {
    key: String,
    action: Action,
    chord: Option<Chord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Action {
    NewTab,
    NewShellTab,
    NewBlockTab,
    NewUnifiedTab,
    NewChatTab,
    CloseTab,
    ClosePaneOrTab,
    Copy,
    QuickSelect,
    Paste,
    FontIncrease,
    FontDecrease,
    FontReset,
    OpacityIncrease,
    OpacityDecrease,
    ToggleSearch,
    ToggleCommandPalette,
    OpenVim9Ide,
    GreetAsciiOrganism,
    InspectAsciiOrganism,
    AskEva,
    ExplainWithEva,
    ShowEvaNeedsYou,
    PauseEvaCloud,
    ExpandVteCompanion,
    CollapseVteCompanion,
    ToggleSettings,
    ReloadConfig,
    SavedWindows,
    ToggleSidebar,
    CopyCurrentDirectory,
    ToggleWorkspaceWallpaper,
    ShowWorkspaceWallpaper,
    HideWorkspaceWallpaper,
    ToggleWallpaperAnimation,
    NextWallpaper,
    PreviousWallpaper,
    SplitHorizontal,
    SplitVertical,
    PrevTab,
    NextTab,
    SwitchToLastUsedTab,
    ScrollUp,
    ScrollDown,
    /// Unified command navigation is explicit and has no default shell chord.
    PreviousCommand,
    NextCommand,
    ReturnToLive,
    CopyCurrentCommand,
    ToggleCurrentCommandBookmark,
    /// Read-only comparison and exports over explicitly selected records.
    CompareSelectedOutputs,
    ExportSelectedMarkdown,
    ExportSelectedJson,
    CyclePaneFocusForward,
    CyclePaneFocusBackward,
    QuickSwitchTab(u8),
    /// Connect directly to the zero-based remote-host slot. Config keys expose
    /// the human-facing one-based form `connect_remote_1` … `_9`.
    ConnectRemote(u8),
    ShowRemotePicker,
    ShowRemoteDesktop,
    ResizePaneLeft,
    ResizePaneRight,
    ResizePaneUp,
    ResizePaneDown,
    TogglePaneZoom,
    /// Reset every split divider in the focused tab to an even share.
    /// Palette-only by default, like ember's PaneEqualize.
    EqualizePanes,
    /// Exchange the focused pane with the next one in visual order.
    /// Palette-only by default: frost's Ctrl+Shift+X chord is already
    /// FilterFailedBlocks here.
    SwapPanes,
    MovePaneToNewTab,
    FocusPaneLeft,
    FocusPaneRight,
    FocusPaneUp,
    FocusPaneDown,
    FilterTabs,
    CloseSelectedTabs,
    MoveTabLeft,
    MoveTabRight,
    DuplicateTab,
    ToggleTabMarked,
    ToggleTabPinned,
    ToggleTabPlacement,
    FilterFailedBlocks,
    FilterSlowBlocks,
    FilterPinnedBlocks,
    ClearBlockFilter,
    /// Select every finished block in the active block-mode pane.
    SelectAllBlocks,
    /// Remove every finished block from the active block-mode pane.
    ClearBlocks,
    /// Restore the most recently cleared set of finished blocks.
    UndoClearBlocks,
    OpenSharedBlockHistory,
    OpenSharedUnifiedHistory,
    /// Fold every finished block's output away.
    CollapseAllBlocks,
    /// Unfold every finished block's output.
    ExpandAllBlocks,
    /// Fold or unfold only the explicit selection; palette-only by default.
    CollapseSelectedBlocks,
    ExpandSelectedBlocks,
    /// Fold or unfold the selected block (or the newest one).
    ToggleBlockCollapsed,
    /// Put selected commands back into the live editor in terminal order.
    ReinputSelectedCommands,
    JumpToPrevPinned,
    JumpToNextPinned,
    JumpToPrevFailed,
    JumpToNextFailed,
    /// Write every block of the active pane's session to a timestamped
    /// Markdown / JSON file under the forge data directory.
    ExportSessionMarkdown,
    ExportSessionJson,
    ToggleDebugDashboard,
    /// Show/hide the right-side AI chat panel.
    ToggleAiPanel,
    /// Compatibility-only one-way opener used by older/sibling configs.
    /// Deliberately omitted from the command palette; Forge's canonical public
    /// action remains `toggle_ai_panel`.
    OpenAiPanel,
    /// Send the currently selected finished block (cmd + output + exit) to the
    /// AI panel as a fresh "explain this" question.
    AskAiAboutSelectedBlock,
    /// Open the approval-gated multi-turn shell Agent for the active Block pane.
    OpenAgent,
    /// Browse and resume provider-owned Codex and Claude conversations.
    OpenAgentSessions,
    /// Focus the Codex CLI conversation list without resuming a session.
    OpenCodexSessions,
    /// Show the native project chooser without starting a conversation.
    OpenCodexIde,
    /// Start or resume an interactive CLI in a separate local terminal.
    OpenCodexCli,
    ResumeCodexCli,
    OpenAgyCli,
    ResumeAgyCli,
    /// Show or hide the native Codex agent Tasks panel (isolated-worktree
    /// tasks). Ctrl+Alt+Shift+T by default; requires `agent_tasks_enabled`.
    ToggleTasksPanel,
    /// Open a fuzzy palette over this tab's finished-block command history.
    /// Enter pastes the selected command into the live input cell.
    HistoryPalette,
    /// Cross-block search palette — flat list of every line that matches
    /// the query across all finished blocks; Enter jumps to that hit.
    CrossBlockSearch,
    /// Workflows palette — fuzzy list of saved command templates; Enter
    /// opens an arg-entry dialog that substitutes placeholders and writes
    /// the resolved command into the live PTY (no auto-Enter).
    WorkflowsPalette,
    /// Open the bundled executable quick-start notebook.
    OpenWelcome,
    /// Install jsh, or update the installed one, in a dedicated tab.
    InstallJsh,
}

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Action::NewTab => "New tab",
            Action::NewShellTab => "New Shell tab",
            Action::NewBlockTab => "New Block tab",
            Action::NewUnifiedTab => "New Unified tab",
            Action::NewChatTab => "New Chat tab",

            Action::CloseTab => "Close tab",
            Action::ClosePaneOrTab => "Close focused pane or tab",
            Action::Copy => "Copy",
            Action::QuickSelect => "Quick Select · Copy paths, URLs, addresses, hashes and UUIDs",
            Action::Paste => "Paste",
            Action::FontIncrease => "Font size increase",
            Action::FontDecrease => "Font size decrease",
            Action::FontReset => "Reset font size",
            Action::OpacityIncrease => "Opacity increase",
            Action::OpacityDecrease => "Opacity decrease",
            Action::ToggleSearch => "Toggle search",
            Action::ToggleCommandPalette => "Command palette",
            Action::OpenVim9Ide => "Open Vim9 IDE workbench",
            Action::GreetAsciiOrganism => "Say hello to ASCII companion",
            Action::InspectAsciiOrganism => "Inspect ASCII companion",
            Action::AskEva => jterm_core::keybindings::EvaAction::Ask.title(),
            Action::ExplainWithEva => jterm_core::keybindings::EvaAction::ExplainSelection.title(),
            Action::ShowEvaNeedsYou => jterm_core::keybindings::EvaAction::NeedsYou.title(),
            Action::PauseEvaCloud => jterm_core::keybindings::EvaAction::PauseCloud.title(),
            Action::ExpandVteCompanion => "Expand VTE neutral companion",
            Action::CollapseVteCompanion => "Collapse VTE neutral companion",
            Action::ToggleSettings => "Toggle settings panel",
            Action::ReloadConfig => "Reload configuration",
            Action::SavedWindows => "Saved windows",
            Action::ToggleSidebar => "Toggle sidebar",
            Action::CopyCurrentDirectory => "Copy current directory",
            Action::ToggleWorkspaceWallpaper => "Toggle workspace wallpaper",
            Action::ShowWorkspaceWallpaper => "Show wallpaper",
            Action::HideWorkspaceWallpaper => "Hide wallpaper",
            Action::ToggleWallpaperAnimation => "Toggle wallpaper animation",
            Action::NextWallpaper => "Next wallpaper",
            Action::PreviousWallpaper => "Previous wallpaper",
            Action::SplitHorizontal => "Split left/right",
            Action::SplitVertical => "Split top/bottom",
            Action::PrevTab => "Previous tab",
            Action::NextTab => "Next tab",
            Action::SwitchToLastUsedTab => "Switch to last used tab",
            Action::ScrollUp => "Scroll up",
            Action::ScrollDown => "Scroll down",
            Action::PreviousCommand => "Previous command",
            Action::NextCommand => "Next command",
            Action::ReturnToLive => "Return to live",
            Action::CopyCurrentCommand => "Copy current command",
            Action::ToggleCurrentCommandBookmark => "Bookmark or unbookmark current command",
            Action::CompareSelectedOutputs => "Review and compare command output",
            Action::ExportSelectedMarkdown => "Export selected command records as Markdown",
            Action::ExportSelectedJson => "Export selected command records as JSON",
            Action::CyclePaneFocusForward => "Cycle pane focus forward",
            Action::CyclePaneFocusBackward => "Cycle pane focus backward",
            Action::QuickSwitchTab(n) => match n {
                0 => "Switch to tab 1",
                1 => "Switch to tab 2",
                2 => "Switch to tab 3",
                3 => "Switch to tab 4",
                4 => "Switch to tab 5",
                5 => "Switch to tab 6",
                6 => "Switch to tab 7",
                7 => "Switch to tab 8",
                8 => "Switch to tab 9",
                _ => "Switch to last tab",
            },
            Action::ConnectRemote(n) => match n {
                0 => "Connect to remote host 1",
                1 => "Connect to remote host 2",
                2 => "Connect to remote host 3",
                3 => "Connect to remote host 4",
                4 => "Connect to remote host 5",
                5 => "Connect to remote host 6",
                6 => "Connect to remote host 7",
                7 => "Connect to remote host 8",
                _ => "Connect to remote host 9",
            },
            Action::ShowRemotePicker => "Connect to remote host…",
            Action::ShowRemoteDesktop => "Remote desktop…",
            Action::ResizePaneLeft => "Resize pane left",
            Action::ResizePaneRight => "Resize pane right",
            Action::ResizePaneUp => "Resize pane up",
            Action::ResizePaneDown => "Resize pane down",
            Action::TogglePaneZoom => "Toggle pane zoom",
            Action::EqualizePanes => "Equalize pane sizes",
            Action::SwapPanes => "Swap with next pane",
            Action::MovePaneToNewTab => "Move pane to new tab",
            Action::FocusPaneLeft => "Focus pane left",
            Action::FocusPaneRight => "Focus pane right",
            Action::FocusPaneUp => "Focus pane up",
            Action::FocusPaneDown => "Focus pane down",
            Action::FilterTabs => "Filter tabs",
            Action::CloseSelectedTabs => "Close selected tabs",
            Action::MoveTabLeft => "Move tab left",
            Action::MoveTabRight => "Move tab right",
            Action::DuplicateTab => "Duplicate tab",
            Action::ToggleTabMarked => "Toggle tab marked",
            Action::ToggleTabPinned => "Toggle tab pinned",
            Action::ToggleTabPlacement => "Toggle tab placement (sidebar/top)",
            Action::FilterFailedBlocks => "Show only failed blocks",
            Action::FilterSlowBlocks => "Show only slow blocks",
            Action::FilterPinnedBlocks => "Show only bookmarked blocks",
            Action::ClearBlockFilter => "Show all blocks",
            Action::SelectAllBlocks => "Select all blocks",
            Action::ClearBlocks => "Clear blocks",
            Action::UndoClearBlocks => "Undo removing blocks",
            Action::OpenSharedBlockHistory => "Open shared Block history",
            Action::OpenSharedUnifiedHistory => "Open shared Unified history",
            Action::CollapseAllBlocks => "Collapse all blocks",
            Action::ExpandAllBlocks => "Expand all blocks",
            Action::CollapseSelectedBlocks => "Collapse selected output",
            Action::ExpandSelectedBlocks => "Expand selected output",
            Action::ToggleBlockCollapsed => "Collapse or expand block",
            Action::ReinputSelectedCommands => "Reinput selected commands",
            Action::JumpToPrevPinned => "Jump to previous bookmarked block",
            Action::JumpToNextPinned => "Jump to next bookmarked block",
            Action::JumpToPrevFailed => "Jump to previous failed block",
            Action::JumpToNextFailed => "Jump to next failed block",
            Action::ExportSessionMarkdown => "Export session as Markdown file",
            Action::ExportSessionJson => "Export session as JSON file",
            Action::ToggleDebugDashboard => "Toggle debug dashboard",
            Action::ToggleAiPanel => "Toggle AI panel",
            Action::OpenAiPanel => "Open AI panel",
            Action::AskAiAboutSelectedBlock => "Ask AI about selected block",
            Action::OpenAgentSessions => "Agent Sessions: browse and resume Codex / Claude",
            Action::OpenCodexSessions => "Show Codex CLI conversations",
            Action::OpenCodexIde => "Show Codex IDE",
            Action::OpenCodexCli => "Open Codex CLI in new tab",
            Action::ResumeCodexCli => "Resume Codex CLI in new tab",
            Action::OpenAgyCli => "Open agy CLI in new tab",
            Action::ResumeAgyCli => "Resume agy CLI in new tab",
            Action::OpenAgent => "Open shell Agent",
            Action::ToggleTasksPanel => "Toggle agent Tasks panel",
            Action::HistoryPalette => "Command history palette",
            Action::CrossBlockSearch => "Search blocks (substring/regex)",
            Action::WorkflowsPalette => "Workflows palette",
            Action::OpenWelcome => "Open welcome & quick start notebook",
            Action::InstallJsh => "Install or update jsh (jterm's shell)",
        }
    }

    pub(crate) fn config_key(&self) -> Option<&'static str> {
        match self {
            Action::NewTab => Some("new_tab"),
            Action::NewShellTab => Some("new_shell_tab"),
            Action::NewBlockTab => Some("new_block_tab"),
            Action::NewUnifiedTab => Some("new_unified_tab"),
            Action::NewChatTab => Some("new_chat_tab"),

            Action::CloseTab => Some("close_tab"),
            Action::ClosePaneOrTab => Some("close_pane_or_tab"),
            Action::Copy => Some("copy"),
            Action::QuickSelect => Some("quick_select"),
            Action::Paste => Some("paste"),
            Action::FontIncrease => Some("font_increase"),
            Action::FontDecrease => Some("font_decrease"),
            Action::FontReset => Some("font_reset"),
            Action::OpacityIncrease => Some("opacity_increase"),
            Action::OpacityDecrease => Some("opacity_decrease"),
            Action::ToggleSearch => Some("toggle_search"),
            Action::ToggleCommandPalette => Some("toggle_command_palette"),
            Action::OpenVim9Ide => Some("open_vim9_ide"),
            Action::GreetAsciiOrganism => Some("greet_ascii_organism"),
            Action::InspectAsciiOrganism => Some("inspect_ascii_organism"),
            Action::AskEva => Some("ask_eva"),
            Action::ExplainWithEva => Some("explain_with_eva"),
            Action::ShowEvaNeedsYou => Some("show_eva_needs_you"),
            Action::PauseEvaCloud => Some("pause_eva_cloud"),
            Action::ExpandVteCompanion | Action::CollapseVteCompanion => None,
            Action::ToggleSettings => Some("toggle_settings"),
            Action::ReloadConfig => Some("reload_config"),
            Action::SavedWindows => Some("saved_windows"),
            Action::ToggleSidebar => Some("toggle_sidebar"),
            Action::CopyCurrentDirectory => Some("copy_current_directory"),
            Action::ToggleWorkspaceWallpaper => Some("toggle_workspace_wallpaper"),
            Action::ShowWorkspaceWallpaper => Some("show_workspace_wallpaper"),
            Action::HideWorkspaceWallpaper => Some("hide_workspace_wallpaper"),
            Action::ToggleWallpaperAnimation => Some("toggle_wallpaper_animation"),
            Action::NextWallpaper => Some("next_wallpaper"),
            Action::PreviousWallpaper => Some("previous_wallpaper"),
            Action::SplitHorizontal => Some("split_horizontal"),
            Action::SplitVertical => Some("split_vertical"),
            Action::PrevTab => Some("prev_tab"),
            Action::NextTab => Some("next_tab"),
            Action::SwitchToLastUsedTab => Some("switch_to_last_used_tab"),
            Action::ScrollUp => Some("scroll_up"),
            Action::ScrollDown => Some("scroll_down"),
            Action::PreviousCommand => Some("previous_command"),
            Action::NextCommand => Some("next_command"),
            Action::ReturnToLive => Some("return_to_live"),
            Action::CopyCurrentCommand => Some("copy_current_command"),
            Action::ToggleCurrentCommandBookmark => Some("toggle_current_command_bookmark"),
            Action::CompareSelectedOutputs => Some("compare_selected_outputs"),
            Action::ExportSelectedMarkdown => Some("export_selected_markdown"),
            Action::ExportSelectedJson => Some("export_selected_json"),
            Action::CyclePaneFocusForward => Some("cycle_pane_focus_forward"),
            Action::CyclePaneFocusBackward => Some("cycle_pane_focus_backward"),
            Action::QuickSwitchTab(_) => None,
            Action::ConnectRemote(n) => match n {
                0 => Some("connect_remote_1"),
                1 => Some("connect_remote_2"),
                2 => Some("connect_remote_3"),
                3 => Some("connect_remote_4"),
                4 => Some("connect_remote_5"),
                5 => Some("connect_remote_6"),
                6 => Some("connect_remote_7"),
                7 => Some("connect_remote_8"),
                8 => Some("connect_remote_9"),
                _ => None,
            },
            Action::ShowRemotePicker => Some("show_remote_picker"),
            Action::ShowRemoteDesktop => Some("show_remote_desktop"),
            Action::ResizePaneLeft => Some("resize_pane_left"),
            Action::ResizePaneRight => Some("resize_pane_right"),
            Action::ResizePaneUp => Some("resize_pane_up"),
            Action::ResizePaneDown => Some("resize_pane_down"),
            Action::TogglePaneZoom => Some("toggle_pane_zoom"),
            Action::EqualizePanes => Some("equalize_panes"),
            Action::SwapPanes => Some("swap_panes"),
            Action::MovePaneToNewTab => Some("move_pane_to_new_tab"),
            Action::FocusPaneLeft => Some("focus_pane_left"),
            Action::FocusPaneRight => Some("focus_pane_right"),
            Action::FocusPaneUp => Some("focus_pane_up"),
            Action::FocusPaneDown => Some("focus_pane_down"),
            Action::FilterTabs => Some("filter_tabs"),
            Action::CloseSelectedTabs => Some("close_selected_tabs"),
            Action::MoveTabLeft => Some("move_tab_left"),
            Action::MoveTabRight => Some("move_tab_right"),
            Action::DuplicateTab => Some("duplicate_tab"),
            Action::ToggleTabMarked => Some("toggle_tab_marked"),
            Action::ToggleTabPinned => Some("toggle_tab_pinned"),
            Action::ToggleTabPlacement => Some("toggle_tab_placement"),
            Action::FilterFailedBlocks => Some("filter_failed_blocks"),
            Action::FilterSlowBlocks => Some("filter_slow_blocks"),
            Action::FilterPinnedBlocks => Some("filter_pinned_blocks"),
            Action::ClearBlockFilter => Some("clear_block_filter"),
            Action::SelectAllBlocks => Some("select_all_blocks"),
            Action::ClearBlocks => Some("clear_blocks"),
            Action::UndoClearBlocks => Some("undo_clear_blocks"),
            Action::OpenSharedBlockHistory => Some("open_shared_block_history"),
            Action::OpenSharedUnifiedHistory => Some("open_shared_unified_history"),
            Action::CollapseAllBlocks => Some("collapse_all_blocks"),
            Action::ExpandAllBlocks => Some("expand_all_blocks"),
            Action::CollapseSelectedBlocks => Some("collapse_selected_blocks"),
            Action::ExpandSelectedBlocks => Some("expand_selected_blocks"),
            Action::ToggleBlockCollapsed => Some("toggle_block_collapsed"),
            Action::ReinputSelectedCommands => Some("reinput_selected_commands"),
            Action::JumpToPrevPinned => Some("jump_to_prev_pinned"),
            Action::JumpToNextPinned => Some("jump_to_next_pinned"),
            Action::JumpToPrevFailed => Some("jump_to_prev_failed"),
            Action::JumpToNextFailed => Some("jump_to_next_failed"),
            Action::ExportSessionMarkdown => Some("export_session_markdown"),
            Action::ExportSessionJson => Some("export_session_json"),
            Action::ToggleDebugDashboard => Some("toggle_debug_dashboard"),
            Action::ToggleAiPanel => Some("toggle_ai_panel"),
            Action::OpenAiPanel => None,
            Action::AskAiAboutSelectedBlock => Some("ask_ai_about_selected_block"),
            Action::OpenAgentSessions => Some("open_agent_sessions"),
            Action::OpenCodexSessions => Some("open_codex_sessions"),
            Action::OpenCodexIde => Some("open_codex_ide"),
            Action::OpenCodexCli => Some("open_codex_cli"),
            Action::ResumeCodexCli => Some("resume_codex_cli"),
            Action::OpenAgyCli => Some("open_agy_cli"),
            Action::ResumeAgyCli => Some("resume_agy_cli"),
            Action::OpenAgent => Some("open_agent"),
            Action::ToggleTasksPanel => Some("toggle_tasks_panel"),
            Action::HistoryPalette => Some("history_palette"),
            Action::CrossBlockSearch => Some("cross_block_search"),
            Action::WorkflowsPalette => Some("workflows_palette"),
            Action::OpenWelcome => None,
            // Palette-only: too rare to spend a chord on.
            Action::InstallJsh => None,
        }
    }

    pub(crate) fn all_actions() -> Vec<Action> {
        vec![
            Action::NewTab,
            Action::NewShellTab,
            Action::NewBlockTab,
            Action::NewUnifiedTab,
            Action::NewChatTab,
            Action::CloseTab,
            Action::ClosePaneOrTab,
            Action::Copy,
            Action::QuickSelect,
            Action::Paste,
            Action::FontIncrease,
            Action::FontDecrease,
            Action::FontReset,
            Action::OpacityIncrease,
            Action::OpacityDecrease,
            Action::ToggleSearch,
            Action::ToggleCommandPalette,
            Action::OpenVim9Ide,
            Action::GreetAsciiOrganism,
            Action::InspectAsciiOrganism,
            Action::AskEva,
            Action::ExplainWithEva,
            Action::ShowEvaNeedsYou,
            Action::PauseEvaCloud,
            Action::ExpandVteCompanion,
            Action::CollapseVteCompanion,
            Action::ToggleSettings,
            Action::ReloadConfig,
            Action::SavedWindows,
            Action::ToggleSidebar,
            Action::CopyCurrentDirectory,
            Action::ToggleWorkspaceWallpaper,
            Action::ShowWorkspaceWallpaper,
            Action::HideWorkspaceWallpaper,
            Action::ToggleWallpaperAnimation,
            Action::NextWallpaper,
            Action::PreviousWallpaper,
            Action::SplitHorizontal,
            Action::SplitVertical,
            Action::PrevTab,
            Action::NextTab,
            Action::SwitchToLastUsedTab,
            Action::ScrollUp,
            Action::ScrollDown,
            Action::PreviousCommand,
            Action::NextCommand,
            Action::ReturnToLive,
            Action::CopyCurrentCommand,
            Action::ToggleCurrentCommandBookmark,
            Action::CompareSelectedOutputs,
            Action::ExportSelectedMarkdown,
            Action::ExportSelectedJson,
            Action::CyclePaneFocusForward,
            Action::CyclePaneFocusBackward,
            Action::ConnectRemote(0),
            Action::ConnectRemote(1),
            Action::ConnectRemote(2),
            Action::ConnectRemote(3),
            Action::ConnectRemote(4),
            Action::ConnectRemote(5),
            Action::ConnectRemote(6),
            Action::ConnectRemote(7),
            Action::ConnectRemote(8),
            Action::ShowRemotePicker,
            Action::ShowRemoteDesktop,
            Action::ResizePaneLeft,
            Action::ResizePaneRight,
            Action::ResizePaneUp,
            Action::ResizePaneDown,
            Action::TogglePaneZoom,
            Action::EqualizePanes,
            Action::SwapPanes,
            Action::MovePaneToNewTab,
            Action::FocusPaneLeft,
            Action::FocusPaneRight,
            Action::FocusPaneUp,
            Action::FocusPaneDown,
            Action::FilterTabs,
            Action::CloseSelectedTabs,
            Action::MoveTabLeft,
            Action::MoveTabRight,
            Action::DuplicateTab,
            Action::ToggleTabMarked,
            Action::ToggleTabPinned,
            Action::ToggleTabPlacement,
            Action::FilterFailedBlocks,
            Action::FilterSlowBlocks,
            Action::FilterPinnedBlocks,
            Action::ClearBlockFilter,
            Action::SelectAllBlocks,
            Action::ClearBlocks,
            Action::UndoClearBlocks,
            Action::OpenSharedBlockHistory,
            Action::OpenSharedUnifiedHistory,
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::CollapseSelectedBlocks,
            Action::ExpandSelectedBlocks,
            Action::ToggleBlockCollapsed,
            Action::ReinputSelectedCommands,
            Action::JumpToPrevPinned,
            Action::JumpToNextPinned,
            Action::JumpToPrevFailed,
            Action::JumpToNextFailed,
            Action::ExportSessionMarkdown,
            Action::ExportSessionJson,
            Action::ToggleDebugDashboard,
            Action::ToggleAiPanel,
            Action::AskAiAboutSelectedBlock,
            Action::OpenAgent,
            Action::OpenCodexSessions,
            Action::OpenCodexIde,
            Action::OpenCodexCli,
            Action::ResumeCodexCli,
            Action::OpenAgyCli,
            Action::ResumeAgyCli,
            Action::OpenAgentSessions,
            Action::ToggleTasksPanel,
            Action::HistoryPalette,
            Action::CrossBlockSearch,
            Action::WorkflowsPalette,
            Action::OpenWelcome,
            Action::InstallJsh,
        ]
    }

    /// Resolve both Forge's canonical config keys and compatibility aliases
    /// used by sibling jterm frontends. Canonical keys remain the values
    /// returned by [`Self::config_key`].
    pub(crate) fn from_config_key(key: &str) -> Option<Action> {
        if key == "agent:sessions" {
            return Some(Action::OpenAgentSessions);
        }
        let alias = match key {
            "agent:launch:codex" => Some(Action::OpenCodexCli),
            "agent:resume:codex" => Some(Action::ResumeCodexCli),
            "agent:launch:agy" => Some(Action::OpenAgyCli),
            "agent:resume:agy" => Some(Action::ResumeAgyCli),
            "edit:quick_select" => Some(Action::QuickSelect),
            "block:collapse_selected" => Some(Action::CollapseSelectedBlocks),
            "block:expand_selected" => Some(Action::ExpandSelectedBlocks),
            "open_ai_panel" => Some(Action::OpenAiPanel),
            "open_history_palette" => Some(Action::HistoryPalette),
            "open_workflows" => Some(Action::WorkflowsPalette),
            "open_palette" => Some(Action::ToggleCommandPalette),
            _ => None,
        };
        alias.or_else(|| {
            Self::all_actions()
                .into_iter()
                .find(|action| action.config_key() == Some(key))
        })
    }
}

pub(crate) use jterm_core::pane_layout::PaneDirection as Direction;

#[derive(Clone)]
pub(crate) struct KeybindingMap {
    pub(crate) bindings: HashMap<Chord, Action>,
}

impl KeybindingMap {
    pub(crate) fn from_defaults() -> Self {
        let mut bindings = HashMap::new();

        let mut bind = |s: &str, action: Action| {
            if let Ok(chord) = parse(s) {
                bindings.insert(chord, action);
            }
        };

        // Existing keybindings
        bind("Ctrl+Shift+T", Action::NewTab);
        bind("Ctrl+Shift+W", Action::ClosePaneOrTab);
        bind("Ctrl+Shift+C", Action::Copy);
        bind("Ctrl+Shift+Space", Action::QuickSelect);
        bind("Ctrl+Shift+V", Action::Paste);
        bind("Shift+Insert", Action::Paste);
        // Keep zoom on the same low-strain row in all jterm variants.
        bind("Ctrl+equal", Action::FontIncrease);
        bind("Ctrl+minus", Action::FontDecrease);
        bind("Ctrl+0", Action::FontReset);
        bind("Ctrl+Alt+equal", Action::OpacityIncrease);
        bind("Ctrl+Alt+minus", Action::OpacityDecrease);
        bind("Ctrl+Shift+F", Action::ToggleSearch);
        bind("Ctrl+Shift+P", Action::ToggleCommandPalette);
        bind("Ctrl+Alt+I", Action::OpenVim9Ide);
        bind("Ctrl+Shift+O", Action::ToggleSettings);
        bind("Ctrl+Shift+R", Action::ReloadConfig);
        bind("Ctrl+backslash", Action::ToggleSidebar);
        bind("Ctrl+Shift+L", Action::FilterTabs);
        bind("Ctrl+Shift+X", Action::FilterFailedBlocks);
        bind("Ctrl+Shift+N", Action::ClearBlockFilter);
        bind("Ctrl+Shift+A", Action::SelectAllBlocks);
        bind("Ctrl+Shift+I", Action::ReinputSelectedCommands);
        bind("Ctrl+Shift+K", Action::ClearBlocks);
        // Keep Warp's Ctrl+Shift+B available for block bookmarks.
        bind("Ctrl+Alt+B", Action::ToggleTabPlacement);
        bind("Ctrl+Shift+E", Action::SplitHorizontal);
        bind("Ctrl+Shift+D", Action::SplitVertical);
        bind("Ctrl+Shift+Tab", Action::PrevTab);
        bind("Ctrl+Tab", Action::NextTab);
        bind(LAST_USED_TAB_CHORD, Action::SwitchToLastUsedTab);
        bind("Ctrl+Up", Action::ScrollUp);
        bind("Ctrl+Down", Action::ScrollDown);
        bind("Ctrl+PageUp", Action::PrevTab);
        bind("Ctrl+PageDown", Action::NextTab);
        // Browser-style numbering: Ctrl+1..8 select those tabs, Ctrl+9 always
        // selects the last tab, and Ctrl+0 resets zoom.
        for digit in 1..=8u8 {
            bind(&format!("Ctrl+{digit}"), Action::QuickSwitchTab(digit - 1));
        }
        bind("Ctrl+9", Action::QuickSwitchTab(9));
        bind("Ctrl+Shift+S", Action::ShowRemotePicker);

        // One spatial layer across every terminal: add Shift for the rarer
        // resize operation. Ctrl+Alt reaches the app under JWM, unlike Alt-only.
        bind("Ctrl+Alt+Left", Action::FocusPaneLeft);
        bind("Ctrl+Alt+Right", Action::FocusPaneRight);
        bind("Ctrl+Alt+Up", Action::FocusPaneUp);
        bind("Ctrl+Alt+Down", Action::FocusPaneDown);
        bind("Ctrl+Alt+Shift+Left", Action::ResizePaneLeft);
        bind("Ctrl+Alt+Shift+Right", Action::ResizePaneRight);
        bind("Ctrl+Alt+Shift+Up", Action::ResizePaneUp);
        bind("Ctrl+Alt+Shift+Down", Action::ResizePaneDown);
        // GNOME (and some other DEs) grab Ctrl+Alt+arrows for workspace
        // switching before the app ever sees the event, so the spatial pane
        // operations also get vim-letter chords that no DE claims by default.
        bind("Ctrl+Alt+H", Action::FocusPaneLeft);
        bind("Ctrl+Alt+J", Action::FocusPaneDown);
        bind("Ctrl+Alt+K", Action::FocusPaneUp);
        bind("Ctrl+Alt+L", Action::FocusPaneRight);
        bind("Ctrl+Alt+Shift+H", Action::ResizePaneLeft);
        bind("Ctrl+Alt+Shift+J", Action::ResizePaneDown);
        bind("Ctrl+Alt+Shift+K", Action::ResizePaneUp);
        bind("Ctrl+Alt+Shift+L", Action::ResizePaneRight);
        bind("Ctrl+Shift+Z", Action::TogglePaneZoom);
        bind("Ctrl+Shift+!", Action::MovePaneToNewTab);
        bind("F12", Action::ToggleDebugDashboard);
        bind("Ctrl+Alt+Shift+A", Action::ToggleAiPanel);
        bind("Ctrl+Shift+Q", Action::AskAiAboutSelectedBlock);
        bind("Ctrl+Alt+G", Action::OpenAgent);
        bind("Ctrl+Alt+Shift+G", Action::OpenAgentSessions);
        bind("Ctrl+Alt+Shift+T", Action::ToggleTasksPanel);
        // Ctrl+R is consumed by bash readline in the live VTE, so the chord
        // for our block-history palette is Ctrl+Shift+H ("history").
        bind("Ctrl+Shift+H", Action::HistoryPalette);
        // Ctrl+Shift+G — "grep" muscle memory — opens the cross-block search
        // palette. Ctrl+Shift+F already drives the within-block VTE
        // highlighter (different UX).
        bind("Ctrl+Shift+G", Action::CrossBlockSearch);
        // Ctrl+Shift+M — "macros" / workflows palette over saved command
        // templates. (Ctrl+Shift+W is ClosePaneOrTab in browser muscle memory.)
        bind("Ctrl+Shift+M", Action::WorkflowsPalette);
        KeybindingMap { bindings }
    }

    /// Build the complete effective map from defaults and a user table.
    ///
    /// Configuration validation and runtime loading deliberately call this same
    /// path so a table accepted by `--check-config` cannot later be interpreted
    /// differently by the application.
    pub(crate) fn from_user_overrides(
        table: &toml::Table,
    ) -> Result<Self, Vec<KeybindingOverrideIssue>> {
        let mut map = Self::from_defaults();
        map.apply_user_overrides(table)?;
        Ok(map)
    }

    /// Atomically apply a complete `[keybindings]` table.
    ///
    /// Every overridden action is removed from a candidate map before any new
    /// chord is checked. This permits intentional swaps and transfers when both
    /// sides are present in the same table, while rejecting an override that
    /// steals a chord from an unchanged default. `self` is unchanged on every
    /// error, including parse/type errors and effective-map collisions.
    pub(crate) fn apply_user_overrides(
        &mut self,
        table: &toml::Table,
    ) -> Result<(), Vec<KeybindingOverrideIssue>> {
        let mut issues = Vec::new();
        let mut parsed = Vec::new();
        let mut overridden_actions: HashMap<Action, String> = HashMap::new();

        for (config_key, value) in table {
            let Some(action) = Action::from_config_key(config_key) else {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: "unknown action".to_string(),
                });
                continue;
            };

            if let Some(previous) = overridden_actions.insert(action, config_key.clone()) {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: format!(
                        "duplicates keybindings.{previous}; both names configure '{}'",
                        action.name()
                    ),
                });
                continue;
            }

            // `false` and the shared unbind tokens (empty string, "false",
            // "none", "disabled", "unbind") intentionally leave the action
            // unbound. This makes it possible to resolve a desktop/window-
            // manager conflict without inventing a dummy chord.
            if value.as_bool() == Some(false) {
                parsed.push(ParsedOverride {
                    key: config_key.clone(),
                    action,
                    chord: None,
                });
                continue;
            }
            let Some(key_str) = value.as_str() else {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: "expected a chord string or false".to_string(),
                });
                continue;
            };
            if is_unbind_token(key_str) {
                parsed.push(ParsedOverride {
                    key: config_key.clone(),
                    action,
                    chord: None,
                });
                continue;
            }

            let chord = match parse(key_str) {
                Ok(chord) => chord,
                Err(e) => {
                    issues.push(KeybindingOverrideIssue {
                        key: config_key.clone(),
                        message: e.to_string(),
                    });
                    continue;
                }
            };
            parsed.push(ParsedOverride {
                key: config_key.clone(),
                action,
                chord: Some(chord),
            });
        }

        let mut candidate = self.clone();
        for action in overridden_actions.keys() {
            candidate.bindings.retain(|_, bound| bound != action);
        }

        let mut requested: HashMap<Chord, (&str, Action)> = HashMap::new();
        for requested_override in &parsed {
            let Some(chord) = requested_override.chord else {
                continue;
            };
            if let Some((previous_key, previous_action)) =
                requested.insert(chord, (&requested_override.key, requested_override.action))
            {
                issues.push(KeybindingOverrideIssue {
                    key: requested_override.key.clone(),
                    message: format!(
                        "{} uses the same chord as keybindings.{previous_key} ('{}'); assign different chords",
                        chord.display(),
                        previous_action.name()
                    ),
                });
            }
            if let Some(existing) = candidate.bindings.get(&chord).copied() {
                // This newly added default must not invalidate older configs
                // that already use its chord. Two explicit requests still
                // conflict in the check above.
                if existing == Action::SwitchToLastUsedTab
                    && parse(LAST_USED_TAB_CHORD).ok() == Some(chord)
                {
                    continue;
                }
                let owner = existing.config_key().map_or_else(
                    || format!("the non-configurable default action '{}'", existing.name()),
                    |key| format!("keybindings.{key} ('{}')", existing.name()),
                );
                let recovery = if existing.config_key().is_some() {
                    "rebind or disable that action in the same [keybindings] table, or choose a different chord"
                } else {
                    "choose a different chord"
                };
                issues.push(KeybindingOverrideIssue {
                    key: requested_override.key.clone(),
                    message: format!(
                        "{} is already bound to {owner}; {recovery}",
                        chord.display()
                    ),
                });
            }
        }

        if !issues.is_empty() {
            return Err(issues);
        }

        for requested_override in parsed {
            if let Some(chord) = requested_override.chord {
                candidate.bindings.insert(chord, requested_override.action);
            }
        }
        *self = candidate;
        Ok(())
    }

    pub(crate) fn lookup(&self, chord: &Chord) -> Option<Action> {
        self.bindings.get(chord).copied()
    }

    pub(crate) fn binding_display(&self, action: &Action) -> String {
        let chords: Vec<_> = self
            .bindings
            .iter()
            .filter(|(_, a)| *a == action)
            .map(|(k, _)| k.display())
            .collect();
        chords.join(", ")
    }

    /// Compact menu hints reflect only the current map, never default fallbacks.
    pub(crate) fn menu_binding_display(&self, action: &Action) -> String {
        let mut chords: Vec<_> = self
            .bindings
            .iter()
            .filter(|(_, bound)| *bound == action)
            .map(|(chord, _)| chord.display())
            .collect();
        chords.sort();
        chords.dedup();
        let more = chords.len() > 3;
        chords.truncate(3);
        let mut label = chords.join(" / ");
        if more {
            label.push_str(" / …");
        }
        let mut chars = label.chars();
        let mut bounded: String = chars.by_ref().take(96).collect();
        if chars.next().is_some() {
            bounded.push('…');
        }
        bounded
    }

    pub(crate) fn all_bound_actions(&self) -> Vec<(Action, String)> {
        let mut result = Vec::new();
        for action in Action::all_actions() {
            let display = self.binding_display(&action);
            result.push((action, display));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    //! Table-driven regression tests over the default keybinding map. Pure
    //! data — no GTK runtime — so they run in CI without a display. They
    //! pin the two failure modes we've actually hit:
    //!
    //! - An action loses its default binding during a refactor (the
    //!   `bind!` call gets dropped or the `Action::` variant is renamed)
    //!   and silently becomes unreachable from the UI.
    //! - The chord grammar and display drift apart and config round-trip
    //!   breaks (`Ctrl+=`, digit keys, named keys). Grammar/display now
    //!   live in `jterm_core::keybindings`; the round-trip tests here keep
    //!   guarding the map against a core regression.
    //!
    //! They do NOT cover the runtime "VTE swallow" question (whether the
    //! live VTE consumes a chord before the block-mode capture phase sees
    //! it) — that needs a GTK event loop and is tracked separately.
    use super::*;
    #[test]
    fn wallpaper_animation_is_discoverable_and_only_explicitly_bound() {
        let action = Action::ToggleWallpaperAnimation;
        assert_eq!(
            Action::from_config_key("toggle_wallpaper_animation"),
            Some(action)
        );
        let mut custom = KeybindingMap::from_defaults();
        assert!(custom.binding_display(&action).is_empty());
        let table = "toggle_wallpaper_animation = 'Alt+F8'"
            .parse::<toml::Table>()
            .unwrap();
        custom.apply_user_overrides(&table).unwrap();
        assert_eq!(
            custom.lookup(&jterm_core::keybindings::parse("Alt+F8").unwrap()),
            Some(action)
        );
    }

    #[test]
    fn last_used_tab_is_configurable_and_respects_an_existing_chord() {
        let action = Action::SwitchToLastUsedTab;
        let default = parse("Ctrl+Alt+P").unwrap();
        let map = KeybindingMap::from_defaults();
        assert_eq!(map.lookup(&default), Some(action));
        assert!(map.all_bound_actions().iter().any(|(a, _)| *a == action));
        let bindings = |text: &str| KeybindingMap::from_user_overrides(&text.parse().unwrap());
        let remapped = bindings("switch_to_last_used_tab = 'F7'").unwrap();
        assert_eq!(remapped.lookup(&parse("F7").unwrap()), Some(action));
        assert_eq!(remapped.lookup(&default), None);
        let disabled = bindings("switch_to_last_used_tab = false").unwrap();
        assert_eq!(disabled.lookup(&default), None);
        let existing = bindings("duplicate_tab = 'Alt+Ctrl+P'").unwrap();
        assert_eq!(existing.lookup(&default), Some(Action::DuplicateTab));
        assert!(existing.binding_display(&action).is_empty());
        assert!(
            bindings("duplicate_tab = 'Ctrl+Alt+P'\nswitch_to_last_used_tab = 'Ctrl+Alt+P'")
                .is_err()
        );
    }

    #[test]
    fn explicit_tab_actions_have_independent_bindings() {
        let actions = Action::all_actions();
        let defaults = KeybindingMap::from_defaults();
        let mut overrides = toml::Table::new();
        for (index, (action, key)) in [
            (Action::NewShellTab, "new_shell_tab"),
            (Action::NewBlockTab, "new_block_tab"),
            (Action::NewUnifiedTab, "new_unified_tab"),
            (Action::NewChatTab, "new_chat_tab"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(actions[index + 1], action);
            assert_eq!(action.config_key(), Some(key));
            assert!(!defaults.bindings.values().any(|bound| *bound == action));
            let chord = format!("Ctrl+Alt+F{}", index + 1);
            overrides.insert(key.into(), toml::Value::String(chord));
        }
        let bound = KeybindingMap::from_user_overrides(&overrides).unwrap();
        assert_eq!(
            bound.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::NewTab)
        );
        for (index, action) in actions[1..5].iter().enumerate() {
            assert_eq!(
                bound.lookup(&parse(&format!("Ctrl+Alt+F{}", index + 1)).unwrap()),
                Some(*action)
            );
        }
    }

    #[test]
    fn eva_palette_titles_keep_existing_action_identity() {
        use jterm_core::keybindings::EvaAction;
        for (action, shared, key) in [
            (Action::AskEva, EvaAction::Ask, "ask_eva"),
            (
                Action::ExplainWithEva,
                EvaAction::ExplainSelection,
                "explain_with_eva",
            ),
            (
                Action::ShowEvaNeedsYou,
                EvaAction::NeedsYou,
                "show_eva_needs_you",
            ),
            (
                Action::PauseEvaCloud,
                EvaAction::PauseCloud,
                "pause_eva_cloud",
            ),
        ] {
            assert_eq!(action.name(), shared.title());
            assert_eq!(action.config_key(), Some(key));
            assert_eq!(Action::from_config_key(key), Some(action));
            assert!(Action::all_actions().contains(&action));
        }
    }

    #[test]
    fn quick_select_is_remappable_without_stealing_ctrl_space() {
        let map = KeybindingMap::from_defaults();
        let launch = jterm_core::keybindings::parse("Ctrl+Shift+Space").unwrap();
        assert_eq!(map.lookup(&launch), Some(Action::QuickSelect));
        assert_eq!(
            map.lookup(&jterm_core::keybindings::parse("Ctrl+Space").unwrap()),
            None
        );
        for name in ["quick_select", "edit:quick_select"] {
            let overrides = format!("'{name}' = 'F10'").parse::<toml::Table>().unwrap();
            let custom = KeybindingMap::from_user_overrides(&overrides).unwrap();
            assert_eq!(custom.lookup(&launch), None);
            assert_eq!(
                custom.lookup(&jterm_core::keybindings::parse("F10").unwrap()),
                Some(Action::QuickSelect)
            );
        }
    }

    #[test]
    fn inspection_is_discoverable_bindable_and_has_no_default_chord() {
        let action = Action::InspectAsciiOrganism;
        let defaults = KeybindingMap::from_defaults();
        assert!(Action::all_actions().contains(&action));
        assert!(defaults
            .all_bound_actions()
            .iter()
            .any(|(candidate, _)| *candidate == action));
        assert!(defaults.binding_display(&action).is_empty());
        assert_eq!(
            Action::from_config_key("inspect_ascii_organism"),
            Some(action)
        );
        let overrides = "inspect_ascii_organism = 'F10'"
            .parse::<toml::Table>()
            .unwrap();
        let customized = KeybindingMap::from_user_overrides(&overrides).unwrap();
        assert_eq!(
            customized.lookup(&jterm_core::keybindings::parse("F10").unwrap()),
            Some(action)
        );
    }

    #[test]
    fn selected_output_actions_are_discoverable_bindable_and_do_not_reserve_keys() {
        let defaults = KeybindingMap::from_defaults();
        for (action, key, alias) in [
            (
                Action::CollapseSelectedBlocks,
                "collapse_selected_blocks",
                "block:collapse_selected",
            ),
            (
                Action::ExpandSelectedBlocks,
                "expand_selected_blocks",
                "block:expand_selected",
            ),
        ] {
            assert_eq!(Action::from_config_key(key), Some(action));
            assert_eq!(Action::from_config_key(alias), Some(action));
            assert!(Action::all_actions().contains(&action));
            assert!(defaults.binding_display(&action).is_empty());
            for name in [key, alias] {
                let table = format!("'{name}' = 'F8'").parse::<toml::Table>().unwrap();
                let customized = KeybindingMap::from_user_overrides(&table).unwrap();
                assert_eq!(customized.lookup(&parse("F8").unwrap()), Some(action));
            }
        }
    }

    #[test]
    fn hello_is_discoverable_without_a_default_shortcut() {
        let map = KeybindingMap::from_defaults();
        assert!(map
            .all_bound_actions()
            .iter()
            .any(|(action, _)| *action == Action::GreetAsciiOrganism));
        assert!(map.binding_display(&Action::GreetAsciiOrganism).is_empty());
        assert_eq!(
            Action::from_config_key("greet_ascii_organism"),
            Some(Action::GreetAsciiOrganism)
        );
    }

    #[test]
    fn unified_navigation_is_discoverable_bindable_and_preserves_shell_keys() {
        let defaults = KeybindingMap::from_defaults();
        for (action, key) in [
            (Action::PreviousCommand, "previous_command"),
            (Action::NextCommand, "next_command"),
            (Action::ReturnToLive, "return_to_live"),
            (Action::CopyCurrentCommand, "copy_current_command"),
            (
                Action::ToggleCurrentCommandBookmark,
                "toggle_current_command_bookmark",
            ),
            (Action::CompareSelectedOutputs, "compare_selected_outputs"),
            (Action::ExportSelectedMarkdown, "export_selected_markdown"),
            (Action::ExportSelectedJson, "export_selected_json"),
        ] {
            assert_eq!(Action::from_config_key(key), Some(action));
            assert!(defaults
                .all_bound_actions()
                .iter()
                .any(|(candidate, _)| *candidate == action));
            assert!(defaults.binding_display(&action).is_empty());
            let table = format!("'{key}' = 'F8'").parse::<toml::Table>().unwrap();
            let customized = KeybindingMap::from_user_overrides(&table).unwrap();
            assert_eq!(customized.lookup(&parse("F8").unwrap()), Some(action));
        }
        assert_eq!(
            defaults.lookup(&parse("Ctrl+Up").unwrap()),
            Some(Action::ScrollUp)
        );
        assert_eq!(
            defaults.lookup(&parse("Ctrl+Down").unwrap()),
            Some(Action::ScrollDown)
        );
    }

    /// Every action advertised by `all_actions()` either has a default
    /// binding or is on the explicit "palette / TOML-only" allowlist
    /// below. The allowlist exists so a newly-added Action without a
    /// default still trips this test — forcing the author to either add
    /// a chord or consciously declare it palette-only.
    #[test]
    fn every_advertised_action_has_a_default_binding_or_is_allowlisted() {
        // Actions intentionally reachable only from the command palette
        // and/or user TOML overrides — they have no default chord on
        // purpose (chord exhaustion + low frequency of use).
        let palette_only: &[Action] = &[
            Action::CopyCurrentDirectory,
            Action::ToggleWorkspaceWallpaper,
            Action::ShowWorkspaceWallpaper,
            Action::HideWorkspaceWallpaper,
            Action::ToggleWallpaperAnimation,
            Action::NextWallpaper,
            Action::PreviousWallpaper,
            Action::SavedWindows,
            Action::NewShellTab,
            Action::NewBlockTab,
            Action::NewUnifiedTab,
            Action::NewChatTab,
            Action::AskEva,
            Action::ExplainWithEva,
            Action::ShowEvaNeedsYou,
            Action::PauseEvaCloud,
            Action::ShowRemoteDesktop,
            Action::GreetAsciiOrganism,
            Action::InspectAsciiOrganism,
            Action::ExpandVteCompanion,
            Action::CollapseVteCompanion,
            Action::CloseTab,
            Action::CyclePaneFocusForward,
            Action::CyclePaneFocusBackward,
            Action::ConnectRemote(0),
            Action::ConnectRemote(1),
            Action::ConnectRemote(2),
            Action::ConnectRemote(3),
            Action::ConnectRemote(4),
            Action::ConnectRemote(5),
            Action::ConnectRemote(6),
            Action::ConnectRemote(7),
            Action::ConnectRemote(8),
            Action::CloseSelectedTabs,
            Action::MoveTabLeft,
            Action::MoveTabRight,
            Action::DuplicateTab,
            Action::ToggleTabMarked,
            Action::ToggleTabPinned,
            Action::OpenWelcome,
            // Keep terminal chords available unless the user binds this search.
            Action::OpenCodexSessions,
            Action::OpenCodexIde,
            Action::OpenCodexCli,
            Action::ResumeCodexCli,
            Action::OpenAgyCli,
            Action::ResumeAgyCli,
            Action::FilterSlowBlocks,
            Action::FilterPinnedBlocks,
            Action::JumpToPrevPinned,
            Action::JumpToNextPinned,
            Action::UndoClearBlocks,
            Action::OpenSharedBlockHistory,
            Action::OpenSharedUnifiedHistory,
            Action::JumpToPrevFailed,
            Action::JumpToNextFailed,
            Action::PreviousCommand,
            Action::NextCommand,
            Action::ReturnToLive,
            Action::CopyCurrentCommand,
            Action::ToggleCurrentCommandBookmark,
            Action::CompareSelectedOutputs,
            Action::ExportSelectedMarkdown,
            Action::ExportSelectedJson,
            // Folding is a triage gesture, not a hot key: reachable from the
            // palette and bindable in TOML, like the rest of this list.
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::CollapseSelectedBlocks,
            Action::ExpandSelectedBlocks,
            Action::ToggleBlockCollapsed,
            // anvil leaves session export chordless too; both GTK terminals
            // reach it from the command palette only.
            Action::ExportSessionMarkdown,
            Action::ExportSessionJson,
            Action::InstallJsh,
            // Ember ships PaneEqualize chordless, and frost's PaneSwap chord
            // (Ctrl+Shift+X) is FilterFailedBlocks here, so both pane actions
            // stay palette-only while remaining bindable.
            Action::EqualizePanes,
            Action::SwapPanes,
        ];

        let map = KeybindingMap::from_defaults();
        let bound_actions: std::collections::HashSet<Action> =
            map.bindings.values().copied().collect();
        let allowed: std::collections::HashSet<Action> = palette_only.iter().copied().collect();

        let missing: Vec<_> = Action::all_actions()
            .into_iter()
            .filter(|a| !bound_actions.contains(a) && !allowed.contains(a))
            .collect();
        assert!(
            missing.is_empty(),
            "actions advertised by all_actions() but neither bound nor \
             marked palette-only: {missing:?} — either add a default chord \
             in `from_defaults()` or extend the `palette_only` allowlist here."
        );

        // Symmetric guard: allowlist must not list actions that DO have a
        // default binding (otherwise the allowlist drifts and stops being
        // a source of truth).
        let stale: Vec<_> = palette_only
            .iter()
            .copied()
            .filter(|a| bound_actions.contains(a))
            .collect();
        assert!(
            stale.is_empty(),
            "palette_only allowlist contains actions that DO have a default \
             chord: {stale:?} — remove them from the allowlist."
        );
    }

    /// Family contract: every row of `jterm_core`'s DEFAULT_CHORDS that
    /// maps onto a forge action must be bound to exactly that chord in
    /// the default map. The mapping is total on purpose — a new
    /// CommonAction variant fails to compile here until forge decides
    /// what it means locally.
    #[test]
    fn family_default_chord_contract_is_honored() {
        use jterm_core::keybindings::{CommonAction, DEFAULT_CHORDS};

        fn local(action: CommonAction) -> Action {
            match action {
                CommonAction::NewTab => Action::NewTab,
                CommonAction::ClosePaneOrTab => Action::ClosePaneOrTab,
                CommonAction::Copy => Action::Copy,
                CommonAction::Paste => Action::Paste,
                // forge binds both ctrl+tab and ctrl+pagedown to the same
                // local next/prev actions.
                CommonAction::NextTab | CommonAction::NextTabPage => Action::NextTab,
                CommonAction::PrevTab | CommonAction::PrevTabPage => Action::PrevTab,
                CommonAction::QuickSwitch(n) => Action::QuickSwitchTab(n - 1),
                CommonAction::LastTab => Action::QuickSwitchTab(9),
                CommonAction::FontIncrease => Action::FontIncrease,
                CommonAction::FontDecrease => Action::FontDecrease,
                CommonAction::FontReset => Action::FontReset,
                CommonAction::Search => Action::ToggleSearch,
                CommonAction::CommandPalette => Action::ToggleCommandPalette,
                CommonAction::Settings => Action::ToggleSettings,
                CommonAction::Sidebar => Action::ToggleSidebar,
                CommonAction::DebugPanel => Action::ToggleDebugDashboard,
                CommonAction::ScrollUp => Action::ScrollUp,
                CommonAction::ScrollDown => Action::ScrollDown,
                CommonAction::PaneFocusLeft => Action::FocusPaneLeft,
                CommonAction::PaneFocusRight => Action::FocusPaneRight,
                CommonAction::PaneFocusUp => Action::FocusPaneUp,
                CommonAction::PaneFocusDown => Action::FocusPaneDown,
                CommonAction::PaneResizeLeft => Action::ResizePaneLeft,
                CommonAction::PaneResizeRight => Action::ResizePaneRight,
                CommonAction::PaneResizeUp => Action::ResizePaneUp,
                CommonAction::PaneResizeDown => Action::ResizePaneDown,
                CommonAction::SplitSideBySide => Action::SplitHorizontal,
                CommonAction::SplitStacked => Action::SplitVertical,
                CommonAction::PaneZoom => Action::TogglePaneZoom,
            }
        }

        let map = KeybindingMap::from_defaults();
        for (common, chord_str) in DEFAULT_CHORDS {
            let chord = parse(chord_str).expect("contract chords always parse");
            let want = local(*common);
            assert_eq!(
                map.lookup(&chord),
                Some(want),
                "family contract: {chord_str} must be bound to {want:?}"
            );
        }
    }

    /// Defaults round-trip through both string forms. If `Chord::display`
    /// or `Chord::canonical` emit a form `parse` can't read, the user's
    /// settings export silently drops bindings on every reload.
    #[test]
    fn every_default_combo_round_trips_through_string_form() {
        let map = KeybindingMap::from_defaults();
        for (chord, action) in &map.bindings {
            for s in [chord.display(), chord.canonical()] {
                let parsed = parse(&s)
                    .unwrap_or_else(|e| panic!("round-trip failed for {action:?} → {s:?}: {e}"));
                assert_eq!(
                    parsed, *chord,
                    "round-trip mismatch for {action:?}: {chord:?} → {s:?} → {parsed:?}"
                );
            }
        }
    }

    /// Frozen list of chord strings the docs and settings UI publish.
    /// Adding more accepted forms is fine; removing one breaks config
    /// files in the wild.
    #[test]
    fn published_chord_strings_all_parse() {
        let known_good = [
            "Ctrl+Shift+T",
            "Ctrl+Shift+W",
            "Ctrl+Shift+C",
            "Ctrl+Shift+V",
            "Ctrl+=",
            "Ctrl+Shift+!",
            "Ctrl+Alt+Shift+A",
            "Ctrl+Alt+=",
            "Ctrl+Alt+-",
            "Ctrl+backslash",
            "Ctrl+minus",
            "Ctrl+Up",
            "Ctrl+Down",
            "Ctrl+PageUp",
            "Ctrl+PageDown",
            "Ctrl+Tab",
            "Ctrl+Shift+Tab",
            "Ctrl+Alt+Left",
            "Ctrl+Alt+Right",
            "Ctrl+Alt+Up",
            "Ctrl+Alt+Down",
            "Ctrl+Alt+Shift+Left",
            "Ctrl+Alt+Shift+Right",
            "Ctrl+Alt+Shift+Up",
            "Ctrl+Alt+Shift+Down",
            "Ctrl+Alt+B",
            "F12",
            "Ctrl+0",
            "Ctrl+9",
        ];
        for s in known_good {
            assert!(parse(s).is_ok(), "documented chord {s:?} must parse");
        }
    }

    /// Load-bearing block-mode (chord → action) pairs. The list lives
    /// here on purpose: when you intentionally rebind one, you'll fix
    /// this test in the same commit and a reviewer can spot the change.
    #[test]
    fn frozen_block_mode_chord_table() {
        let map = KeybindingMap::from_defaults();
        let expectations: &[(&str, Action)] = &[
            // Block list scroll.
            ("Ctrl+Up", Action::ScrollUp),
            ("Ctrl+Down", Action::ScrollDown),
            // Pane focus (used in block mode to jump between paned block lists).
            ("Ctrl+Alt+Left", Action::FocusPaneLeft),
            ("Ctrl+Alt+Right", Action::FocusPaneRight),
            ("Ctrl+Alt+Up", Action::FocusPaneUp),
            ("Ctrl+Alt+Down", Action::FocusPaneDown),
            // Vim-letter fallbacks for DEs that grab Ctrl+Alt+arrows (GNOME
            // workspace switching).
            ("Ctrl+Alt+H", Action::FocusPaneLeft),
            ("Ctrl+Alt+J", Action::FocusPaneDown),
            ("Ctrl+Alt+K", Action::FocusPaneUp),
            ("Ctrl+Alt+L", Action::FocusPaneRight),
            // Block-discovery surface.
            ("Ctrl+Shift+F", Action::ToggleSearch),
            ("Ctrl+Shift+P", Action::ToggleCommandPalette),
            ("Ctrl+Alt+I", Action::OpenVim9Ide),
            ("Ctrl+Shift+R", Action::ReloadConfig),
            ("Ctrl+Shift+S", Action::ShowRemotePicker),
            // Selection copy out of finished blocks.
            ("Ctrl+Shift+C", Action::Copy),
            ("Ctrl+Shift+Space", Action::QuickSelect),
            // Tab placement / sidebar — adjacent to the block list.
            ("Ctrl+Alt+B", Action::ToggleTabPlacement),
            ("Ctrl+backslash", Action::ToggleSidebar),
            // Tab filter palette.
            ("Ctrl+Shift+L", Action::FilterTabs),
            ("Ctrl+Shift+X", Action::FilterFailedBlocks),
            ("Ctrl+Shift+N", Action::ClearBlockFilter),
            // anvil/Warp block actions.
            ("Ctrl+Shift+A", Action::SelectAllBlocks),
            ("Ctrl+Shift+I", Action::ReinputSelectedCommands),
            ("Ctrl+Shift+K", Action::ClearBlocks),
            // AI sidebar keeps a non-conflicting chord.
            ("Ctrl+Alt+Shift+A", Action::ToggleAiPanel),
            ("Ctrl+Shift+Q", Action::AskAiAboutSelectedBlock),
            ("Ctrl+Alt+G", Action::OpenAgent),
            ("Ctrl+Alt+Shift+G", Action::OpenAgentSessions),
            ("Ctrl+Alt+Shift+T", Action::ToggleTasksPanel),
            // Block-history palette (Ctrl+R is bash readline, so we use Ctrl+Shift+H).
            ("Ctrl+Shift+H", Action::HistoryPalette),
            // Cross-block search palette.
            ("Ctrl+Shift+G", Action::CrossBlockSearch),
            // Workflows palette (parameterized templates).
            ("Ctrl+Shift+M", Action::WorkflowsPalette),
        ];
        for (chord, want_action) in expectations {
            let chord_parsed = parse(chord).expect("chord must parse");
            match map.lookup(&chord_parsed) {
                Some(actual) => assert_eq!(
                    actual, *want_action,
                    "{chord} expected {want_action:?}, got {actual:?}"
                ),
                None => panic!("{chord} is unbound in the default map"),
            }
        }
    }

    #[test]
    fn cross_block_search_action_copy_describes_built_in_search() {
        assert_eq!(
            Action::CrossBlockSearch.name(),
            "Search blocks (substring/regex)"
        );
    }

    /// Shared ergonomic contract used by anvil..4. Project-specific actions
    /// may add chords, but these common actions must never drift again.
    #[test]
    fn common_default_chord_table() {
        let map = KeybindingMap::from_defaults();
        let expectations = [
            ("Ctrl+Shift+T", Action::NewTab),
            ("Ctrl+Shift+W", Action::ClosePaneOrTab),
            ("Ctrl+Shift+C", Action::Copy),
            ("Ctrl+Shift+Space", Action::QuickSelect),
            ("Ctrl+Shift+V", Action::Paste),
            ("Shift+Insert", Action::Paste),
            ("Ctrl+Shift+F", Action::ToggleSearch),
            ("Ctrl+Shift+P", Action::ToggleCommandPalette),
            ("Ctrl+Alt+I", Action::OpenVim9Ide),
            ("Ctrl+Shift+O", Action::ToggleSettings),
            ("Ctrl+backslash", Action::ToggleSidebar),
            ("Ctrl+Shift+E", Action::SplitHorizontal),
            ("Ctrl+Shift+D", Action::SplitVertical),
            ("Ctrl+Alt+Left", Action::FocusPaneLeft),
            ("Ctrl+Alt+Right", Action::FocusPaneRight),
            ("Ctrl+Alt+Up", Action::FocusPaneUp),
            ("Ctrl+Alt+Down", Action::FocusPaneDown),
            ("Ctrl+Alt+Shift+Left", Action::ResizePaneLeft),
            ("Ctrl+Alt+Shift+Right", Action::ResizePaneRight),
            ("Ctrl+Alt+Shift+Up", Action::ResizePaneUp),
            ("Ctrl+Alt+Shift+Down", Action::ResizePaneDown),
            ("Ctrl+Alt+H", Action::FocusPaneLeft),
            ("Ctrl+Alt+J", Action::FocusPaneDown),
            ("Ctrl+Alt+K", Action::FocusPaneUp),
            ("Ctrl+Alt+L", Action::FocusPaneRight),
            ("Ctrl+Alt+Shift+H", Action::ResizePaneLeft),
            ("Ctrl+Alt+Shift+J", Action::ResizePaneDown),
            ("Ctrl+Alt+Shift+K", Action::ResizePaneUp),
            ("Ctrl+Alt+Shift+L", Action::ResizePaneRight),
            ("Ctrl+Tab", Action::NextTab),
            ("Ctrl+Shift+Tab", Action::PrevTab),
            ("Ctrl+=", Action::FontIncrease),
            ("Ctrl+-", Action::FontDecrease),
            ("Ctrl+0", Action::FontReset),
            ("F12", Action::ToggleDebugDashboard),
        ];
        for (chord, expected) in expectations {
            let chord_parsed = parse(chord).expect("common chord must parse");
            assert_eq!(map.lookup(&chord_parsed), Some(expected), "{chord}");
        }
    }

    /// Quick-switch digits follow browser muscle memory: 1..8 are direct and
    /// 9 always selects the last tab. Ctrl+0 belongs to font reset.
    #[test]
    fn browser_style_ctrl_digit_shortcuts_are_stable() {
        let map = KeybindingMap::from_defaults();
        for digit in 1u8..=8 {
            let chord = format!("Ctrl+{digit}");
            let parsed = parse(&chord).expect("digit chord must parse");
            match map.lookup(&parsed) {
                Some(Action::QuickSwitchTab(got)) => assert_eq!(got, digit - 1),
                other => panic!(
                    "{chord} expected QuickSwitchTab({}), got {other:?}",
                    digit - 1
                ),
            }
        }
        let nine = parse("Ctrl+9").expect("digit chord must parse");
        assert_eq!(map.lookup(&nine), Some(Action::QuickSwitchTab(9)));
        let zero = parse("Ctrl+0").expect("digit chord must parse");
        assert_eq!(map.lookup(&zero), Some(Action::FontReset));
    }

    /// `+` is also the chord separator, so it needs special-casing in the
    /// shared parser. Both documented forms must produce the same chord.
    #[test]
    fn plus_key_chord_special_cases_agree() {
        let a = parse("Ctrl+Shift++").expect("'Ctrl+Shift++' form");
        let b = parse("Ctrl+Shift+plus").expect("'Ctrl+Shift+plus' form");
        assert_eq!(a, b);
    }

    #[test]
    fn equal_key_has_config_and_display_aliases() {
        let symbolic = parse("Ctrl+=").expect("'Ctrl+=' form");
        let named = parse("Ctrl+equal").expect("'Ctrl+equal' form");
        assert_eq!(symbolic, named);
        assert_eq!(symbolic.display(), "Ctrl+=");
    }

    /// Shift+Tab arrives from GTK as ISO_Left_Tab; the frontend edge in
    /// `main.rs` folds it to Tab so a single chord entry covers both. The
    /// display must surface as Tab so the settings UI shows one canonical
    /// form.
    #[test]
    fn shift_tab_normalises_to_tab_in_display() {
        let chord = parse("Ctrl+Shift+Tab").expect("must parse");
        assert_eq!(chord.display(), "Ctrl+Shift+Tab");
    }

    /// The display strings the palette and dialogs publish are pinned:
    /// the migration to `jterm_core::keybindings` must not change the
    /// modifier order or the Enter/backslash spellings by accident.
    #[test]
    fn display_surface_spellings_are_stable() {
        let map = KeybindingMap::from_defaults();
        assert_eq!(map.binding_display(&Action::NewTab), "Ctrl+Shift+T");
        assert_eq!(
            map.binding_display(&Action::ToggleAiPanel),
            "Ctrl+Shift+Alt+A"
        );
        assert_eq!(
            map.binding_display(&Action::MovePaneToNewTab),
            "Ctrl+Shift+!"
        );
        assert_eq!(map.binding_display(&Action::FontIncrease), "Ctrl+=");
        // The shared display shows the literal `\` (the old app-local
        // display leaked the X11 keysym name "backslash" here).
        assert_eq!(map.binding_display(&Action::ToggleSidebar), "Ctrl+\\");
        assert_eq!(parse("ctrl+enter").unwrap().display(), "Ctrl+Enter");
    }

    /// Each Action variant's config_key must be unique — otherwise the
    /// TOML override path silently rebinds the wrong action.
    #[test]
    fn config_keys_are_unique_across_actions() {
        let mut seen: HashMap<&'static str, Action> = HashMap::new();
        for action in Action::all_actions() {
            if let Some(key) = action.config_key() {
                if let Some(prev) = seen.insert(key, action) {
                    panic!(
                        "config_key {key:?} reused: {prev:?} vs {action:?} — \
                         TOML override path would silently rebind one of them"
                    );
                }
            }
        }
    }

    #[test]
    fn sibling_config_aliases_resolve_without_replacing_canonical_keys() {
        assert_eq!(
            Action::from_config_key("open_ai_panel"),
            Some(Action::OpenAiPanel)
        );
        assert_eq!(
            Action::from_config_key("toggle_ai_panel"),
            Some(Action::ToggleAiPanel)
        );
        assert_ne!(Action::OpenAiPanel, Action::ToggleAiPanel);
        assert_eq!(Action::OpenAiPanel.config_key(), None);

        for (alias, canonical, action) in [
            (
                "open_history_palette",
                "history_palette",
                Action::HistoryPalette,
            ),
            (
                "open_workflows",
                "workflows_palette",
                Action::WorkflowsPalette,
            ),
            (
                "open_palette",
                "toggle_command_palette",
                Action::ToggleCommandPalette,
            ),
        ] {
            assert_eq!(Action::from_config_key(alias), Some(action));
            assert_eq!(Action::from_config_key(canonical), Some(action));
            assert_eq!(action.config_key(), Some(canonical));
        }
    }

    #[test]
    fn sibling_config_alias_can_rebind_its_forge_action() {
        let mut map = KeybindingMap::from_defaults();
        let chord = parse("F10").unwrap();
        let table = "open_history_palette = 'F10'"
            .parse::<toml::Table>()
            .unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(map.lookup(&chord), Some(Action::HistoryPalette));
        assert!(map.binding_display(&Action::HistoryPalette).contains("F10"));
    }

    #[test]
    fn indexed_remote_actions_use_one_based_config_keys_and_are_bindable() {
        for (index, key) in [
            "connect_remote_1",
            "connect_remote_2",
            "connect_remote_3",
            "connect_remote_4",
            "connect_remote_5",
            "connect_remote_6",
            "connect_remote_7",
            "connect_remote_8",
            "connect_remote_9",
        ]
        .into_iter()
        .enumerate()
        {
            let action = Action::ConnectRemote(index as u8);
            assert_eq!(action.config_key(), Some(key));
            assert_eq!(Action::from_config_key(key), Some(action));
        }
        assert_eq!(Action::ConnectRemote(9).config_key(), None);
        assert_eq!(Action::from_config_key("connect_remote_10"), None);

        let mut map = KeybindingMap::from_defaults();
        let table = "connect_remote_1 = 'F4'".parse::<toml::Table>().unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("F4").unwrap()),
            Some(Action::ConnectRemote(0))
        );
    }

    /// User-override path: applying a one-entry table drops the old
    /// binding and installs the new one. Guards against the rebind path
    /// losing its "drop old binding" step.
    #[test]
    fn user_override_replaces_default_binding() {
        let mut map = KeybindingMap::from_defaults();

        // ScrollUp is bound to Ctrl+Up by default; remap to F11.
        let mut table = toml::Table::new();
        table.insert("scroll_up".into(), toml::Value::String("F11".into()));
        map.apply_user_overrides(&table).unwrap();

        let old = parse("Ctrl+Up").unwrap();
        let new = parse("F11").unwrap();
        assert_eq!(map.lookup(&old), None, "old default must be removed");
        assert_eq!(map.lookup(&new), Some(Action::ScrollUp));
    }

    /// Session export ships chordless like anvil's, so the TOML keys are the
    /// only way a user can put it on a chord — and the command palette is the
    /// only way to reach it otherwise. Both halves are wiring that a rename
    /// could silently break.
    #[test]
    fn session_export_is_palette_only_yet_bindable_from_config() {
        let mut map = KeybindingMap::from_defaults();
        assert!(map
            .binding_display(&Action::ExportSessionMarkdown)
            .is_empty());
        assert!(map.binding_display(&Action::ExportSessionJson).is_empty());

        let markdown = parse("Ctrl+Shift+Alt+E").unwrap();
        let json = parse("Ctrl+Shift+Alt+U").unwrap();
        assert_eq!(map.lookup(&markdown), None, "chosen chord must start free");
        assert_eq!(map.lookup(&json), None, "chosen chord must start free");

        let mut table = toml::Table::new();
        table.insert(
            "export_session_markdown".into(),
            toml::Value::String("Ctrl+Shift+Alt+E".into()),
        );
        table.insert(
            "export_session_json".into(),
            toml::Value::String("Ctrl+Shift+Alt+U".into()),
        );
        map.apply_user_overrides(&table).unwrap();

        assert_eq!(map.lookup(&markdown), Some(Action::ExportSessionMarkdown));
        assert_eq!(map.lookup(&json), Some(Action::ExportSessionJson));
    }

    #[test]
    fn undo_clear_and_failed_navigation_are_palette_only_but_bindable() {
        let mut map = KeybindingMap::from_defaults();
        for action in [
            Action::UndoClearBlocks,
            Action::JumpToPrevFailed,
            Action::JumpToNextFailed,
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::ToggleBlockCollapsed,
        ] {
            assert!(map.binding_display(&action).is_empty());
        }

        let table = r#"
undo_clear_blocks = "F5"
jump_to_prev_failed = "F6"
jump_to_next_failed = "F7"
collapse_all_blocks = "F8"
expand_all_blocks = "F9"
toggle_block_collapsed = "F10"
"#
        .parse::<toml::Table>()
        .unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("F5").unwrap()),
            Some(Action::UndoClearBlocks)
        );
        assert_eq!(
            map.lookup(&parse("F8").unwrap()),
            Some(Action::CollapseAllBlocks)
        );
        assert_eq!(
            map.lookup(&parse("F9").unwrap()),
            Some(Action::ExpandAllBlocks)
        );
        assert_eq!(
            map.lookup(&parse("F10").unwrap()),
            Some(Action::ToggleBlockCollapsed)
        );
        assert_eq!(
            map.lookup(&parse("F6").unwrap()),
            Some(Action::JumpToPrevFailed)
        );
        assert_eq!(
            map.lookup(&parse("F7").unwrap()),
            Some(Action::JumpToNextFailed)
        );
    }

    #[test]
    fn pane_equalize_and_swap_are_palette_only_by_default_but_bindable() {
        // Ember ships PaneEqualize without a chord, and frost's PaneSwap chord
        // (Ctrl+Shift+X) already belongs to FilterFailedBlocks here, so both
        // actions ship unbound while remaining configurable.
        let map = KeybindingMap::from_defaults();
        assert!(map.binding_display(&Action::EqualizePanes).is_empty());
        assert!(map.binding_display(&Action::SwapPanes).is_empty());
        let palette_actions = map.all_bound_actions();
        assert!(palette_actions
            .iter()
            .any(|(action, _)| *action == Action::EqualizePanes));
        assert!(palette_actions
            .iter()
            .any(|(action, _)| *action == Action::SwapPanes));

        let mut table = toml::Table::new();
        table.insert(
            "equalize_panes".into(),
            toml::Value::String("Ctrl+Alt+E".into()),
        );
        table.insert(
            "swap_panes".into(),
            toml::Value::String("Ctrl+Alt+X".into()),
        );
        let mut map = KeybindingMap::from_defaults();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("Ctrl+Alt+E").unwrap()),
            Some(Action::EqualizePanes)
        );
        assert_eq!(
            map.lookup(&parse("Ctrl+Alt+X").unwrap()),
            Some(Action::SwapPanes)
        );
    }

    #[test]
    fn modifier_names_are_case_insensitive() {
        assert_eq!(
            parse("control+shift+t").unwrap(),
            parse("Ctrl+Shift+T").unwrap()
        );
    }

    /// The shared grammar deliberately widens what forge used to accept:
    /// `control`/`option` modifier aliases and case-insensitive named
    /// symbols all parse now, so overrides written for any jterm work here.
    #[test]
    fn widened_shared_grammar_accepts_family_aliases() {
        assert_eq!(parse("option+left").unwrap(), parse("Alt+Left").unwrap());
        assert_eq!(parse("ctrl+esc").unwrap(), parse("Ctrl+Escape").unwrap());
        assert_eq!(
            parse("ctrl+shift+EQUAL").unwrap(),
            parse("Ctrl+Shift+=").unwrap()
        );
    }

    #[test]
    fn parser_trims_whitespace_and_accepts_case_insensitive_named_keys() {
        assert_eq!(
            parse("  control + shift + pageup  ").unwrap(),
            parse("Ctrl+Shift+PageUp").unwrap()
        );
        assert_eq!(
            parse("ctrl+BACKSPACE").unwrap(),
            parse("Ctrl+Backspace").unwrap()
        );
    }

    #[test]
    fn invalid_override_keeps_default_binding() {
        let mut map = KeybindingMap::from_defaults();
        let original = parse("Ctrl+Shift+T").unwrap();
        let table = "new_tab = 'Ctrl+NoSuchModifier+T'"
            .parse::<toml::Table>()
            .unwrap();
        let issues = map.apply_user_overrides(&table).unwrap_err();
        assert!(issues.iter().any(|issue| issue.key == "new_tab"));
        assert_eq!(map.lookup(&original), Some(Action::NewTab));
    }

    #[test]
    fn conflicting_override_keeps_both_defaults() {
        let mut map = KeybindingMap::from_defaults();
        let new_tab = parse("Ctrl+Shift+T").unwrap();
        let paste = parse("Ctrl+Shift+V").unwrap();
        let table = "new_tab = 'Ctrl+Shift+V'".parse::<toml::Table>().unwrap();
        let issues = map.apply_user_overrides(&table).unwrap_err();
        assert!(issues.iter().any(|issue| {
            issue.key == "new_tab"
                && issue.message.contains("keybindings.paste")
                && issue.message.contains("rebind or disable")
        }));
        assert_eq!(map.lookup(&new_tab), Some(Action::NewTab));
        assert_eq!(map.lookup(&paste), Some(Action::Paste));
    }

    #[test]
    fn user_can_explicitly_disable_a_binding() {
        let mut map = KeybindingMap::from_defaults();
        let original = parse("Ctrl+Up").unwrap();
        let mut table = toml::Table::new();
        table.insert("scroll_up".into(), toml::Value::Boolean(false));
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(map.lookup(&original), None);
    }

    /// All shared unbind tokens work as string values, including the
    /// "unbind" spelling `jterm_core::is_unbind_token` adds on top of the
    /// historical forge set (empty/"none"/"disabled").
    #[test]
    fn string_unbind_tokens_disable_a_binding() {
        for token in ["", "none", "Disabled", "unbind", "false"] {
            let mut map = KeybindingMap::from_defaults();
            let original = parse("Ctrl+Up").unwrap();
            let mut table = toml::Table::new();
            table.insert("scroll_up".into(), toml::Value::String(token.into()));
            map.apply_user_overrides(&table).unwrap();
            assert_eq!(map.lookup(&original), None, "token {token:?} must unbind");
        }
    }

    #[test]
    fn override_cannot_steal_unchanged_default_and_is_atomic() {
        let mut map = KeybindingMap::from_defaults();
        let new_tab = parse("Ctrl+Shift+T").unwrap();
        let font_increase = parse("Ctrl+=").unwrap();
        let table = "font_increase = 'Ctrl+Shift+T'"
            .parse::<toml::Table>()
            .unwrap();

        let issues = map.apply_user_overrides(&table).unwrap_err();

        assert!(issues.iter().any(|issue| {
            issue.key == "font_increase"
                && issue.message.contains("keybindings.new_tab")
                && issue.message.contains("rebind or disable")
        }));
        assert_eq!(map.lookup(&new_tab), Some(Action::NewTab));
        assert_eq!(map.lookup(&font_increase), Some(Action::FontIncrease));
    }

    #[test]
    fn atomic_override_permits_swaps_and_explicit_reassignments() {
        let swapped = r#"
new_tab = "Ctrl+Shift+W"
close_pane_or_tab = "Ctrl+Shift+T"
"#
        .parse::<toml::Table>()
        .unwrap();
        let swapped_map = KeybindingMap::from_user_overrides(&swapped).unwrap();
        assert_eq!(
            swapped_map.lookup(&parse("Ctrl+Shift+W").unwrap()),
            Some(Action::NewTab)
        );
        assert_eq!(
            swapped_map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::ClosePaneOrTab)
        );

        let reassigned = r#"
new_tab = false
font_increase = "Ctrl+Shift+T"
"#
        .parse::<toml::Table>()
        .unwrap();
        let reassigned_map = KeybindingMap::from_user_overrides(&reassigned).unwrap();
        assert_eq!(
            reassigned_map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::FontIncrease)
        );
        assert_eq!(
            reassigned_map.lookup(&parse("Ctrl+=").unwrap()),
            None,
            "an explicit override replaces all defaults for that action"
        );
    }

    #[test]
    fn nonconflicting_override_builds_complete_effective_map() {
        let table = "font_increase = 'F10'".parse::<toml::Table>().unwrap();
        let map = KeybindingMap::from_user_overrides(&table).unwrap();

        assert_eq!(
            map.lookup(&parse("F10").unwrap()),
            Some(Action::FontIncrease)
        );
        assert_eq!(map.lookup(&parse("Ctrl+=").unwrap()), None);
        assert_eq!(
            map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::NewTab)
        );
    }

    #[test]
    fn anvil_block_action_defaults_are_not_shadowed() {
        let map = KeybindingMap::from_defaults();
        let cases = [
            ("Ctrl+Shift+A", Action::SelectAllBlocks),
            ("Ctrl+Shift+I", Action::ReinputSelectedCommands),
            ("Ctrl+Shift+K", Action::ClearBlocks),
            ("Ctrl+Alt+Shift+A", Action::ToggleAiPanel),
            ("Ctrl+Alt+=", Action::OpacityIncrease),
        ];
        for (binding, expected) in cases {
            let chord = parse(binding).expect("valid built-in binding");
            assert_eq!(map.lookup(&chord), Some(expected), "{binding}");
        }
    }
}

#[cfg(test)]
mod menu_hint_tests {
    use super::*;

    #[test]
    fn menu_bindings_are_current_sorted_bounded_and_optional() {
        let mut map = KeybindingMap::from_defaults();
        let mut overrides = toml::Table::new();
        overrides.insert("paste".into(), toml::Value::String("none".into()));
        map.apply_user_overrides(&overrides).unwrap();
        assert_eq!(map.menu_binding_display(&Action::Paste), "");
        for key in ["F9", "F6", "F8", "F7"] {
            map.bindings.insert(parse(key).unwrap(), Action::Paste);
        }
        assert_eq!(map.menu_binding_display(&Action::Paste), "F6 / F7 / F8 / …");
        overrides.insert("paste".into(), toml::Value::String("F10".into()));
        map.apply_user_overrides(&overrides).unwrap();
        assert_eq!(map.menu_binding_display(&Action::Paste), "F10");
        assert_eq!(map.lookup(&parse("F10").unwrap()), Some(Action::Paste));
        assert_eq!(map.lookup(&parse("F6").unwrap()), None);
    }
}
