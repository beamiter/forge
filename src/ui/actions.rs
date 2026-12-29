//! actions — UiState methods extracted from ui (mechanical split, no logic changes)
use crate::block_view::BlockFilterKind;
use adw::prelude::*;
use gtk4::glib;
use gtk4::Orientation;
use libadwaita as adw;
use std::rc::Rc;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::TerminalExt;

use super::*;
use crate::block_view::{
    ClearUndoToken, RecordNavigationResult, SessionExportFormat, TermView, UndoClearResult,
};
use crate::keybindings::{Action, Direction};

const MIN_AI_PANEL_WIDTH: i32 = 240;
const MAX_AI_PANEL_WIDTH: i32 = 1200;
const MIN_AI_WORKSPACE_WIDTH: i32 = 200;

fn cleared_blocks_message(count: usize) -> Option<String> {
    (count > 0).then(|| {
        let plural = if count == 1 { "" } else { "s" };
        format!("Cleared {count} block{plural}.")
    })
}

fn undo_clear_message(result: UndoClearResult) -> String {
    match result {
        UndoClearResult::Restored(count) => {
            let plural = if count == 1 { "" } else { "s" };
            format!("Restored {count} removed block{plural}.")
        }
        UndoClearResult::Empty => "No removed blocks to restore.".to_string(),
        UndoClearResult::Expired => "This clear can no longer be undone.".to_string(),
        UndoClearResult::Fullscreen => {
            "Exit the full-screen app before restoring removed blocks.".to_string()
        }
        UndoClearResult::AtCapacity => {
            "History retention limits prevent restoration. Undo is still available.".to_string()
        }
    }
}

fn undo_clear_is_retryable(result: UndoClearResult) -> bool {
    matches!(
        result,
        UndoClearResult::Fullscreen | UndoClearResult::AtCapacity
    )
}

fn apply_ai_panel_width(paned: &gtk4::Paned, requested_width: u32) {
    let total_width = paned.width();
    let Some(position) = restored_ai_panel_position(total_width, requested_width) else {
        return;
    };
    paned.set_position(position);
}

fn restored_ai_panel_position(total_width: i32, requested_width: u32) -> Option<i32> {
    if total_width <= MIN_AI_PANEL_WIDTH + MIN_AI_WORKSPACE_WIDTH {
        return None;
    }
    let available = total_width - MIN_AI_WORKSPACE_WIDTH;
    let panel_width = (requested_width as i32).clamp(MIN_AI_PANEL_WIDTH, available);
    Some(total_width - panel_width)
}

fn ai_panel_width_from_geometry(total_width: i32, position: i32) -> Option<u32> {
    if total_width <= 0 || position < 0 || position >= total_width {
        return None;
    }
    Some((total_width - position).clamp(MIN_AI_PANEL_WIDTH, MAX_AI_PANEL_WIDTH) as u32)
}

fn remote_host_index_for_action(
    index: u8,
    host_count: usize,
    safe_mode: bool,
) -> Result<usize, &'static str> {
    if safe_mode {
        return Err("Remote connections are disabled in safe mode.");
    }
    let index = usize::from(index);
    if index >= crate::config::MAX_REMOTE_HOSTS {
        return Err("Remote host index exceeds the supported 128-profile limit.");
    }
    if index >= host_count {
        return Err("That remote host is no longer configured.");
    }
    Ok(index)
}

fn record_navigation_toast(result: RecordNavigationResult) -> Option<&'static str> {
    match result {
        RecordNavigationResult::LocationUnavailable => {
            Some("This record has no exact terminal location and no retained output snapshot.")
        }
        // SnapshotView opens the read-only dialog instead of toasting.
        RecordNavigationResult::Navigated
        | RecordNavigationResult::NoMatchingRecord
        | RecordNavigationResult::SnapshotView { .. } => None,
    }
}

/// AdwToast retires its action button and dismisses the old toast after the
/// click signal. A retry needs a fresh toast, not a reset of the old object's
/// timeout. Both callbacks retain only weak references to their pane/window.
fn show_clear_undo_toast(
    overlay: &adw::ToastOverlay,
    owner: gtk4::glib::WeakRef<gtk4::Widget>,
    token: ClearUndoToken,
    message: &str,
) {
    let toast = adw::Toast::new(message);
    toast.set_button_label(Some("Undo"));
    toast.set_timeout(8);
    let overlay = overlay.downgrade();
    let retry_overlay = overlay.clone();
    toast.connect_button_clicked(move |_| {
        // A search callback may retain a closed TermView. Resolve the pane
        // through its root so detaching the leaf also retires the toast.
        let result = owner
            .upgrade()
            .and_then(|root| PaneLeaf::from_widget(&root))
            .and_then(|leaf| leaf.block_view())
            .map_or(UndoClearResult::Expired, |view| token.restore(&view));
        let message = undo_clear_message(result);
        if let Some(overlay) = retry_overlay.upgrade() {
            if undo_clear_is_retryable(result) {
                show_clear_undo_toast(&overlay, owner.clone(), token.clone(), &message);
            } else {
                overlay.add_toast(adw::Toast::new(&message));
            }
        }
    });
    if let Some(overlay) = overlay.upgrade() {
        overlay.add_toast(toast);
    }
}

impl UiState {
    /// Hotkey path for opacity: apply to the window, write through to the
    /// config (same persistence as the settings dialog, so the value survives
    /// restarts like it does in ember/frost), and show toast feedback.
    fn apply_opacity(&self, opacity: f64) {
        self.window_opacity.set(opacity);
        self.window.set_opacity(opacity);
        self.config.borrow_mut().window_opacity = opacity;
        self.persist_config();
        self.show_opacity_toast();
    }

    /// Hotkey feedback: show the current opacity as a percentage. Repeat
    /// presses update the toast in place rather than queueing one per step.
    fn show_opacity_toast(&self) {
        let message = format!("Opacity: {:.0}%", self.window_opacity.get() * 100.0);
        self.show_live_toast(&self.opacity_toast, &message);
    }

    fn show_live_toast(&self, slot: &Rc<RefCell<Option<adw::Toast>>>, message: &str) {
        let current = slot.borrow().clone();
        if let Some(toast) = current {
            toast.set_title(message);
            // Re-adding the same visible toast restarts its timeout.
            self.toast_overlay.add_toast(toast);
            return;
        }
        let toast = adw::Toast::new("");
        toast.set_use_markup(false);
        toast.set_title(message);
        toast.set_timeout(2);
        let weak = Rc::downgrade(slot);
        toast.connect_dismissed(move |_| {
            if let Some(slot) = weak.upgrade() {
                slot.borrow_mut().take();
            }
        });
        *slot.borrow_mut() = Some(toast.clone());
        self.toast_overlay.add_toast(toast);
    }

    fn report_record_navigation(&self, result: RecordNavigationResult) {
        if let RecordNavigationResult::SnapshotView { record_id } = result {
            self.show_record_snapshot_dialog(record_id);
            return;
        }
        if let Some(message) = record_navigation_toast(result) {
            self.toast_overlay.add_toast(adw::Toast::new(message));
        }
    }

    pub(super) fn quick_select_owner(&self) -> Option<gtk4::Widget> {
        if !self.terminal_workspace_visible() {
            return None;
        }
        if let Some(leaf) = self.current_pane_leaf() {
            return Some(leaf.root_widget());
        }
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let Some(terminal) = self.current_standalone_shared_terminal() {
            return Some(terminal.focus_widget());
        }
        None
    }

    pub(super) fn open_cli_tab(&self, action: Action, pane: Option<PaneLeaf>) {
        let child = pane
            .filter(|leaf| {
                self.terminal_workspace_visible()
                    && leaf.root_widget().is_mapped()
                    && !super::reference_shell::private_session(self)
                    && !leaf.is_remote()
            })
            .map(|leaf| leaf.process_probe().1);
        let safe_mode = std::env::var_os("FORGE_SAFE_MODE").is_some();
        match crate::cli_tab::prepare(action, safe_mode, child) {
            Ok((cwd, argv)) => self.add_new_tab_with_argv(Some(cwd), argv),
            Err(message) => self.toast_overlay.add_toast(adw::Toast::new(message)),
        }
    }

    pub(super) fn open_quick_select(&self, target: Option<gtk4::Widget>) {
        let Some(owner) = target
            .filter(|owner| owner.is_mapped() && self.quick_select_owner().as_ref() == Some(owner))
        else {
            self.toast_overlay.add_toast(adw::Toast::new(
                "Open Quick Select in a visible terminal pane.",
            ));
            return;
        };
        let source = match self.current_pane_leaf() {
            Some(PaneLeaf::Block(view)) => Some(crate::quick_select_dialog::block(&view)),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Some(PaneLeaf::Shared(view)) => view
                .terminal_pane()
                .and_then(crate::quick_select_dialog::screen),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Some(PaneLeaf::Vte(_)) => None,
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            None => self
                .current_standalone_shared_terminal()
                .and_then(|view| view.quick_select()),
            #[cfg(not(all(forge_shared_terminal, target_os = "linux")))]
            None => None,
        };
        if let Some(source) = source {
            crate::quick_select_dialog::present(
                &self.window,
                &owner,
                source,
                self.keybinding_map.clone(),
            );
        } else {
            self.toast_overlay
                .add_toast(adw::Toast::new("Quick Select needs an attached terminal."));
        }
    }

    pub(super) fn copy_current_directory_for(&self, target: Option<gtk4::Widget>) {
        let directory = target
            .filter(|target| {
                target.is_mapped()
                    && self.terminal_workspace_visible()
                    && self
                        .current_pane_leaf()
                        .is_some_and(|leaf| leaf.root_widget() == *target)
            })
            .and_then(|_| super::reference_shell::session_directory(self))
            .filter(|directory| {
                directory.len() <= 16 * 1024
                    && std::path::Path::new(directory).is_absolute()
                    && jterm_core::execution_journal::is_valid_jsh_cwd(directory)
            });
        if let Some(directory) = directory {
            self.window.clipboard().set_text(&directory);
            self.show_live_toast(&self.workspace_toast, "Current directory copied.");
        } else {
            self.show_live_toast(
                &self.workspace_toast,
                "The original pane's directory is unavailable or private.",
            );
        }
    }

    pub(crate) fn select_workspace_wallpaper(&self, theme: crate::welcome_scene::WelcomeTheme) {
        if std::env::var_os("FORGE_SAFE_MODE").is_some() {
            self.show_live_toast(
                &self.workspace_toast,
                "Wallpaper changes are unavailable in safe mode.",
            );
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            config.welcome_theme = theme;
            config.workspace_wallpaper = true;
        }
        self.sync_block_configs();
        self.persist_config();
        self.show_live_toast(
            &self.workspace_toast,
            &format!("Wallpaper: {} · {}", theme.label(), theme.chinese_name()),
        );
    }

    fn change_workspace_wallpaper(&self, action: Action) {
        if std::env::var_os("FORGE_SAFE_MODE").is_some() {
            self.show_live_toast(
                &self.workspace_toast,
                "Wallpaper changes are unavailable in safe mode.",
            );
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            match action {
                Action::ToggleWallpaperAnimation => {
                    config.wallpaper_animation = !config.wallpaper_animation;
                }
                Action::ShowWorkspaceWallpaper => config.workspace_wallpaper = true,
                Action::HideWorkspaceWallpaper => config.workspace_wallpaper = false,
                Action::ToggleWorkspaceWallpaper => {
                    config.workspace_wallpaper = !config.workspace_wallpaper
                }
                Action::NextWallpaper | Action::PreviousWallpaper => {
                    config.welcome_theme =
                        config
                            .welcome_theme
                            .offset(if action == Action::NextWallpaper {
                                1
                            } else {
                                -1
                            });
                    config.workspace_wallpaper = true;
                }
                _ => return,
            }
        }
        self.sync_block_configs();
        self.persist_config();
        let config = self.config.borrow();
        let message = if action == Action::ToggleWallpaperAnimation {
            if config.wallpaper_animation {
                "Wallpaper animation resumed.".into()
            } else {
                "Wallpaper animation paused.".into()
            }
        } else if config.workspace_wallpaper {
            format!("Wallpaper: {}", config.welcome_theme.label())
        } else {
            "Workspace wallpaper hidden.".into()
        };
        self.show_live_toast(&self.workspace_toast, &message);
    }

    pub(crate) fn execute_action(&self, action: Action) {
        if action == Action::ToggleSearch && !self.terminal_workspace_visible() {
            let Some(page) = self.notebook.current_page() else {
                return;
            };
            if self.search_bar.is_search_mode() {
                // Revealing the selected page also rebinds its open Find.
                self.activate_terminal_tab(page);
                return;
            }
            self.show_terminal_workspace();
        }

        #[cfg(forge_shared_terminal)]
        if matches!(
            action,
            Action::Copy
                | Action::Paste
                | Action::ToggleSearch
                | Action::ScrollUp
                | Action::ScrollDown
        ) {
            #[cfg(target_os = "linux")]
            if let Some(PaneLeaf::Shared(view)) = self.current_pane_leaf() {
                if action == Action::ToggleSearch {
                    self.toggle_search();
                } else {
                    view.terminal_action(action);
                }
                return;
            }
            if let Some(session) = self.current_standalone_shared_terminal() {
                if action == Action::ToggleSearch && self.search_bar.is_search_mode() {
                    self.toggle_search();
                } else {
                    session.terminal_action(action);
                }
                return;
            }
        }
        let font_step = 0.025;
        let opacity_step = 0.025;
        #[cfg(any(test, forge_legacy_renderer))]
        let current_terminal = self.current_terminal();

        match action {
            Action::CompareSelectedOutputs
            | Action::ExportSelectedMarkdown
            | Action::ExportSelectedJson => {
                let owner = self.current_term_view().map(|view| Rc::downgrade(&view));
                self.review_command_output_for(&owner, action);
            }
            Action::NewShellTab
            | Action::NewBlockTab
            | Action::NewUnifiedTab
            | Action::NewChatTab => {
                if std::env::var_os("FORGE_SAFE_MODE").is_none() {
                    let working_directory = self.current_local_pane_directory();
                    let startup = self.config.borrow().startup_commands.clone();
                    self.add_new_tab_in_mode(
                        working_directory,
                        None,
                        None,
                        crate::terminal::InitialCommands::from_config(startup.as_deref()),
                        action.new_tab_mode().expect("explicit tab mode"),
                    );
                }
            }
            Action::NewTab => {
                log::info!("New tab");
                let working_directory = self
                    .current_pane_leaf()
                    .and_then(|leaf| leaf.working_directory());
                let startup = self.config.borrow().startup_commands.clone();
                self.add_new_tab(
                    working_directory,
                    None,
                    None,
                    crate::terminal::InitialCommands::from_config(startup.as_deref()),
                );
            }
            Action::CloseTab => {
                log::info!("Close tab");
                self.remove_current_tab();
            }
            Action::ClosePaneOrTab => {
                log::info!("Close focused pane or tab");
                self.close_focused_pane_or_tab();
            }
            Action::QuickSelect => self.open_quick_select(self.quick_select_owner()),
            Action::Copy => {
                log::debug!(">>> UI Action::Copy triggered");
                if let Some(term_view) = self.current_term_view() {
                    log::debug!(">>> UI Copy: calling term_view.copy_to_clipboard");
                    term_view.copy_to_clipboard();
                    #[cfg(any(test, forge_legacy_renderer))]
                    return;
                }
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(ref term) = current_terminal {
                    crate::vte_reference::copy_selection(term);
                }
            }
            Action::Paste => {
                log::debug!(">>> UI Action::Paste triggered");
                if let Some(term_view) = self.current_term_view() {
                    log::debug!(">>> UI Paste: calling term_view.paste_from_clipboard");
                    term_view.paste_from_clipboard();
                    #[cfg(any(test, forge_legacy_renderer))]
                    return;
                }
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(ref term) = current_terminal {
                    term.paste_clipboard();
                }
            }
            Action::FontIncrease => {
                log::debug!("Font increase");
                let new_scale = (self.font_scale.get() + font_step).min(10.0);
                // Same apply-and-persist path as the settings dialog, so the
                // hotkey survives restarts like it does in ember/frost.
                self.apply_font_scale(new_scale);
            }
            Action::FontDecrease => {
                log::debug!("Font decrease");
                let new_scale = (self.font_scale.get() - font_step).max(0.1);
                self.apply_font_scale(new_scale);
            }
            Action::FontReset => {
                log::debug!("Font reset");
                self.apply_font_scale(1.0);
            }
            Action::OpacityIncrease => {
                log::debug!("Opacity increase");
                self.apply_opacity((self.window_opacity.get() + opacity_step).clamp(0.01, 1.0));
            }
            Action::OpacityDecrease => {
                log::debug!("Opacity decrease");
                self.apply_opacity((self.window_opacity.get() - opacity_step).clamp(0.01, 1.0));
            }
            Action::ToggleSearch => {
                log::debug!("Toggle search");
                self.toggle_search();
            }
            Action::PreviousCommand
            | Action::NextCommand
            | Action::ReturnToLive
            | Action::CopyCurrentCommand
            | Action::ToggleCurrentCommandBookmark => {
                if let Some(view) = self.current_term_view() {
                    self.execute_unified_navigation_for(&view, action);
                }
            }
            // Palette-only: these require the opening target, never a fallback
            // to the pane current at delayed generic action dispatch.
            Action::ExpandVteCompanion | Action::CollapseVteCompanion => {}
            Action::GreetAsciiOrganism => {
                let target = self.organism_greeting_target();
                self.greet_ascii_organism_for(&target);
            }
            Action::InspectAsciiOrganism => {
                let target = self.organism_greeting_target();
                self.inspect_ascii_organism_for(&target);
            }
            Action::PauseEvaCloud => {
                crate::eva_companion::pause_cloud(self.window.upcast_ref());
            }
            Action::AskEva | Action::ExplainWithEva | Action::ShowEvaNeedsYou => {
                use crate::eva_companion::{open_work_card, WorkCardEntry};
                let entry = match action {
                    Action::ExplainWithEva => WorkCardEntry::ExplainSelection,
                    Action::ShowEvaNeedsYou => WorkCardEntry::NeedsYou,
                    _ => WorkCardEntry::Ask,
                };
                open_work_card(self.window.upcast_ref(), entry);
            }
            Action::OpenVim9Ide => {
                if std::env::var_os("FORGE_SAFE_MODE").is_some() {
                    self.toast_overlay
                        .add_toast(adw::Toast::new("Vim9 IDE is unavailable in safe mode."));
                    return;
                }
                if self
                    .current_pane_leaf()
                    .is_some_and(|leaf| leaf.is_remote())
                {
                    self.toast_overlay.add_toast(adw::Toast::new(
                        "Vim9 IDE opens local projects. Select a local terminal pane first.",
                    ));
                    return;
                }
                let root = self
                    .current_local_pane_directory()
                    .map(std::path::PathBuf::from)
                    .filter(|path| path.is_dir())
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| std::path::PathBuf::from("/"));
                if let Err(error) =
                    crate::vim9_ide::launch(jterm_core::vim9::Vim9EntryRequest::user_action(root))
                {
                    self.toast_overlay
                        .add_toast(adw::Toast::new(&format!("Cannot open Vim9 IDE: {error}")));
                }
            }
            Action::ToggleCommandPalette => {
                log::debug!("Toggle command palette");
                self.toggle_unified_command_palette();
            }
            Action::ToggleSettings => {
                log::debug!("Toggle settings panel");
                self.toggle_settings_panel();
            }
            Action::SavedWindows => self.show_saved_windows(),
            Action::ReloadConfig => {
                log::info!("Reload configuration");
                self.reload_config();
            }
            Action::ToggleSidebar => {
                log::debug!("Toggle sidebar");
                self.toggle_sidebar();
            }
            Action::CopyCurrentDirectory => {
                self.copy_current_directory_for(
                    self.current_pane_leaf().map(|leaf| leaf.root_widget()),
                );
            }
            Action::ToggleWorkspaceWallpaper
            | Action::ShowWorkspaceWallpaper
            | Action::HideWorkspaceWallpaper
            | Action::ToggleWallpaperAnimation
            | Action::NextWallpaper
            | Action::PreviousWallpaper => {
                self.change_workspace_wallpaper(action);
            }
            Action::FilterTabs => {
                log::debug!("Filter tabs");
                self.apply_sidebar_view(crate::config::SidebarView::Tabs, false);
                self.sidebar_terminals.set_expanded(true);
                // The same filter lives in the drawer at compact widths.
                // Open the current presentation without closing an open one.
                if !self.sidebar.get_visible()
                    && !super::reference_shell::toggle_navigation_drawer_if_compact(
                        self,
                        Some(self.tab_search_entry.upcast_ref()),
                    )
                {
                    self.set_sidebar_visible(true, true);
                }
                self.tab_search_entry.set_can_focus(true);
                self.tab_search_entry.set_focusable(true);
                self.tab_search_entry.grab_focus();
            }
            Action::CloseSelectedTabs => {
                log::debug!("Close selected tabs");
                self.close_selected_tabs();
            }
            Action::SplitHorizontal => {
                log::debug!("Split horizontal");
                self.split_current(Orientation::Horizontal);
            }
            Action::SplitVertical => {
                log::debug!("Split vertical");
                self.split_current(Orientation::Vertical);
            }
            Action::PrevTab
            | Action::NextTab
            | Action::SwitchToLastUsedTab
            | Action::QuickSwitchTab(_) => self.switch_tab(action),
            Action::ScrollUp => {
                if let Some(term_view) = self.current_term_view() {
                    term_view.scroll_lines(-3);
                    #[cfg(any(test, forge_legacy_renderer))]
                    return;
                }
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(ref term) = current_terminal {
                    if let Some(adj) = term.vadjustment() {
                        let new_val = (adj.value() - adj.step_increment() * 3.0).max(adj.lower());
                        adj.set_value(new_val);
                    }
                }
            }
            Action::ScrollDown => {
                if let Some(term_view) = self.current_term_view() {
                    term_view.scroll_lines(3);
                    #[cfg(any(test, forge_legacy_renderer))]
                    return;
                }
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(ref term) = current_terminal {
                    if let Some(adj) = term.vadjustment() {
                        let max_val = adj.upper() - adj.page_size();
                        let new_val = (adj.value() + adj.step_increment() * 3.0).min(max_val);
                        adj.set_value(new_val);
                    }
                }
            }
            Action::CyclePaneFocusForward => {
                self.cycle_pane_focus(1);
            }
            Action::CyclePaneFocusBackward => {
                self.cycle_pane_focus(-1);
            }
            Action::ConnectRemote(index) => {
                let safe_mode = std::env::var_os("FORGE_SAFE_MODE").is_some();
                let host = {
                    let config = self.config.borrow();
                    remote_host_index_for_action(index, config.remote_hosts.len(), safe_mode)
                        .and_then(|index| {
                            crate::config::checked_remote_host(&config.remote_hosts, index).cloned()
                        })
                };
                match host {
                    Ok(host) => {
                        self.connect_remote(&host);
                    }
                    Err(message) => self.toast_overlay.add_toast(adw::Toast::new(message)),
                }
            }
            Action::ShowRemotePicker => {
                self.show_remote_picker();
            }
            Action::ShowRemoteDesktop => self.show_remote_desktop(),
            Action::ResizePaneLeft => {
                self.resize_pane(Orientation::Horizontal, -30);
            }
            Action::ResizePaneRight => {
                self.resize_pane(Orientation::Horizontal, 30);
            }
            Action::ResizePaneUp => {
                self.resize_pane(Orientation::Vertical, -30);
            }
            Action::ResizePaneDown => {
                self.resize_pane(Orientation::Vertical, 30);
            }
            Action::TogglePaneZoom => {
                self.toggle_pane_zoom();
            }
            Action::EqualizePanes => {
                self.equalize_panes();
            }
            Action::SwapPanes => {
                self.swap_active_pane_with_next();
            }
            Action::MovePaneToNewTab => {
                self.move_pane_to_new_tab();
            }
            Action::FocusPaneLeft => {
                self.focus_pane_directional(Direction::Left);
            }
            Action::FocusPaneRight => {
                self.focus_pane_directional(Direction::Right);
            }
            Action::FocusPaneUp => {
                self.focus_pane_directional(Direction::Up);
            }
            Action::FocusPaneDown => {
                self.focus_pane_directional(Direction::Down);
            }
            Action::MoveTabLeft => {
                self.move_tab_left();
            }
            Action::MoveTabRight => {
                self.move_tab_right();
            }
            Action::DuplicateTab => {
                self.duplicate_current_tab();
            }
            Action::ToggleTabMarked => {
                self.toggle_current_tab_marked();
            }
            Action::ToggleTabPinned => {
                self.toggle_current_tab_pinned();
            }
            Action::ToggleTabPlacement => {
                self.toggle_tab_placement();
            }
            Action::FilterFailedBlocks | Action::FilterSlowBlocks | Action::FilterPinnedBlocks => {
                let kind = match action {
                    Action::FilterSlowBlocks => BlockFilterKind::Slow,
                    Action::FilterPinnedBlocks => BlockFilterKind::Bookmarked,
                    _ => BlockFilterKind::Failed,
                };
                log::info!("Narrow blocks to {kind:?}");
                if let Some(term_view) = self.current_term_view() {
                    match term_view.apply_block_filter(kind) {
                        Some((0, _)) => {
                            // Nothing matched, so the pane would go blank. Say so
                            // and leave the stream as it was.
                            term_view.clear_block_filter();
                            self.toast_overlay.add_toast(adw::Toast::new(&format!(
                                "No {} blocks in this pane.",
                                kind.describe()
                            )));
                        }
                        Some((shown, total)) => {
                            self.toast_overlay.add_toast(adw::Toast::new(&format!(
                                "Showing {shown} of {total} blocks — \"Show all blocks\" restores the rest."
                            )));
                        }
                        None if !term_view.supports_block_mutation() => {
                            let label = kind.describe();
                            self.show_cross_block_search_for(term_view);
                            self.toast_overlay.add_toast(adw::Toast::new(&format!(
                                "Opened Browse — use the {label} filter in Unified mode."
                            )));
                        }
                        None => {}
                    }
                }
            }
            Action::ClearBlockFilter => {
                log::info!("Show all blocks");
                if let Some(term_view) = self.current_term_view() {
                    term_view.clear_block_filter();
                }
            }
            Action::SelectAllBlocks => {
                log::info!("Select all finished blocks");
                if let Some(term_view) = self.current_term_view() {
                    if !term_view.supports_block_mutation() {
                        self.toast_overlay.add_toast(adw::Toast::new(
                            "Unified mode uses Review or Browse to select across commands.",
                        ));
                    } else {
                        term_view.select_all_blocks();
                    }
                }
            }
            Action::ClearBlocks => {
                log::info!("Clear finished blocks");
                if let Some(term_view) = self.current_term_view() {
                    let (count, token) = term_view.clear_blocks_with_undo();
                    if let Some(message) = cleared_blocks_message(count) {
                        show_clear_undo_toast(
                            &self.toast_overlay,
                            term_view.widget().downgrade(),
                            token,
                            &message,
                        );
                    } else if !term_view.supports_block_mutation() {
                        // In Block, "nothing to clear" is self-evident from an
                        // empty pane. In Unified the pane is full of output
                        // that this action will never touch, so silence reads
                        // as a broken menu item.
                        self.toast_overlay.add_toast(adw::Toast::new(
                            "This terminal keeps a continuous screen — use the shell's own clear.",
                        ));
                    }
                }
            }
            Action::OpenSharedBlockHistory | Action::OpenSharedUnifiedHistory => {
                use crate::block_view::history_archive::{open_configured, Kind};
                let kind = if action == Action::OpenSharedBlockHistory {
                    Kind::Block
                } else {
                    Kind::Unified
                };
                if !open_configured(&self.window, kind, &self.config.borrow()) {
                    self.toast_overlay
                        .add_toast(adw::Toast::new("No shared archive was found."));
                }
            }
            Action::CollapseAllBlocks | Action::ExpandAllBlocks => {
                let collapse = action == Action::CollapseAllBlocks;
                log::info!(
                    "{} all finished blocks",
                    if collapse { "Collapse" } else { "Expand" }
                );
                if let Some(term_view) = self.current_term_view() {
                    if !term_view.supports_block_mutation() {
                        self.toast_overlay.add_toast(adw::Toast::new(
                            "Unified mode keeps a continuous stream without collapsible block cards.",
                        ));
                    } else {
                        let count = term_view.set_all_blocks_collapsed(collapse);
                        if count > 0 {
                            let plural = if count == 1 { "" } else { "s" };
                            let verb = if collapse { "Collapsed" } else { "Expanded" };
                            self.toast_overlay.add_toast(adw::Toast::new(&format!(
                                "{verb} {count} block{plural}."
                            )));
                        }
                    }
                }
            }
            Action::CollapseSelectedBlocks | Action::ExpandSelectedBlocks => {
                let collapse = action == Action::CollapseSelectedBlocks;
                let result = self.current_term_view().map_or(
                    crate::block_view::FoldSelectionResult::Unavailable,
                    |view| view.set_selected_blocks_collapsed(collapse),
                );
                self.toast_overlay
                    .add_toast(adw::Toast::new(&result.notice(collapse)));
            }
            Action::ToggleBlockCollapsed => {
                log::info!("Toggle block output");
                if let Some(term_view) = self.current_term_view() {
                    if !term_view.supports_block_mutation() {
                        self.toast_overlay.add_toast(adw::Toast::new(
                            "Unified mode keeps a continuous stream without collapsible block cards.",
                        ));
                    } else {
                        term_view.toggle_selected_block_collapsed();
                    }
                }
            }
            Action::UndoClearBlocks => {
                log::info!("Undo clear finished blocks");
                if let Some(term_view) = self.current_term_view() {
                    let result = term_view.undo_clear_blocks_result();
                    let message = undo_clear_message(result);
                    self.toast_overlay.add_toast(adw::Toast::new(&message));
                }
            }
            Action::ReinputSelectedCommands => {
                log::info!("Reinput selected commands");
                if let Some(term_view) = self.current_term_view() {
                    term_view.reinput_selected_commands();
                }
            }
            Action::JumpToPrevPinned => {
                if let Some(term_view) = self.current_term_view() {
                    term_view.jump_to_pinned(-1);
                }
            }
            Action::JumpToNextPinned => {
                if let Some(term_view) = self.current_term_view() {
                    term_view.jump_to_pinned(1);
                }
            }
            Action::JumpToPrevFailed => {
                if let Some(term_view) = self.current_term_view() {
                    self.report_record_navigation(term_view.jump_to_failed(-1));
                }
            }
            Action::JumpToNextFailed => {
                if let Some(term_view) = self.current_term_view() {
                    self.report_record_navigation(term_view.jump_to_failed(1));
                }
            }
            Action::ExportSessionMarkdown => {
                self.export_current_session(SessionExportFormat::Markdown);
            }
            Action::ExportSessionJson => {
                self.export_current_session(SessionExportFormat::Json);
            }
            Action::ToggleDebugDashboard => {
                log::debug!("Toggle debug dashboard");
                self.toggle_debug_dashboard();
            }
            Action::ToggleAiPanel => {
                log::debug!("Toggle AI panel");
                self.toggle_ai_panel();
            }
            Action::OpenAiPanel => {
                log::debug!("Open AI panel");
                self.open_ai_panel();
            }
            Action::AskAiAboutSelectedBlock => {
                log::debug!("Ask AI about selected block");
                self.ask_ai_about_selected_block();
            }
            Action::OpenCodexCli
            | Action::OpenAgyCli
            | Action::ResumeCodexCli
            | Action::ResumeAgyCli => self.open_cli_tab(action, self.current_pane_leaf()),
            Action::OpenCodexIde => super::reference_shell::open_codex_ide(self),
            Action::OpenAgentSessions | Action::OpenCodexSessions => {
                self.apply_sidebar_view(crate::config::SidebarView::Tabs, false);
                self.agent_workspace_expander.set_expanded(true);
                if !self.sidebar.get_visible()
                    && !super::reference_shell::toggle_navigation_drawer_if_compact(self, None)
                {
                    self.set_sidebar_visible(true, true);
                }
                if action == Action::OpenCodexSessions {
                    self.session_sidebar.show_codex_sessions();
                }
                self.session_sidebar.focus_search();
            }
            Action::OpenAgent => self.toggle_agent_panel(),
            Action::ToggleTasksPanel => {
                log::debug!("Toggle agent Tasks panel");
                self.toggle_tasks_panel();
            }
            Action::HistoryPalette => {
                log::debug!("Show history palette");
                self.show_unified_command_palette(crate::palette::PaletteMode::History);
            }
            Action::CrossBlockSearch => {
                log::debug!("Show cross-block search palette");
                self.show_cross_block_search();
            }
            Action::WorkflowsPalette => {
                log::debug!("Show workflows palette");
                self.show_unified_command_palette(crate::palette::PaletteMode::Workflows);
            }
            Action::OpenWelcome => self.open_welcome_notebook(),
            Action::InstallJsh => {
                log::info!("Install or update jsh");
                self.install_or_update_jsh();
            }
        }
    }

    /// Apply the right-side AI chat panel preference. Settings uses this path
    /// too, so changing "Show AI Chats at Startup" updates the live GTK
    /// layout instead of only changing the next-launch state.
    pub(crate) fn set_ai_panel_visible(&self, visible: bool, persist: bool) {
        let visible = visible && self.config.borrow().ai_enabled;
        let config_changed = self.config.borrow().ai_panel_visible != visible;
        if self.ai_panel_visible.get() == visible {
            self.config.borrow_mut().ai_panel_visible = visible;
            if visible {
                self.restore_ai_panel_width();
            }
            // The Tasks panel may own the shared slot even when this call is
            // a no-op for the AI side.
            self.sync_side_panel();
            if persist && config_changed {
                self.persist_config();
            }
            return;
        }
        if !visible {
            // Capture the divider before detaching the end child; once hidden,
            // Paned no longer exposes the panel's allocated width.
            self.capture_ai_panel_width();
        }
        self.ai_panel_visible.set(visible);
        self.sync_side_panel();
        if visible {
            self.restore_ai_panel_width();
        }
        self.config.borrow_mut().ai_panel_visible = visible;
        if persist {
            self.persist_config();
        }
    }

    /// Apply the combined right-side panel state: the shared stack is attached
    /// when either panel wants the slot, and the Tasks panel takes the page
    /// while it is open (the AI preference survives underneath).
    pub(crate) fn sync_side_panel(&self) {
        let tasks = self.agent_tasks.borrow().panel_visible;
        let chats = self.ai_panel_visible.get();
        self.workspace_stack.set_visible_child_name(if tasks {
            "tasks"
        } else if chats {
            "chats"
        } else {
            "terminal"
        });
        // The right side remains a context/diff drawer. The actual provider
        // composer and task approvals belong to the main workspace only.
        if matches!(
            self.side_stack.visible_child_name().as_deref(),
            Some("tasks" | "chats")
        ) {
            self.side_stack.set_visible_child_name("overview");
        }
        super::reference_shell::sync_inspector(self, false);
    }

    /// Show or hide the right-side AI chat panel. Persists the choice in
    /// `config.ai_panel_visible` so the panel state survives restart.
    pub(crate) fn toggle_ai_panel(&self) {
        let next = !self.ai_panel_visible.get();
        if next && !self.config.borrow().ai_enabled {
            self.show_ai_error("AI features are disabled in Settings or safe mode.");
            return;
        }
        self.ai_panel.retire_pending_navigation();
        self.set_ai_panel_visible(next, true);
        if self.ai_panel_visible.get() {
            self.agent_tasks.borrow_mut().panel_visible = false;
            self.sync_side_panel();
            self.ai_panel.focus_input();
        } else {
            self.focus_current_terminal();
        }
    }

    /// Backward-compatible one-way AI panel action. Repeating its shortcut
    /// keeps the panel open (and focuses its composer); only the canonical
    /// `toggle_ai_panel` action is allowed to close it.
    pub(crate) fn open_ai_panel(&self) {
        if !self.config.borrow().ai_enabled {
            self.show_ai_error("AI features are disabled in Settings or safe mode.");
            return;
        }
        self.ai_panel.retire_pending_navigation();
        self.set_ai_panel_visible(true, true);
        self.agent_tasks.borrow_mut().panel_visible = false;
        self.sync_side_panel();
        self.ai_panel.focus_input();
    }

    /// Restore the configured end-child width after GTK has allocated the
    /// Paned. The idle retry covers startup, config reload, and re-showing the
    /// panel before the current layout pass has completed.
    pub(crate) fn restore_ai_panel_width(&self) {
        if super::reference_shell::sync_inspector(self, false) {
            return;
        }
        if !self.ai_panel_visible.get() {
            return;
        }
        let requested_width = self.config.borrow().ai_panel_width;
        self.ai_panel_width_restoring.set(true);
        apply_ai_panel_width(&self.ai_paned, requested_width);

        let paned = self.ai_paned.clone();
        let visible = self.ai_panel_visible.clone();
        let restoring = self.ai_panel_width_restoring.clone();
        glib::idle_add_local_once(move || {
            if visible.get() {
                apply_ai_panel_width(&paned, requested_width);
            }
            glib::idle_add_local_once(move || restoring.set(false));
        });
    }

    /// Copy the currently allocated AI width into Config. Callers decide when
    /// to flush Config so drag notifications can be debounced into one write.
    pub(crate) fn capture_ai_panel_width(&self) -> bool {
        if self.window.has_css_class("reference-shell") {
            return false;
        }
        if !self.ai_panel_visible.get() || self.ai_panel_width_restoring.get() {
            return false;
        }
        let total_width = self.ai_paned.width();
        let position = self.ai_paned.position();
        let Some(measured) = ai_panel_width_from_geometry(total_width, position) else {
            return false;
        };
        let mut config = self.config.borrow_mut();
        if config.ai_panel_width == measured {
            return false;
        }
        config.ai_panel_width = measured;
        true
    }

    /// Grab the selected block's context (cmd + output + cwd + exit) from
    /// the active TermView and hand it to the AI panel. Opens the panel
    /// first if it's hidden; no-ops cleanly when nothing's selected or the
    /// active tab is VTE-mode.
    pub(crate) fn ask_ai_about_selected_block(&self) {
        if !self.config.borrow().ai_enabled {
            self.show_ai_error("AI features are disabled in Settings or safe mode.");
            return;
        }
        let Some(term_view) = self.current_term_view() else {
            log::debug!("AI: no active block-mode tab");
            self.show_ai_error(
                "This session has no recorded command selection. Select a finished command in a Block or Chat session.",
            );
            return;
        };
        let Some(ctx) = term_view.selected_block_context(80) else {
            log::debug!("AI: no block selected");
            self.show_ai_error(
                "Select a finished command Block first, then ask AI about it again.",
            );
            return;
        };
        self.ask_ai_about_block_context(ctx, crate::ai::BlockAiIntent::Ask);
    }

    pub(crate) fn connect_block_ai_action(&self, term_view: &Rc<TermView>) {
        let ui = self.clone();
        term_view.connect_ask_ai_about_block(move |context, intent| {
            ui.ask_ai_about_block_context(context, intent);
        });
        let ui = self.clone();
        let root_for_fix = term_view.widget().downgrade();
        term_view.connect_fix_block_with_agent(move || {
            // The menu click can come from a background pane: resolve the
            // emitting pane from its own widget rather than trusting focus.
            let Some(root) = root_for_fix.upgrade() else {
                return;
            };
            let Some(leaf) = PaneLeaf::from_widget(&root) else {
                ui.toast_overlay.add_toast(adw::Toast::new(
                    "The block's terminal pane is no longer available",
                ));
                return;
            };
            ui.fix_block_with_agent(&leaf);
        });
    }

    fn ask_ai_about_block_context(
        &self,
        ctx: crate::ai::BlockContext,
        intent: crate::ai::BlockAiIntent,
    ) {
        if !self.config.borrow().ai_enabled {
            self.show_ai_error("AI features are disabled in Settings or safe mode.");
            return;
        }
        if !self.ai_panel_visible.get() {
            self.toggle_ai_panel();
        }
        self.ai_panel.ask_about_block(ctx, intent);
    }

    /// Write the active Block pane's session to disk and tell the user where it
    /// went. Export is a fire-and-forget action with no visible side effect in
    /// the terminal, so a silent failure would be indistinguishable from a dead
    /// palette entry — both outcomes get a dialog.
    pub(crate) fn export_current_session(&self, format: SessionExportFormat) {
        let Some(term_view) = self.current_term_view() else {
            log::debug!("export: no Block pane in the active tab");
            self.show_session_export_result(
                "Session export unavailable",
                "Session export needs a Block-mode pane; the conventional VTE backend keeps no blocks.",
            );
            return;
        };
        match term_view.export_session_to_file(format) {
            Ok(path) => {
                log::info!("Session exported to {}", path.display());
                self.show_session_export_result(
                    "Session exported",
                    &format!("Wrote {}", path.display()),
                );
            }
            Err(error) => {
                log::warn!("Session export failed: {error}");
                self.show_session_export_result(
                    "Session export failed",
                    &format!("Could not write the export: {error}"),
                );
            }
        }
    }

    /// Palette and toolbar callers capture the owner before focus moves into
    /// their UI. A disappeared pane cannot be replaced by a new active tab.
    pub(super) fn review_command_output_for(
        &self,
        owner: &Option<std::rc::Weak<TermView>>,
        action: Action,
    ) {
        let Some(owner) = owner
            .as_ref()
            .and_then(std::rc::Weak::upgrade)
            .filter(|view| view.widget().root().is_some_and(|root| root.is_realized()))
        else {
            self.toast_overlay.add_toast(adw::Toast::new(
                "The source pane has no retained command records or is no longer available.",
            ));
            return;
        };
        let result = match action {
            Action::CompareSelectedOutputs => owner.show_command_output_review().map(|_| None),
            Action::ExportSelectedMarkdown => {
                owner.export_selected_records_or_review(SessionExportFormat::Markdown)
            }
            Action::ExportSelectedJson => {
                owner.export_selected_records_or_review(SessionExportFormat::Json)
            }
            _ => return,
        };
        match result {
            Ok(Some(path)) => self.show_session_export_result(
                "Selected records exported",
                &format!(
                    "Wrote {}",
                    jterm_core::review_input::safe_inline_display(&path.to_string_lossy(), 4096)
                ),
            ),
            Ok(None) => {}
            Err(message) => self.toast_overlay.add_toast(adw::Toast::new(&message)),
        }
    }

    fn show_session_export_result(&self, heading: &str, message: &str) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(message));
        crate::ui::reference_shell::style_workspace_dialog(&dialog);
        dialog.add_response("ok", "OK");
        dialog.set_default_response(Some("ok"));
        dialog.present(Some(&self.window));
    }

    pub(crate) fn show_ai_error(&self, message: &str) {
        let message = jterm_core::review_input::safe_multiline_display(message, 16 * 1024);
        let dialog = adw::AlertDialog::new(Some("AI unavailable"), Some(&message));
        crate::ui::reference_shell::style_workspace_dialog(&dialog);
        dialog.add_response("ok", "OK");
        dialog.set_default_response(Some("ok"));
        dialog.present(Some(&self.window));
    }

    pub(crate) fn focus_current_terminal(&self) {
        if let Some(page) = self.notebook.current_page() {
            if let Some(widget) = self.notebook.nth_page(Some(page)) {
                self.focus_terminal_in_page(&widget);
            }
        }
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn current_standalone_shared_terminal(
        &self,
    ) -> Option<Rc<super::shared_terminal::SharedTerminal>> {
        let index = self.notebook.current_page()?;
        let page = self.notebook.nth_page(Some(index))?;
        super::shared_terminal::SharedTerminal::from_page(&page)
    }

    /// Focus the active leaf through the recursive typed pane tree.
    pub(crate) fn focus_terminal_in_page(&self, widget: &gtk4::Widget) {
        #[cfg(forge_shared_terminal)]
        if let Some(session) = super::shared_terminal::SharedTerminal::from_page(widget) {
            session.focus();
            return;
        }
        if let Some(node) = PaneNode::from_widget(widget) {
            node.grab_focus();
        }
    }

    /// Return the page's exact Block controller, when the active leaf uses
    /// block mode. This mirrors `terminal_in_page` so tab activation never has to
    /// discover the live surface by walking through read-only snapshot VTEs.
    pub(crate) fn term_view_in_page(&self, widget: &gtk4::Widget) -> Option<Rc<TermView>> {
        PaneNode::from_widget(widget)
            .and_then(|node| node.active_leaf())
            .and_then(|leaf| leaf.block_view())
    }

    /// Return the page's exact live input surface.
    ///
    /// Block pages contain read-only VTE snapshots in addition to the active
    /// input VTE, so callers must use the typed pane controller rather than
    /// walking the GTK widget tree.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn terminal_in_page(&self, widget: &gtk4::Widget) -> Option<Terminal> {
        PaneNode::from_widget(widget).and_then(|node| node.active_terminal())
    }

    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn current_terminal(&self) -> Option<Terminal> {
        self.notebook
            .current_page()
            .and_then(|page_num| self.notebook.nth_page(Some(page_num)))
            .and_then(|widget| self.terminal_in_page(&widget))
    }

    pub(crate) fn current_pane_leaf(&self) -> Option<PaneLeaf> {
        self.notebook
            .current_page()
            .and_then(|page_num| self.notebook.nth_page(Some(page_num)))
            .and_then(|widget| PaneNode::from_widget(&widget))
            .and_then(|node| node.active_leaf())
    }

    pub(crate) fn current_local_pane_directory(&self) -> Option<String> {
        self.current_pane_leaf()
            .filter(|leaf| !leaf.is_remote())
            .and_then(|leaf| leaf.working_directory())
    }

    /// Receive the emitting pane directly; no operation depends on a delayed
    /// focus event making that pane the application-wide current terminal.
    pub(super) fn execute_unified_navigation_for(&self, view: &Rc<TermView>, action: Action) {
        if !view.widget().is_mapped() || !view.unified_navigation_available() {
            return;
        }
        match action {
            Action::PreviousCommand | Action::NextCommand => {
                match view.navigate_command(action == Action::NextCommand) {
                    Ok(RecordNavigationResult::SnapshotView { record_id }) => {
                        self.show_record_snapshot_dialog_for(view, record_id);
                    }
                    Ok(result) => self.report_record_navigation(result),
                    Err(message) => self.toast_overlay.add_toast(adw::Toast::new(message)),
                }
            }
            Action::ReturnToLive => {
                view.return_to_live();
            }
            Action::CopyCurrentCommand => {
                let message = match view.copy_current_command() {
                    Ok(()) => {
                        view.return_focus_from_unified_navigation_bar();
                        "Current command copied."
                    }
                    Err(message) => message,
                };
                self.toast_overlay.add_toast(adw::Toast::new(message));
            }
            Action::ToggleCurrentCommandBookmark => {
                match view.toggle_current_command_bookmark() {
                    Ok(_) => view.return_focus_from_unified_navigation_bar(),
                    Err(message) => self.toast_overlay.add_toast(adw::Toast::new(message)),
                }
            }
            Action::ToggleSearch => self.show_search_for(view),
            Action::CrossBlockSearch => self.show_cross_block_search_for(view.clone()),
            Action::CompareSelectedOutputs => {
                self.review_command_output_for(&Some(Rc::downgrade(view)), action);
            }
            _ => {}
        }
    }

    pub(crate) fn current_term_view(&self) -> Option<Rc<TermView>> {
        self.current_pane_leaf().and_then(|leaf| leaf.block_view())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ai_panel_width_from_geometry, cleared_blocks_message, record_navigation_toast,
        remote_host_index_for_action, restored_ai_panel_position, undo_clear_is_retryable,
        undo_clear_message,
    };
    use crate::block_view::{RecordNavigationResult, UndoClearResult};

    #[test]
    fn ai_panel_geometry_preserves_workspace_and_clamps_configured_limits() {
        assert_eq!(restored_ai_panel_position(800, 360), Some(440));
        assert_eq!(restored_ai_panel_position(800, 1200), Some(200));
        assert_eq!(restored_ai_panel_position(800, 100), Some(560));
        assert_eq!(restored_ai_panel_position(440, 360), None);

        assert_eq!(ai_panel_width_from_geometry(800, 440), Some(360));
        assert_eq!(ai_panel_width_from_geometry(2000, 100), Some(1200));
        assert_eq!(ai_panel_width_from_geometry(800, 800), None);
    }

    #[test]
    fn indexed_remote_actions_fail_closed_for_safe_mode_and_missing_hosts() {
        assert_eq!(remote_host_index_for_action(0, 1, false), Ok(0));
        assert_eq!(
            remote_host_index_for_action(1, 1, false),
            Err("That remote host is no longer configured.")
        );
        assert_eq!(
            remote_host_index_for_action(0, 1, true),
            Err("Remote connections are disabled in safe mode.")
        );
        assert_eq!(
            remote_host_index_for_action(128, 200, false),
            Err("Remote host index exceeds the supported 128-profile limit.")
        );
    }

    #[test]
    fn unavailable_record_target_has_action_feedback() {
        let message = record_navigation_toast(RecordNavigationResult::LocationUnavailable)
            .expect("an unavailable exact location must not be a silent no-op");
        assert!(message.contains("no retained output snapshot"));
        assert_eq!(
            record_navigation_toast(RecordNavigationResult::Navigated),
            None
        );
        assert_eq!(
            record_navigation_toast(RecordNavigationResult::SnapshotView { record_id: 7 }),
            None,
            "the snapshot dialog, not a toast, answers this result"
        );
    }

    #[test]
    fn clear_block_toasts_cover_empty_singular_and_plural_results() {
        assert_eq!(cleared_blocks_message(0), None);
        assert_eq!(
            cleared_blocks_message(1).as_deref(),
            Some("Cleared 1 block.")
        );
        assert_eq!(
            cleared_blocks_message(2).as_deref(),
            Some("Cleared 2 blocks.")
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::Empty),
            "No removed blocks to restore."
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::Expired),
            "This clear can no longer be undone."
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::Fullscreen),
            "Exit the full-screen app before restoring removed blocks."
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::AtCapacity),
            "History retention limits prevent restoration. Undo is still available."
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::Restored(1)),
            "Restored 1 removed block."
        );
        assert_eq!(
            undo_clear_message(UndoClearResult::Restored(2)),
            "Restored 2 removed blocks."
        );
        assert!(undo_clear_is_retryable(UndoClearResult::Fullscreen));
        assert!(undo_clear_is_retryable(UndoClearResult::AtCapacity));
        assert!(!undo_clear_is_retryable(UndoClearResult::Empty));
        assert!(!undo_clear_is_retryable(UndoClearResult::Expired));
        assert!(!undo_clear_is_retryable(UndoClearResult::Restored(1)));
    }
}
