//! tabs — UiState methods extracted from ui (mechanical split, no logic changes)
use adw::prelude::*;
use gtk4::gdk::ffi::GDK_BUTTON_PRIMARY;
use gtk4::gdk::{Key, ModifierType};
use gtk4::{glib, Label};
use gtk4::{EventControllerKey, GestureClick, ToggleButton};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::BorrowedFd;
use std::rc::Rc;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::TerminalExt;

use super::*;
use crate::block_view::{TermView, WelcomeChange};
use crate::keybindings::Action;
#[cfg(any(test, forge_legacy_renderer))]
use crate::state::kill_terminal_child;
use crate::state::{generate_session_id, kill_widget_child_processes};
#[cfg(any(not(all(forge_shared_terminal, target_os = "linux")), test))]
use crate::terminal::VteTerminalView;
#[cfg(any(test, forge_legacy_renderer))]
use crate::terminal::{collect_terminals, setup_terminal_click_handler};
use crate::terminal::{default_tab_title, show_rename_dialog_with_strip};

/// Only output from an admitted child may turn its connection badge green.
fn connect_remote_launch_status(leaf: &PaneLeaf, on_status: impl Fn(ConnStatus) + 'static) {
    match leaf {
        PaneLeaf::Block(view) => {
            view.connect_first_pty_output(move || on_status(ConnStatus::Connected));
        }
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        PaneLeaf::Shared(view) => {
            if view.launch_error().is_some() {
                on_status(ConnStatus::Disconnected);
            }
        }
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        PaneLeaf::Vte(view) => {
            let settled = Rc::new(Cell::new(false));
            let on_status = Rc::new(on_status);
            view.connect_launch_failed({
                let settled = settled.clone();
                let on_status = on_status.clone();
                move |_| {
                    settled.set(true);
                    on_status(ConnStatus::Disconnected);
                }
            });
            view.vte().connect_contents_changed(move |_| {
                if !settled.replace(true) {
                    on_status(ConnStatus::Connected);
                }
            });
        }
    }
}

struct TabLaunch<'a> {
    working_directory: Option<String>,
    tab_name: Option<String>,
    private_title: bool,
    session_id: Option<String>,
    initial_commands: crate::terminal::InitialCommands,
    argv_override: Option<Vec<String>>,
    /// Frozen host, reconnect attempt, and whether workspace restore replaced
    /// only the profile session id with the saved tab session.
    remote: Option<RemoteLaunch>,
    terminal_mode: crate::config::TerminalMode,
    /// Native agent task terminal extras: environment overlays (validation
    /// no-rc pins) and a one-shot spawn-resolved hook releasing the launch-time
    /// cwd descriptor. `None` for ordinary shells.
    task: Option<TaskSpawnExtras<'a>>,
}

/// Both the command palette and the tab menu duplicate a local shell.
/// Resolve the clicked page at activation time. A stale menu must not create
/// a shell in an unrelated directory after its source tab has exited.
fn duplicate_tab_launch(
    notebook: &gtk4::Notebook,
    page: &gtk4::Widget,
    default_mode: &crate::config::TerminalMode,
) -> Option<TabLaunch<'static>> {
    notebook.page_num(page)?;
    let leaf = PaneNode::from_widget(page).and_then(|node| node.active_leaf());
    Some(TabLaunch {
        working_directory: leaf.as_ref().and_then(PaneLeaf::working_directory),
        tab_name: custom_tab_title(notebook, page),
        private_title: tab_private_title_cell(page).is_some_and(|flag| flag.get()),
        terminal_mode: leaf
            .as_ref()
            .map_or_else(|| default_mode.clone(), PaneLeaf::presentation),
        session_id: None,
        initial_commands: crate::terminal::InitialCommands::default(),
        argv_override: None,
        remote: None,
        task: None,
    })
}

pub(super) struct TaskSpawnExtras<'a> {
    pub(super) role: crate::agent_task::TaskTerminalRole,
    pub(super) env_extra: Vec<(String, String)>,
    pub(super) pinned_directory: Option<BorrowedFd<'a>>,
    pub(super) on_launched: Option<Box<dyn FnOnce()>>,
}

struct RemoteLaunch {
    host: crate::config::RemoteHost,
    attempt: u32,
    profile_session_overridden: bool,
    plain_ssh_overlay: Option<super::remote_fs::FsExecutionOverlay>,
    replacement: Option<gtk4::Widget>,
}

type TitleChangedCallback = Box<dyn Fn(&str)>;
const TAB_PROCESS_LABEL_DATA: &str = "tab-process-label";

/// The render backend a managed remote tab launches with.
///
/// Always Block, whatever `_configured` says: reconnect depends on Block's
/// OSC 7/133/7770 metadata, its command results, and its history
/// save/restore, none of which the Unified backend keeps. The configured mode
/// is taken as an argument it deliberately ignores so that independence is
/// visible — and testable — at the one site that decides it. The mode chosen
/// here reaches `TermView::new` unchanged, so this is the whole decision.
fn remote_tab_terminal_mode(
    _configured: &crate::config::TerminalMode,
) -> crate::config::TerminalMode {
    crate::config::TerminalMode::Block
}

fn attach_tab_process_label(button: &ToggleButton, label: &Label) {
    unsafe {
        button.set_data::<Label>(TAB_PROCESS_LABEL_DATA, label.clone());
    }
}

fn tab_process_label(button: &ToggleButton) -> Option<Label> {
    unsafe {
        button
            .data::<Label>(TAB_PROCESS_LABEL_DATA)
            .map(|label| label.as_ref().clone())
    }
}

fn tab_foreground_process(
    page: &gtk4::Widget,
    foreground: &mut dyn FnMut(&PaneLeaf) -> Option<String>,
) -> Option<String> {
    PaneNode::from_widget(page).and_then(|node| node.leaves().iter().find_map(foreground))
}

fn update_tab_process_label(label: &Label, process: Option<&str>) {
    let text = process.unwrap_or_default();
    if text.is_empty() {
        // Hide first so clearing an obsolete badge does not affect layout.
        label.set_visible(false);
    }
    if label.text() != text {
        label.set_text(text);
    }
    if !text.is_empty() {
        label.set_visible(true);
    }
}

pub(super) fn tab_num_for_widget(widget: &gtk4::Widget) -> Option<u32> {
    widget
        .widget_name()
        .strip_prefix("tab-")
        .and_then(|value| value.parse().ok())
}

/// Walk up from any descendant to the widget carrying its `PaneLeaf` — the one
/// the split tree actually holds.
///
/// A pane nests its grid below a status header, and a Block pane also contains
/// finished-block VTEs, so no fixed number of parent hops finds the leaf. The
/// controller marker does.
fn pane_leaf_root_of(widget: &gtk4::Widget) -> Option<gtk4::Widget> {
    let mut candidate = Some(widget.clone());
    while let Some(current) = candidate {
        if PaneLeaf::from_widget(&current).is_some() {
            return Some(current);
        }
        candidate = current.parent();
    }
    None
}

/// Process callbacks must still name a real member of this UI's tree. A
/// detached leaf can retain the same tab caption as its promoted sibling;
/// that caption is never authority for a late exit callback.
fn terminal_target_is_attached(
    notebook: &gtk4::Notebook,
    retained_zoom: Option<(&gtk4::Widget, &gtk4::Widget)>,
    target: &gtk4::Widget,
) -> bool {
    (0..notebook.n_pages()).any(|index| {
        notebook
            .nth_page(Some(index))
            .is_some_and(|page| widget_is_within(target, &page))
    }) || retained_zoom.is_some_and(|(original, zoomed)| {
        widget_is_within(target, original) || widget_is_within(target, zoomed)
    })
}

/// What an OSC 0/2 title does to a tab label: `None` leaves it alone (the
/// user renamed the tab), an empty title restores `default` (the program is
/// handing the title back), anything else becomes the label.
/// A VTE pane's current directory for its default tab title: the OSC 7 value
/// or the shell's `/proc` cwd, not the directory the tab was opened in.
#[cfg(any(test, forge_legacy_renderer))]
fn vte_live_cwd(terminal: &glib::WeakRef<vte4::Terminal>) -> Option<String> {
    let terminal = terminal.upgrade()?;
    crate::terminal::terminal_working_directory(&terminal)
        .map(|cwd| jterm_core::review_input::safe_inline_display(&cwd, 4 * 1024))
}

fn pane_tab_title(reported: &str, default: &str) -> String {
    jterm_core::title_bar::tab_label(crate::jvide_title::for_display(reported), default)
}

fn tab_label_for_osc_title(title: &str, default: &str, custom: bool) -> Option<String> {
    if custom {
        None
    } else {
        Some(pane_tab_title(title, default))
    }
}

pub(super) fn notebook_page_named(notebook: &gtk4::Notebook, name: &str) -> Option<gtk4::Widget> {
    (0..notebook.n_pages()).find_map(|index| {
        notebook
            .nth_page(Some(index))
            .filter(|page| page.widget_name() == name)
    })
}

fn custom_tab_title(notebook: &gtk4::Notebook, page: &gtk4::Widget) -> Option<String> {
    let is_custom = tab_custom_title_cell(page).is_some_and(|flag| flag.get());
    is_custom
        .then(|| crate::state::tab_label_text(notebook, page))
        .flatten()
}

impl UiState {
    // GtkToggleButton consumes the press before a bubble gesture can
    // count two clicks. Use the strip's capture gesture, limiting rename
    // to the title so close, drag and multi-select keep their own events.
    fn bind_tab_rename(
        &self,
        select: &GestureClick,
        label: &Label,
        strip: &Label,
        custom: &Rc<Cell<bool>>,
        private: &Rc<Cell<bool>>,
    ) {
        let header = GestureClick::new();
        header.set_button(GDK_BUTTON_PRIMARY as u32);
        for (gesture, title) in [(&header, label), (select, strip)] {
            let title = title.clone();
            let label = label.clone();
            let strip = strip.clone();
            let window = self.window.clone();
            let custom = custom.clone();
            let private = private.clone();
            gesture.connect_pressed(move |gesture, presses, x, y| {
                if presses != 2 || has_command_modifier(gesture.current_event_state()) {
                    return;
                }
                let point = gtk4::graphene::Point::new(x as f32, y as f32);
                let Some(hit) = gesture
                    .widget()
                    .and_then(|w| w.compute_point(&title, &point))
                else {
                    return;
                };
                if title.contains(hit.x() as f64, hit.y() as f64) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    show_rename_dialog_with_strip(
                        &window,
                        &label,
                        &strip,
                        custom.clone(),
                        private.clone(),
                    );
                }
            });
        }
        label.add_controller(header);
    }

    /// Apply per-tab title privacy to every visible piece of tab chrome. The
    /// hidden Notebook header remains the real-title store used by rename,
    /// persistence and live OSC/CWD updates.
    pub(crate) fn set_tab_title_privacy(&self, page: &gtk4::Widget, private: bool) {
        set_tab_private_title(page, private);
        self.refresh_pane_headers_for(page);
        let real_title = crate::state::tab_label_text(&self.notebook, page).unwrap_or_default();
        let page_name = page.widget_name();
        let mut child = self.tab_strip.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.widget_name() != page_name {
                continue;
            }
            let Ok(button) = widget.downcast::<ToggleButton>() else {
                break;
            };
            let strip_label = unsafe {
                button
                    .data::<Label>("tab-title-label")
                    .map(|label| label.as_ref().clone())
            };
            if let Some(strip_label) = strip_label {
                strip_label.set_text(if private { "Private" } else { &real_title });
            }
            if let Some(process_label) = tab_process_label(&button) {
                let process = if private {
                    None
                } else {
                    tab_foreground_process(page, &mut PaneLeaf::foreground_process_name)
                };
                update_tab_process_label(&process_label, process.as_deref());
            }
            break;
        }
        self.apply_tab_filter(self.tab_search_entry.text().as_str());
        // New global context/tooltips share the existing title-privacy gate.
        // Refresh synchronously when privacy changes, before another frame.
        self.refresh_bottom_bar();
        self.window.notify("title");
    }
}

fn has_command_modifier(modifiers: ModifierType) -> bool {
    let command_modifiers = ModifierType::CONTROL_MASK
        | ModifierType::SHIFT_MASK
        | ModifierType::ALT_MASK
        | ModifierType::SUPER_MASK
        | ModifierType::HYPER_MASK
        | ModifierType::META_MASK;
    modifiers.intersects(command_modifiers)
}

fn is_plain_tab_activation_key(keyval: Key, modifiers: ModifierType) -> bool {
    !has_command_modifier(modifiers) && matches!(keyval, Key::Return | Key::KP_Enter | Key::space)
}

impl UiState {
    /// Refresh every tab's foreground-process badge from the single window
    /// heartbeat. Older code installed one permanent timer per tab, multiplying
    /// idle wakeups as a workspace grew.
    pub(super) fn refresh_tab_process_indicators_with(
        &self,
        foreground: &mut dyn FnMut(&PaneLeaf) -> Option<String>,
    ) {
        // Index Notebook pages once. Looking each button up with a fresh
        // linear page scan made this heartbeat quadratic in the tab count.
        let pages: HashMap<String, gtk4::Widget> = (0..self.notebook.n_pages())
            .filter_map(|index| self.notebook.nth_page(Some(index)))
            .map(|page| (page.widget_name().to_string(), page))
            .collect();
        let mut child = self.tab_strip.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            let Ok(button) = widget.downcast::<ToggleButton>() else {
                continue;
            };
            let Some(label) = tab_process_label(&button) else {
                continue;
            };
            let page = pages.get(button.widget_name().as_str());
            let private = page
                .and_then(tab_private_title_cell)
                .is_some_and(|flag| flag.get());
            let process = page
                .filter(|_| !private)
                .and_then(|page| tab_foreground_process(page, foreground));
            update_tab_process_label(&label, process.as_deref());
        }
    }

    pub(super) fn activate_tab_named(&self, name: &str) {
        self.clear_tab_selection();
        for index in 0..self.notebook.n_pages() {
            if self
                .notebook
                .nth_page(Some(index))
                .is_some_and(|page| page.widget_name().as_str() == name)
            {
                self.activate_terminal_tab(index);
                break;
            }
        }
    }

    /// Explicit tab navigation also works when this page is already selected
    /// in the hidden Notebook under another workspace.
    pub(super) fn activate_terminal_tab(&self, index: u32) {
        if self.notebook.current_page() != Some(index) {
            self.notebook.set_current_page(Some(index));
        } else if !self.terminal_workspace_visible() {
            if let Some(page) = self.notebook.nth_page(Some(index)) {
                self.show_terminal_workspace();
                if self.search_bar.is_search_mode() {
                    self.search_apply_in_page(&page);
                    self.search_entry.grab_focus();
                } else {
                    self.focus_terminal_in_page(&page);
                }
                self.clear_tab_indicators(page.widget_name().as_str());
            }
        }
        self.sync_tab_strip_active(Some(index));
        self.remember_current_tab();
    }

    fn make_tab_strip_button_keyboard_accessible(
        &self,
        button: &ToggleButton,
        label: &Label,
        page_name: &str,
    ) {
        // Mouse selection should keep terminal focus, while keyboard traversal
        // must still be able to reach and activate every visible tab.
        button.set_focus_on_click(false);
        button.set_focusable(true);
        super::tab_strip::install_tab_reveal_on_map(button);
        button.update_relation(&[gtk4::accessible::Relation::LabelledBy(
            &[label.upcast_ref()],
        )]);
        crate::jvide_tab::TabTitle::bind_status(button, label, label);

        let keys = EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ui = self.clone();
        let page_name = page_name.to_string();
        keys.connect_key_pressed(move |controller, keyval, keycode, modifiers| {
            if is_plain_tab_activation_key(keyval, modifiers) {
                // Activation moves focus to the PTY on press. Keep repeats
                // of the activating key out of that terminal until release.
                if keyval == Key::space {
                    crate::enter_ownership::claim_shortcut(keycode);
                } else {
                    crate::enter_ownership::claim_pressed();
                }
                // Reselecting the current page emits no switch-page signal.
                // Only hand off focus if activation left it on this button.
                let current = ui
                    .notebook
                    .current_page()
                    .and_then(|index| ui.notebook.nth_page(Some(index)))
                    .filter(|page| page.widget_name() == page_name);
                ui.activate_tab_named(&page_name);
                if let Some(page) = current.filter(|page| {
                    page.is_mapped() && controller.widget().is_some_and(|button| button.has_focus())
                }) {
                    if ui.search_bar.is_search_mode() {
                        ui.search_entry.grab_focus();
                    } else {
                        ui.focus_terminal_in_page(&page);
                    }
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        button.add_controller(keys);
    }

    fn retitle_tab_from_active_leaf(&self, tab_num: u32) {
        let name = format!("tab-{tab_num}");
        let Some(page) = notebook_page_named(&self.notebook, &name) else {
            return;
        };
        if let Some(leaf) = PaneNode::from_widget(&page).and_then(|node| node.active_leaf()) {
            self.show_active_leaf_title(&page, tab_num, &leaf);
        }
    }

    fn show_active_leaf_title(&self, page: &gtk4::Widget, tab_num: u32, leaf: &PaneLeaf) {
        if tab_custom_title_cell(page).is_some_and(|flag| flag.get()) {
            return;
        }
        let Some(label) = self
            .notebook
            .tab_label(page)
            .and_then(|header| header.first_child())
            .and_downcast::<Label>()
        else {
            return;
        };
        let reported = leaf.window_title().unwrap_or_default();
        let mut title = pane_tab_title(&reported, "");
        if title.is_empty() {
            let cwd = self.pane_working_directory(leaf);
            title = jterm_core::title_bar::tab_label(
                "",
                &default_tab_title(tab_num + 1, cwd.as_deref()),
            );
        }
        if label.text() != title {
            label.set_text(&title);
            self.set_tab_strip_label(tab_num, &title);
        }
    }

    pub(crate) fn restore_zoom_before_close(&self, target: &gtk4::Widget) {
        let state = {
            let mut slot = self.zoom_state.borrow_mut();
            let belongs_to_zoom = slot.as_ref().is_some_and(|state| {
                widget_is_within(target, &state.swap.zoomed_page)
                    || widget_is_within(target, &state.swap.original_page)
            });
            if belongs_to_zoom {
                slot.take()
            } else {
                None
            }
        };
        if let Some(state) = state {
            let root = self.window.upcast_ref::<gtk4::Root>();
            let focus = root.focus();
            self.while_closing_terminal(|| {
                restore_zoomed_leaf_preserving_selection(&self.notebook, &state.swap)
            });
            self.restore_focus_after_close(focus.as_ref());
            self.sync_tab_strip_active(None);
            self.refresh_pane_headers();
        }
    }

    fn while_closing_terminal<T>(&self, edit: impl FnOnce() -> T) -> T {
        let previous = self.terminal_close_in_progress.replace(true);
        let result = edit();
        self.terminal_close_in_progress.set(previous);
        result
    }

    fn restore_focus_after_close(&self, focus: Option<&gtk4::Widget>) -> bool {
        if !restore_surviving_focus(self.window.upcast_ref(), focus) {
            return false;
        }
        // Notebook page replacement can queue terminal focus even after GTK
        // returns to the same page. The surviving focus owns the keyboard.
        self.invalidate_tab_focus_requests();
        true
    }

    /// Resolve a descendant/controller widget to the actual Notebook page.
    /// Split-tab close buttons retain the original leaf handle, while the page
    /// itself becomes a `Paned`, so process scans and removal must start here.
    fn notebook_page_for_widget(&self, widget: &gtk4::Widget) -> Option<gtk4::Widget> {
        let mut candidate = Some(widget.clone());
        while let Some(current) = candidate {
            if self.notebook.page_num(&current).is_some() {
                return Some(current);
            }
            candidate = current.parent();
        }

        let target_name = widget.widget_name();
        if !target_name.is_empty() {
            for page in 0..self.notebook.n_pages() {
                let candidate = self.notebook.nth_page(Some(page))?;
                if candidate.widget_name() == target_name {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub(super) fn running_processes_for_page(&self, widget: &gtk4::Widget) -> Vec<String> {
        let zoom = self.zoom_state.borrow();
        let swap = zoom.as_ref().map(|state| &state.swap);
        #[cfg(forge_shared_terminal)]
        if swap.is_none_or(|swap| &swap.zoomed_page != widget) {
            if let Some(session) = super::shared_terminal::SharedTerminal::from_page(widget) {
                return session.close_blocker().into_iter().collect();
            }
        }
        if let Some(node) = PaneNode::from_notebook_page(widget, swap) {
            return node
                .leaves()
                .into_iter()
                .enumerate()
                .filter_map(|(index, leaf)| {
                    leaf.close_blocker()
                        .map(|process| format!("Pane {}: {process}", index + 1))
                })
                .collect();
        }

        // Compatibility fallback for a page created before typed PaneLeaf
        // attachment was introduced. New pages always take the branch above.
        #[cfg(any(test, forge_legacy_renderer))]
        {
            let mut terminals = Vec::new();
            collect_terminals(widget, &mut terminals);
            terminals
                .into_iter()
                .enumerate()
                .filter_map(|(index, terminal)| {
                    crate::gtk_process::vte_blocker(
                        &terminal,
                        crate::state::get_foreground_process_name(&terminal),
                    )
                    .map(|process| format!("Pane {}: {process}", index + 1))
                })
                .collect()
        }
        #[cfg(not(any(test, forge_legacy_renderer)))]
        {
            Vec::new()
        }
    }

    /// Summarise every foreground non-shell process in the window. This is
    /// intentionally independent of session-restorability: editors, pagers and
    /// arbitrary commands all deserve a close confirmation even when they
    /// cannot be replayed on startup.
    pub(crate) fn running_process_summary_for_notebook(&self) -> Option<String> {
        let notebook = &self.notebook;
        let mut running = Vec::new();
        for page in 0..notebook.n_pages() {
            let Some(widget) = notebook.nth_page(Some(page)) else {
                continue;
            };
            let tab_name =
                tab_display_title(notebook, &widget).unwrap_or_else(|| format!("Tab {}", page + 1));
            for process in self.running_processes_for_page(&widget) {
                running.push(format!("{tab_name} — {process}"));
            }
        }

        const MAX_SHOWN: usize = 8;
        let hidden = running.len().saturating_sub(MAX_SHOWN);
        running.truncate(MAX_SHOWN);
        if hidden > 0 {
            running.push(format!("…and {hidden} more"));
        }
        (!running.is_empty()).then(|| running.join("\n"))
    }

    pub(crate) fn remove_tab_by_widget(&self, widget: &gtk4::Widget) {
        let page_widget = self
            .notebook_page_for_widget(widget)
            .unwrap_or_else(|| widget.clone());
        let running = self.running_processes_for_page(&page_widget);
        if !running.is_empty() {
            let process_info = running.join("\n");
            let ui_state = self.clone();
            glib::MainContext::default().spawn_local(async move {
                if Self::confirm_close_tab_with_process(&ui_state.window, &process_info).await {
                    ui_state.remove_tab_by_widget_internal(&page_widget);
                }
            });
            return;
        }

        self.remove_tab_by_widget_internal(&page_widget);
    }

    /// Handle a terminal exiting: collapse its split or close the whole tab.
    pub(crate) fn handle_terminal_exited(&self, term_widget: &gtk4::Widget) {
        self.handle_terminal_exited_with_code(term_widget, None);
    }

    pub(super) fn show_pty_exit_tail(&self, tail: jterm_core::exit_status::ExitTail) {
        if let Some(notice) = tail.notice() {
            self.task_toast(notice);
        }
    }

    /// Exit handling with the observed child status when the caller has one.
    ///
    /// A task terminal's exit is authoritative task evidence; the task model
    /// consumes it before the pane collapses. A call without a code (structural
    /// close paths) is the close half of ember's exit/closed split instead.
    pub(crate) fn handle_terminal_exited_with_code(
        &self,
        term_widget: &gtk4::Widget,
        exit_code: Option<i32>,
    ) {
        if exit_code.is_none() && crate::vim9_ide::request_embedded_close(term_widget) {
            return;
        }
        let leaf_root = pane_leaf_root_of(term_widget).unwrap_or_else(|| term_widget.clone());
        if !self.owns_terminal_close_target(&leaf_root) {
            return;
        }
        self.forget_agent_session_tab(&leaf_root);
        if let Some(leaf) = PaneLeaf::from_widget(&leaf_root) {
            if leaf.task_role().is_some() {
                match exit_code {
                    Some(code) => {
                        self.note_task_terminal_exited(&leaf, code);
                    }
                    None => {
                        self.note_task_terminal_closed(&leaf);
                    }
                }
            }
        }
        if self.quit_draining.get() {
            return;
        }

        // A zoom swap temporarily removes the sibling tree from the Notebook.
        // Restore it before collapsing the exited leaf; merely dropping the
        // swap would lose the still-running sibling and its PTY.
        self.restore_zoom_before_close(&leaf_root);
        let root = self.window.upcast_ref::<gtk4::Root>();
        let focus = root.focus();
        let target_was_active = self
            .notebook_page_for_widget(&leaf_root)
            .is_some_and(|page| {
                self.notebook
                    .current_page()
                    .and_then(|index| self.notebook.nth_page(Some(index)))
                    == Some(page)
            });

        if let Some(sibling) =
            self.while_closing_terminal(|| detach_leaf_and_promote(&self.notebook, &leaf_root))
        {
            let _detached = PaneLeaf::detach_from(&leaf_root);
            if !self.restore_focus_after_close(focus.as_ref())
                && target_was_active
                && self.terminal_workspace_visible()
            {
                if let Some(node) = PaneNode::from_widget(&sibling) {
                    node.grab_focus();
                }
            }
        } else {
            self.remove_tab_by_widget(&leaf_root);
        }
    }

    pub(crate) fn remove_current_tab(&self) {
        if let Some(page_num) = self.notebook.current_page() {
            if let Some(widget) = self.notebook.nth_page(Some(page_num)) {
                self.remove_tab_by_widget(&widget);
            }
        }
    }

    pub(crate) fn remove_tab_by_widget_internal(&self, widget: &gtk4::Widget) {
        let root = self.window.upcast_ref::<gtk4::Root>();
        let focus = root.focus();
        // A close confirmation yields to the UI. The same target may have
        // been zoomed again while it was open; include its retained siblings
        // at commit time, before resolving the current Notebook page.
        self.restore_zoom_before_close(widget);
        let widget = self
            .notebook_page_for_widget(widget)
            .unwrap_or_else(|| widget.clone());
        let target_was_active = self
            .notebook
            .current_page()
            .and_then(|index| self.notebook.nth_page(Some(index)))
            == Some(widget.clone());
        let pane_leaves = PaneNode::from_widget(&widget)
            .map(|node| node.leaves())
            .unwrap_or_default();
        // Closing a task-terminal tab without a process-exit signal is the
        // close half of ember's exit/closed split: the task model records the
        // terminal as closed (a running validation becomes Cancelled, never
        // silently Passed) before the leaves are torn down.
        for leaf in &pane_leaves {
            self.forget_agent_session_tab(&leaf.root_widget());
            if leaf.task_role().is_some() {
                self.note_task_terminal_closed(leaf);
            }
        }
        // Kill shell processes and remove the strip button for the current page
        #[cfg(not(any(test, forge_legacy_renderer)))]
        kill_widget_child_processes(&widget);
        #[cfg(any(test, forge_legacy_renderer))]
        if !kill_widget_child_processes(&widget) {
            let mut terms = Vec::new();
            collect_terminals(&widget, &mut terms);
            for term in &terms {
                kill_terminal_child(term);
            }
        }
        self.remove_strip_button_for(&widget);

        // Drop per-tab bookkeeping keyed by tab_num parsed from the widget name.
        if let Some(tab_num) = widget
            .widget_name()
            .strip_prefix("tab-")
            .and_then(|s| s.parse::<u32>().ok())
        {
            self.session_ids.borrow_mut().remove(&tab_num);
            self.tab_connections.borrow_mut().remove(&tab_num);
        }

        if let Some(page_num) = self.notebook.page_num(&widget) {
            self.while_closing_terminal(|| self.notebook.remove_page(Some(page_num)));
        }
        for leaf in pane_leaves {
            let _detached = PaneLeaf::detach_from(&leaf.root_widget());
        }

        if self.notebook.n_pages() == 0 && self.terminal_workspace_visible() {
            // Route the last-tab path through the window close handler so it
            // synchronously publishes an empty snapshot before the process
            // quits. Direct destroy could race the deferred page-removed save
            // and resurrect a previously closed workspace on next launch.
            self.window.close();
        } else {
            self.sync_tab_strip_active(None);
            self.sync_tab_bar_visibility();
            if !self.restore_focus_after_close(focus.as_ref())
                && target_was_active
                && self.terminal_workspace_visible()
            {
                self.focus_current_terminal();
            }
        }
    }

    fn owns_terminal_close_target(&self, target: &gtk4::Widget) -> bool {
        let zoom = self.zoom_state.borrow();
        let retained = zoom
            .as_ref()
            .map(|state| (&state.swap.original_page, &state.swap.zoomed_page));
        terminal_target_is_attached(&self.notebook, retained, target)
    }

    fn commit_explicit_pane_close(&self, leaf: &PaneLeaf) {
        let target = leaf.root_widget();
        if !self.owns_terminal_close_target(&target) {
            return;
        }
        leaf.kill();
        // Prepared PTY stop cancels its reader rather than manufacturing an
        // exit status. User-confirmed close therefore commits the existing
        // structural close path itself, independently of a later callback.
        if self.owns_terminal_close_target(&target) {
            self.handle_terminal_exited(&target);
        }
    }

    pub(crate) fn close_focused_pane_or_tab(&self) {
        let Some(page_num) = self.notebook.current_page() else {
            return;
        };
        let Some(page_widget) = self.notebook.nth_page(Some(page_num)) else {
            return;
        };
        // A zoom swap displays one leaf but retains its split for close.
        let leaf = PaneNode::from_widget(&page_widget).and_then(|node| node.active_leaf());
        let target = leaf.as_ref().map_or(page_widget, PaneLeaf::root_widget);
        if crate::vim9_ide::request_embedded_close(&target) {
            return;
        }
        if let Some(leaf) = leaf {
            let leaf_root = leaf.root_widget();
            let in_split = leaf_root
                .parent()
                .is_some_and(|parent| parent.is::<gtk4::Paned>())
                || self
                    .zoom_state
                    .borrow()
                    .as_ref()
                    .is_some_and(|state| state.swap.zoomed_page == leaf_root);
            if in_split {
                let pending_remote = leaf.is_remote()
                    && tab_num_for_widget(&leaf_root).is_some_and(|tab_num| {
                        self.tab_connections
                            .borrow()
                            .get(&tab_num)
                            .is_some_and(|connection| connection.status == ConnStatus::Disconnected)
                    });
                if pending_remote {
                    if let Some(tab_num) = tab_num_for_widget(&leaf_root) {
                        self.tab_connections.borrow_mut().remove(&tab_num);
                        self.clear_tab_conn_status(tab_num);
                    }
                    // This child already emitted `exited`; killing it again
                    // cannot drive the structural collapse callback.
                    self.handle_terminal_exited(&leaf_root);
                    if let Some(tab_num) = tab_num_for_widget(&leaf_root) {
                        self.retitle_tab_from_active_leaf(tab_num);
                    }
                    return;
                }
                if let Some(process) = leaf.close_blocker() {
                    let ui_state = self.clone();
                    glib::MainContext::default().spawn_local(async move {
                        if Self::confirm_close_with_processes(
                            &ui_state.window,
                            "Close pane with running process?",
                            "Close Pane",
                            &process,
                        )
                        .await
                        {
                            // The process may have exited and collapsed this
                            // leaf while the confirmation was open. Never use
                            // its now-stale PID after it left the pane tree.
                            ui_state.commit_explicit_pane_close(&leaf);
                        }
                    });
                } else {
                    self.commit_explicit_pane_close(&leaf);
                }
                return;
            }
        }
        self.remove_tab_by_widget(&target);
    }

    pub(crate) fn duplicate_current_tab(&self) {
        if let Some(page) = self
            .notebook
            .current_page()
            .and_then(|index| self.notebook.nth_page(Some(index)))
        {
            self.duplicate_tab(&page);
        }
    }

    fn duplicate_tab(&self, page: &gtk4::Widget) {
        let launch =
            duplicate_tab_launch(&self.notebook, page, &self.config.borrow().terminal_mode);
        if let Some(launch) = launch {
            self.add_tab_with_argv(launch);
        }
    }

    /// Add an existing typed pane leaf as a new tab.
    pub(crate) fn add_pane_leaf_as_new_tab(
        &self,
        leaf: PaneLeaf,
        working_directory: Option<String>,
    ) {
        let tab_num = self.tab_counter.get();
        self.tab_counter.set(tab_num + 1);
        let page_widget = leaf.root_widget();

        // Remote reconnect/session callbacks resolve the tab number from this
        // leaf's current widget identity. Move their connection record at the
        // same time as the widget so reconnect remains attached to the pane.
        let old_tab_num = tab_num_for_widget(&page_widget);
        let moved_connection = if leaf.is_remote() {
            old_tab_num.and_then(|old| self.tab_connections.borrow_mut().remove(&old))
        } else {
            None
        };
        if let Some(old) = old_tab_num.filter(|_| moved_connection.is_some()) {
            self.clear_tab_conn_status(old);
        }
        let moved_connection_status = moved_connection.as_ref().map(|conn| conn.status);
        if let Some(connection) = moved_connection {
            self.tab_connections
                .borrow_mut()
                .insert(tab_num, connection);
        }

        // Moving a pane must not silently change the shell/session identity that
        // was attached to the live PTY. The tab-number map is only an index for
        // top-level compatibility; the leaf remains the source of truth.
        let sid = leaf.session_id().unwrap_or_else(generate_session_id);
        leaf.set_session_id(&sid);
        self.session_ids.borrow_mut().insert(tab_num, sid);
        let tab_name = self
            .tab_connections
            .borrow()
            .get(&tab_num)
            .map(|connection| connection.host.name.clone())
            .unwrap_or_else(|| default_tab_title(tab_num + 1, working_directory.as_deref()));
        let tab_name = jterm_core::review_input::safe_inline_display(&tab_name, 512);
        let pinned = unsafe {
            page_widget
                .data::<bool>("pinned")
                .is_some_and(|value| *value.as_ref())
        };
        let private_title =
            tab_private_title_cell(&page_widget).unwrap_or_else(|| Rc::new(Cell::new(false)));
        attach_tab_private_title_cell(&page_widget, private_title.clone());
        let tab_widget_name = format!("tab-{tab_num}");
        page_widget.set_widget_name(&tab_widget_name);

        // Build the same shaped Notebook header as ordinary tabs so title
        // extraction/session save and the header close affordance keep working.
        let label = Label::new(Some(&tab_name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_width_chars(24);
        label.set_max_width_chars(64);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let close_button = gtk4::Button::from_icon_name("window-close-symbolic");
        close_button.set_focus_on_click(false);
        close_button.set_focusable(true);
        close_button.set_has_frame(false);
        close_button.add_css_class("flat");
        close_button.set_tooltip_text(Some("Close tab"));
        close_button.update_property(&[gtk4::accessible::Property::Label("Close tab")]);
        let tab_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        tab_box.append(&label);
        tab_box.append(&close_button);

        let desired_page = self.new_tab_slot(pinned);
        let page_num = self
            .notebook
            .insert_page(&page_widget, Some(&tab_box), Some(desired_page));
        self.notebook.set_tab_reorderable(&page_widget, true);

        let ui_for_header_close = self.clone();
        let page_name_for_header_close = tab_widget_name.clone();
        close_button.connect_clicked(move |_| {
            if let Some(page) =
                notebook_page_named(&ui_for_header_close.notebook, &page_name_for_header_close)
            {
                ui_for_header_close.remove_tab_by_widget(&page);
            }
        });

        let custom_title = Rc::new(Cell::new(leaf.is_remote()));
        // Full strip shape: title/process/pin/close children are deliberately the
        // same as a freshly spawned tab, so helpers and CSS do not special-case
        // pane-move tabs.
        let strip_label = Label::new(Some(if private_title.get() {
            "Private"
        } else {
            &tab_name
        }));
        strip_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        strip_label.set_hexpand(true);
        strip_label.set_xalign(0.0);
        let process_label = Label::new(None);
        process_label.add_css_class("tab-process-indicator");
        process_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        process_label.set_max_width_chars(15);
        process_label.set_visible(false);
        let pin_icon = gtk4::Image::from_icon_name("bookmark-symbolic");
        pin_icon.add_css_class("tab-pin-icon");
        pin_icon.set_visible(pinned);
        let close_icon = gtk4::Image::from_icon_name("window-close-symbolic");
        close_icon.add_css_class("tab-strip-close");
        close_icon.set_opacity(0.0);
        let conn_dot = Label::new(Some("\u{25CF}"));
        conn_dot.add_css_class("tab-conn-dot");
        conn_dot.set_visible(false);
        let strip_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        strip_box.append(&conn_dot);
        let strip_title = crate::jvide_tab::TabTitle::new(&strip_label, &custom_title);
        strip_box.append(&strip_title);
        strip_box.append(&process_label);
        strip_box.append(&pin_icon);
        strip_box.append(&close_icon);

        let button = ToggleButton::new();
        button.set_child(Some(&strip_box));
        button.add_css_class("flat");
        button.add_css_class("tab-strip-btn");
        if pinned {
            button.add_css_class("tab-pinned");
        }
        button.set_hexpand(true);
        button.set_widget_name(&tab_widget_name);
        self.make_tab_strip_button_keyboard_accessible(&button, &strip_label, &tab_widget_name);
        unsafe {
            button.set_data::<Label>("tab-title-label", strip_label.clone());
            button.set_data::<bool>("pinned", pinned);
        }
        attach_tab_process_label(&button, &process_label);
        self.track_tab_title_for_filter(&button, &strip_label);

        let hover = gtk4::EventControllerMotion::new();
        let close_for_enter = close_icon.clone();
        hover.connect_enter(move |_, _, _| close_for_enter.set_opacity(1.0));
        let close_for_leave = close_icon.clone();
        hover.connect_leave(move |_| close_for_leave.set_opacity(0.0));
        button.add_controller(hover);

        // Header and strip rename remain in lockstep.
        // Remote tabs intentionally keep their host label instead of allowing
        // OSC title/cwd updates to replace it, matching ordinary remote tabs.
        attach_tab_custom_title_cell(&page_widget, custom_title.clone());
        // A pane may be detached more than once. Each binding is scoped to the
        // tab identity assigned by this move, so older callbacks become inert
        // instead of updating a sibling tab's chrome.
        match &leaf {
            PaneLeaf::Block(view) => {
                let identity = page_widget.downgrade();
                let expected_name = tab_widget_name.clone();
                let header = label.clone();
                let strip = strip_label.clone();
                let custom = custom_title.clone();
                let ui_for_bar = UiState::clone(self);
                let view_for_pwd = Rc::downgrade(view);
                view.connect_cwd_changed(move |dir| {
                    // The bottom bar follows the focused pane's cwd; repaint
                    // before the tab-title guards, which do not apply to it.
                    ui_for_bar.refresh_bottom_bar();
                    let Some(identity) = identity.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name || custom.get() {
                        return;
                    }
                    let reported = view_for_pwd
                        .upgrade()
                        .and_then(|view| view.window_title())
                        .unwrap_or_default();
                    let title =
                        pane_tab_title(&reported, &default_tab_title(tab_num + 1, Some(dir)));
                    header.set_text(&title);
                    if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                        strip.set_text(&title);
                    }
                });
                let identity = page_widget.downgrade();
                let expected_name = tab_widget_name.clone();
                let header = label.clone();
                let strip = strip_label.clone();
                let custom = custom_title.clone();
                let view_for_default = Rc::downgrade(view);
                view.connect_title_changed(move |title| {
                    let Some(identity) = identity.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name {
                        return;
                    }
                    // An empty title hands the label back to the cwd default.
                    let default = match view_for_default.upgrade() {
                        Some(view) if jterm_core::title_bar::tab_label(title, "").is_empty() => {
                            let cwd = jterm_core::review_input::safe_inline_display(
                                &view.cwd(),
                                4 * 1024,
                            );
                            default_tab_title(tab_num + 1, Some(&cwd))
                        }
                        _ => String::new(),
                    };
                    let Some(title) = tab_label_for_osc_title(title, &default, custom.get()) else {
                        return;
                    };
                    header.set_text(&title);
                    if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                        strip.set_text(&title);
                    }
                });
            }
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            PaneLeaf::Vte(view) => {
                let identity = page_widget.downgrade();
                let expected_name = tab_widget_name.clone();
                let header = label.clone();
                let strip = strip_label.clone();
                let custom = custom_title.clone();
                let ui_for_bar = UiState::clone(self);
                let terminal_for_pwd = view.vte().downgrade();
                view.connect_cwd_changed(move |dir| {
                    ui_for_bar.refresh_bottom_bar();
                    let Some(identity) = identity.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name || custom.get() {
                        return;
                    }
                    let reported = terminal_for_pwd
                        .upgrade()
                        .and_then(|terminal| terminal.window_title())
                        .unwrap_or_default();
                    let title =
                        pane_tab_title(&reported, &default_tab_title(tab_num + 1, Some(dir)));
                    header.set_text(&title);
                    if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                        strip.set_text(&title);
                    }
                });
                let identity = page_widget.downgrade();
                let expected_name = tab_widget_name.clone();
                let header = label.clone();
                let strip = strip_label.clone();
                let custom = custom_title.clone();
                let terminal = view.vte().downgrade();
                view.connect_title_changed(move |title| {
                    let Some(identity) = identity.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name {
                        return;
                    }
                    // An empty title hands the label back to the cwd default.
                    let default = if jterm_core::title_bar::tab_label(title, "").is_empty() {
                        default_tab_title(tab_num + 1, vte_live_cwd(&terminal).as_deref())
                    } else {
                        String::new()
                    };
                    let Some(title) = tab_label_for_osc_title(title, &default, custom.get()) else {
                        return;
                    };
                    header.set_text(&title);
                    if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                        strip.set_text(&title);
                    }
                });
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            PaneLeaf::Shared(_) => {}
        }

        let ui_for_select = self.clone();
        let name_for_select = tab_widget_name.clone();
        let notebook_for_select = self.notebook.clone();
        let select = GestureClick::new();
        select.set_button(GDK_BUTTON_PRIMARY as u32);
        select.set_propagation_phase(gtk4::PropagationPhase::Capture);
        self.bind_tab_rename(&select, &label, &strip_label, &custom_title, &private_title);
        select.connect_pressed(move |gesture, presses, _, _| {
            if presses != 1 {
                return;
            }
            let modifiers = gesture.current_event_state();
            if modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                ui_for_select.toggle_tab_selection(&name_for_select);
                return;
            }
            if modifiers.contains(gtk4::gdk::ModifierType::SHIFT_MASK) {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                let selected = ui_for_select.selected_tabs.borrow();
                let from_name = selected.last().cloned().or_else(|| {
                    notebook_for_select
                        .current_page()
                        .and_then(|page| notebook_for_select.nth_page(Some(page)))
                        .map(|page| page.widget_name().to_string())
                });
                drop(selected);
                ui_for_select.select_tab_range(
                    from_name.as_deref().unwrap_or(&name_for_select),
                    &name_for_select,
                );
            }
        });
        let ui_for_release = self.clone();
        let name_for_release = tab_widget_name.clone();
        select.connect_released(move |gesture, presses, _, _| {
            if presses != 1 {
                return;
            }
            let modifiers = gesture.current_event_state();
            if modifiers.intersects(
                gtk4::gdk::ModifierType::CONTROL_MASK | gtk4::gdk::ModifierType::SHIFT_MASK,
            ) {
                return;
            }
            ui_for_release.activate_tab_named(&name_for_release);
        });
        button.add_controller(select);

        let ui_for_click_repair = self.clone();
        button.connect_clicked(move |_| {
            let ui = ui_for_click_repair.clone();
            glib::idle_add_local_once(move || ui.sync_tab_strip_active(None));
        });

        let close = GestureClick::new();
        close.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ui_for_close = self.clone();
        let page_name_for_close = tab_widget_name.clone();
        let button_for_close = button.clone();
        let icon_for_close = close_icon.clone();
        close.connect_pressed(move |gesture, _, x, y| {
            let point = gtk4::graphene::Point::new(x as f32, y as f32);
            if let Some(mapped) = button_for_close
                .upcast_ref::<gtk4::Widget>()
                .compute_point(icon_for_close.upcast_ref::<gtk4::Widget>(), &point)
            {
                let icon = icon_for_close.upcast_ref::<gtk4::Widget>();
                if mapped.x() >= 0.0
                    && mapped.y() >= 0.0
                    && mapped.x() <= icon.width() as f32
                    && mapped.y() <= icon.height() as f32
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    if let Some(page) =
                        notebook_page_named(&ui_for_close.notebook, &page_name_for_close)
                    {
                        ui_for_close.remove_tab_by_widget(&page);
                    }
                }
            }
        });
        button.add_controller(close);

        // Tooltips are queried on demand; the visible process badge is updated
        // by the window's single status heartbeat.
        button.set_has_tooltip(true);
        let notebook_for_tooltip = self.notebook.clone();
        let page_name_for_tooltip = tab_widget_name.clone();
        let private_for_tooltip = private_title.clone();
        button.connect_query_tooltip(move |button, _, _, _, tooltip| {
            if private_for_tooltip.get() {
                tooltip.set_text(Some("Private tab · title details hidden"));
                return true;
            }
            let mut parts = Vec::new();
            if let Some(leaf) = notebook_page_named(&notebook_for_tooltip, &page_name_for_tooltip)
                .and_then(|page| PaneNode::from_widget(&page))
                .and_then(|node| node.active_leaf())
            {
                if let Some(cwd) = leaf.working_directory() {
                    let cwd = jterm_core::review_input::safe_inline_display(&cwd, 4 * 1024);
                    parts.push(format!("Dir: {cwd}"));
                }
                if let Some(process) = leaf.foreground_process_name() {
                    parts.push(format!("Process: {process}"));
                }
            }
            if button.has_css_class("tab-pinned") {
                parts.push("Status: pinned".to_string());
            }
            if parts.is_empty() {
                false
            } else {
                tooltip.set_text(Some(&parts.join("\n")));
                true
            }
        });

        // A compact context menu still exposes the stateful operations whose
        // backing data is consumed by session save.
        let context = GestureClick::new();
        context.set_button(3);
        let ui_for_context = self.clone();
        let button_for_context = button.clone();
        let page_name_for_context = tab_widget_name.clone();
        let pin_for_context = pin_icon.clone();
        let label_for_context = label.clone();
        let strip_for_context = strip_label.clone();
        let custom_for_context = custom_title.clone();
        let private_for_context = private_title.clone();
        context.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let popover = gtk4::Popover::new();
            popover.add_css_class("forge-popup");
            popover.add_css_class("terminal-context-menu");
            popover.set_parent(&button_for_context);
            popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.set_has_arrow(false);
            let menu = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

            let rename = gtk4::Button::with_label("Rename");
            rename.set_has_frame(false);
            rename.add_css_class("flat");
            let popover_for_rename = popover.clone();
            let window = ui_for_context.window.clone();
            let label = label_for_context.clone();
            let strip = strip_for_context.clone();
            let custom = custom_for_context.clone();
            let private = private_for_context.clone();
            rename.connect_clicked(move |_| {
                popover_for_rename.popdown();
                show_rename_dialog_with_strip(
                    &window,
                    &label,
                    &strip,
                    custom.clone(),
                    private.clone(),
                );
            });
            menu.append(&rename);

            let privacy = gtk4::Button::with_label(if private_for_context.get() {
                "Show Title Details"
            } else {
                "Hide Title Details"
            });
            privacy.set_has_frame(false);
            privacy.add_css_class("flat");
            let popover_for_privacy = popover.clone();
            let ui = ui_for_context.clone();
            let page_name = page_name_for_context.clone();
            let private = private_for_context.clone();
            privacy.connect_clicked(move |_| {
                popover_for_privacy.popdown();
                let value = !private.get();
                if let Some(page) = notebook_page_named(&ui.notebook, &page_name) {
                    ui.set_tab_title_privacy(&page, value);
                }
            });
            menu.append(&privacy);

            let pin = gtk4::Button::with_label("Pin Tab");
            pin.set_has_frame(false);
            pin.add_css_class("flat");
            let popover_for_pin = popover.clone();
            let button = button_for_context.clone();
            let ui = ui_for_context.clone();
            let page_name = page_name_for_context.clone();
            let icon = pin_for_context.clone();
            pin.connect_clicked(move |_| {
                popover_for_pin.popdown();
                let pinned = !button.has_css_class("tab-pinned");
                if pinned {
                    button.add_css_class("tab-pinned");
                } else {
                    button.remove_css_class("tab-pinned");
                }
                icon.set_visible(pinned);
                unsafe {
                    button.set_data::<bool>("pinned", pinned);
                }
                if let Some(page) = notebook_page_named(&ui.notebook, &page_name) {
                    UiState::set_tab_page_pinned(&page, pinned);
                    ui.reorder_pinned_first();
                }
            });
            menu.append(&pin);

            let close = gtk4::Button::with_label("Close");
            close.set_has_frame(false);
            close.add_css_class("flat");
            let popover_for_close = popover.clone();
            let ui = ui_for_context.clone();
            let page_name = page_name_for_context.clone();
            close.connect_clicked(move |_| {
                popover_for_close.popdown();
                if let Some(page) = notebook_page_named(&ui.notebook, &page_name) {
                    ui.remove_tab_by_widget(&page);
                }
            });
            menu.append(&close);
            crate::block_view::history_archive::append_menu_items(
                &menu,
                &popover,
                &ui_for_context.window,
                &ui_for_context.config.borrow(),
            );
            popover.set_child(Some(&crate::context_menu::scrolled_content(
                &menu,
                &button_for_context,
            )));
            popover.connect_closed(|popover| popover.unparent());
            popover.popup();
        });
        button.add_controller(context);
        self.install_tab_drag_drop(&button);
        self.install_tab_width_resize(&button);

        // Match the strip index to the Notebook insertion index.
        let mut sibling = self.tab_strip.first_child();
        for _ in 0..page_num {
            sibling = sibling.and_then(|child| child.next_sibling());
        }
        if let Some(sibling) = sibling {
            button.insert_before(&self.tab_strip, Some(&sibling));
        } else {
            self.tab_strip.append(&button);
        }
        if let Some(status) = moved_connection_status {
            self.set_tab_conn_status(tab_num, status);
        }
        self.apply_strip_btn_placement(&button);
        self.apply_tab_filter(self.tab_search_entry.text().as_str());
        self.notebook.set_current_page(Some(page_num));
        self.sync_tab_strip_active(Some(page_num));
        self.sync_tab_bar_visibility();
        leaf.grab_focus();
    }

    #[cfg(target_os = "linux")]
    fn shareable_pane(&self, page_name: &str) -> Option<String> {
        let page = notebook_page_named(&self.notebook, page_name)?;
        let leaf = PaneNode::from_widget(&page)?.active_leaf()?;
        if leaf.is_remote() || tab_private_title_cell(&page).is_some_and(|flag| flag.get()) {
            return None;
        }
        #[cfg(forge_shared_terminal)]
        if let PaneLeaf::Shared(view) = &leaf {
            if !view.terminal_pane()?.view_is_attached() {
                return None;
            }
        }
        crate::terminal_remote_gtk::pane_id(&leaf.root_widget())
    }

    #[cfg(target_os = "linux")]
    fn open_shared_session(&self, action: crate::shared_session::Action<'_>) {
        if std::env::var_os("FORGE_SAFE_MODE").is_some() || self.window.visible_dialog().is_some() {
            self.toast_overlay.add_toast(adw::Toast::new(
                "Shared sessions need a regular window with no open dialogs.",
            ));
            return;
        }
        match action.prepare(std::env::var_os("PATH").as_deref()) {
            Ok((label, argv)) => self.add_named_tab_with_argv(label, argv),
            Err(message) => self.toast_overlay.add_toast(adw::Toast::new(message)),
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_phone_tab(
        &self,
        source: &str,
        start: crate::terminal_remote::wire::Start,
    ) -> Result<String, crate::terminal_remote::Reply> {
        use crate::config::TerminalMode;
        use crate::terminal_remote::{wire::Start, Reply};
        use crate::terminal_remote_gtk::pane_id;
        let mode = match start {
            Start::Shell | Start::Codex | Start::Agy => TerminalMode::Vte,
            Start::Block => TerminalMode::Block,
            Start::Unified => TerminalMode::Unified,
            Start::Chat => TerminalMode::Chat,
        };
        if std::env::var_os("FORGE_SAFE_MODE").is_some() || self.window.visible_dialog().is_some() {
            return Err(Reply::Busy);
        }
        let (page, leaf) = (0..self.notebook.n_pages())
            .find_map(|index| {
                let page = self.notebook.nth_page(Some(index))?;
                let leaf = PaneNode::from_widget(&page)?
                    .leaves()
                    .into_iter()
                    .find(|leaf| pane_id(&leaf.root_widget()).as_deref() == Some(source))?;
                Some((page, leaf))
            })
            .ok_or(Reply::Gone)?;
        if leaf.is_remote() || tab_private_title_cell(&page).is_some_and(|flag| flag.get()) {
            return Err(Reply::ReadOnly);
        }
        let (working_directory, argv_override) = match start {
            Start::Shell | Start::Block | Start::Unified | Start::Chat => {
                (leaf.working_directory(), None)
            }
            Start::Codex | Start::Agy => {
                let action = if start == Start::Codex {
                    Action::OpenCodexCli
                } else {
                    Action::OpenAgyCli
                };
                let (cwd, argv) =
                    crate::cli_tab::prepare(action, false, Some(leaf.process_probe().1))
                        .map_err(|_| Reply::Unavailable)?;
                (Some(cwd), Some(argv))
            }
        };
        let leaf = self.add_tab_with_argv(TabLaunch {
            working_directory,
            tab_name: argv_override
                .as_deref()
                .and_then(crate::cli_tab::title)
                .map(str::to_owned),
            private_title: false,
            session_id: None,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override,
            remote: None,
            terminal_mode: mode,
            task: None,
        });
        pane_id(&leaf.root_widget()).ok_or(Reply::Unconfirmed)
    }

    pub(crate) fn add_new_tab(
        &self,
        working_directory: Option<String>,
        tab_name: Option<String>,
        session_id: Option<String>,
        initial_commands: crate::terminal::InitialCommands,
    ) -> gtk4::Widget {
        let terminal_mode = self.config.borrow().terminal_mode.clone();
        self.add_new_tab_in_mode(
            working_directory,
            tab_name,
            session_id,
            initial_commands,
            terminal_mode,
        )
    }

    pub(super) fn add_new_tab_in_mode(
        &self,
        working_directory: Option<String>,
        tab_name: Option<String>,
        session_id: Option<String>,
        initial_commands: crate::terminal::InitialCommands,
        terminal_mode: crate::config::TerminalMode,
    ) -> gtk4::Widget {
        self.add_tab_with_argv(TabLaunch {
            working_directory,
            tab_name,
            private_title: false,
            session_id,
            initial_commands,
            argv_override: None,
            remote: None,
            terminal_mode,
            task: None,
        })
        .root_widget()
    }

    #[cfg(forge_shared_terminal)]
    pub(crate) fn add_shared_terminal_tab(&self) {
        use super::shared_terminal::SharedTerminal;

        let cwd = self.current_local_pane_directory();
        let state = self.clone();
        let page = match SharedTerminal::open(
            &self.config.borrow(),
            &self.shell_argv.borrow(),
            cwd.as_deref(),
            move |page| state.remove_tab_by_widget(page),
        ) {
            Ok(page) => page,
            Err(error) => {
                let error = jterm_core::review_input::safe_inline_display(&error, 256);
                self.toast_overlay.add_toast(adw::Toast::new(&format!(
                    "Cannot open shared terminal: {error}"
                )));
                return;
            }
        };

        let number = self.tab_counter.get();
        self.tab_counter.set(number + 1);
        let name = format!("tab-{number}");
        page.set_widget_name(&name);
        let label_text = "Shared terminal";
        let label = Label::new(Some(label_text));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        let button = ToggleButton::new();
        button.add_css_class("tab-strip-btn");
        button.add_css_class("flat");
        button.set_widget_name(&name);
        button.set_hexpand(true);
        button.set_focus_on_click(false);
        button.set_child(Some(&label));
        unsafe { button.set_data("tab-title-label", label.clone()) };
        self.track_tab_title_for_filter(&button, &label);
        let ui = self.clone();
        let weak_page = page.downgrade();
        button.connect_clicked(move |_| {
            if let Some((page, index)) = weak_page
                .upgrade()
                .and_then(|page| ui.notebook.page_num(&page).map(|index| (page, index)))
            {
                ui.activate_terminal_tab(index);
                if let Some(session) =
                    SharedTerminal::from_page(&page).filter(|_| !ui.search_bar.is_search_mode())
                {
                    session.focus();
                }
            }
        });
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        header.append(&Label::new(Some(label_text)));
        self.tab_strip.append(&button);
        let index = self.notebook.append_page(&page, Some(&header));
        self.show_terminal_workspace();
        self.notebook.set_current_page(Some(index));
        self.sync_tab_bar_visibility();
        self.sync_tab_strip_active(Some(index));
        self.apply_strip_btn_placement(&button);
        self.apply_tab_filter(self.tab_search_entry.text().as_str());
    }

    /// Launch an explicit argv instead of the configured interactive shell.
    /// Used by `--execute`; unlike startup commands this preserves argv
    /// boundaries and never rebuilds a shell command string.
    pub(crate) fn add_new_tab_with_argv(
        &self,
        working_directory: Option<String>,
        argv: Vec<String>,
    ) {
        let terminal_mode = self.config.borrow().terminal_mode.clone();
        self.add_tab_with_argv(TabLaunch {
            working_directory,
            tab_name: if crate::cli_tab::is_jvide_view(&argv) {
                None
            } else {
                crate::cli_tab::title(&argv)
                    .map(str::to_owned)
                    .or_else(|| argv.first().cloned())
            },
            private_title: false,
            session_id: None,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override: Some(argv),
            remote: None,
            terminal_mode,
            task: None,
        });
    }

    /// Select an existing CLI attachment or open its approved host relay.
    pub(crate) fn add_agent_session_tab(&self, request: super::agent_sessions::ResumeRequest) {
        self.show_terminal_workspace();
        let key = request.runtime_key.clone();
        let existing = self
            .agent_session_tabs
            .borrow()
            .get(&key)
            .and_then(|root| root.upgrade());
        if let Some(root) = existing {
            let hidden_by_zoom = self.zoom_state.borrow().as_ref().is_some_and(|state| {
                root == state.swap.original_page || root.is_ancestor(&state.swap.original_page)
            });
            if hidden_by_zoom {
                let zoom = self.zoom_state.borrow_mut().take();
                if let Some(zoom) = zoom {
                    self.unzoom_pane(zoom);
                }
            }
            if let Some(page) = (0..self.notebook.n_pages()).find(|index| {
                self.notebook
                    .nth_page(Some(*index))
                    .is_some_and(|page| root == page || root.is_ancestor(&page))
            }) {
                if let Some(leaf) = PaneLeaf::from_widget(&root) {
                    self.notebook.set_current_page(Some(page));
                    leaf.focus_widget().grab_focus();
                    let _ = request.completion.send(Ok(()));
                    return;
                }
            }
        }
        self.agent_session_tabs.borrow_mut().remove(&key);
        let Some(plan) = request.launch.as_ref() else {
            let _ = request.completion.send(Err(
                "That session's terminal has closed. Check readiness and resume it again.".into(),
            ));
            return;
        };
        let leaf = self.add_hosted_attachment_tab(request.title, plan.clone());
        let root = leaf.root_widget();
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let PaneLeaf::Shared(view) = &leaf {
            if let Some(error) = view.launch_error() {
                self.handle_terminal_exited(&root);
                let _ = request.completion.send(Err(error.to_owned()));
                return;
            }
        }
        self.agent_session_tabs
            .borrow_mut()
            .insert(key, root.downgrade());
        self.sync_agent_session_tab_bindings();
        self.apply_tab_filter(self.tab_search_entry.text().as_str());
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        if let PaneLeaf::Vte(view) = &leaf {
            crate::block_view::install_inline_cli_reading(view.vte());
            let completion = request.completion.clone();
            let settled = Rc::new(Cell::new(false));
            let successful = settled.clone();
            view.connect_launched(move || {
                if !successful.replace(true) {
                    let _ = completion.send(Ok(()));
                }
            });
            let root = root.downgrade();
            let owner = self.unified_navigation_owner.borrow().clone();
            view.connect_launch_failed(move |message| {
                if !settled.replace(true) {
                    let _ = request.completion.send(Err(message.to_owned()));
                    if let (Some(ui), Some(root)) = (owner.upgrade(), root.upgrade()) {
                        ui.handle_terminal_exited(&root);
                    }
                }
            });
            return;
        }
        let _ = request.completion.send(Ok(()));
    }

    fn forget_agent_session_tab(&self, root: &gtk4::Widget) {
        let changed = {
            let mut sessions = self.agent_session_tabs.borrow_mut();
            let count = sessions.len();
            sessions.retain(|_, bound| bound.upgrade().is_some_and(|bound| &bound != root));
            sessions.len() != count
        };
        if changed {
            self.sync_agent_session_tab_bindings();
        }
    }

    pub(super) fn sync_agent_session_tab_bindings(&self) {
        self.session_sidebar
            .set_existing(self.agent_session_tabs.borrow().keys().cloned().collect());
    }

    pub(super) fn add_hosted_attachment_tab(
        &self,
        title: String,
        launch: jterm_core::agent_sessions::SessionLaunch,
    ) -> PaneLeaf {
        let argv = std::iter::once(launch.program).chain(launch.args).collect();
        self.mount_terminal_tab(
            TabLaunch {
                working_directory: Some(launch.cwd.to_string_lossy().into_owned()),
                tab_name: Some(title),
                private_title: false,
                session_id: None,
                initial_commands: crate::terminal::InitialCommands::default(),
                argv_override: Some(argv),
                remote: None,
                terminal_mode: crate::config::TerminalMode::Vte,
                task: None,
            },
            true,
        )
    }

    pub(crate) fn add_named_tab_with_argv(&self, tab_name: &str, argv: Vec<String>) {
        self.add_tab_with_argv(TabLaunch {
            working_directory: None,
            tab_name: Some(tab_name.to_string()),
            private_title: false,
            session_id: None,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override: Some(argv),
            remote: None,
            terminal_mode: crate::config::TerminalMode::Vte,
            task: None,
        });
    }

    /// The task role follows the pane so layout snapshots prune task tabs.
    /// The task reducer attaches its synthetic session id after mounting.
    pub(super) fn add_task_terminal_tab(
        &self,
        title: &str,
        argv: Vec<String>,
        working_directory: Option<String>,
        spawn: TaskSpawnExtras<'_>,
    ) -> PaneLeaf {
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        let role = spawn.role;
        let leaf = self.add_tab_with_argv(TabLaunch {
            working_directory,
            tab_name: Some(title.to_string()),
            private_title: false,
            session_id: None,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override: Some(argv),
            remote: None,
            terminal_mode: crate::config::TerminalMode::Vte,
            task: Some(spawn),
        });
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        if let PaneLeaf::Vte(view) = &leaf {
            if role == crate::agent_task::TaskTerminalRole::Agent {
                crate::block_view::install_inline_cli_reading(view.vte());
            }
        }
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let PaneLeaf::Shared(view) = &leaf {
            if let Some(message) = view.launch_error() {
                let root = leaf.root_widget().downgrade();
                let ui = self.clone();
                let message = message.to_owned();
                // The caller binds the task identity before GTK dispatches
                // this launch result.
                glib::idle_add_local_once(move || {
                    if let Some(leaf) = root.upgrade().and_then(|root| PaneLeaf::from_widget(&root))
                    {
                        ui.note_task_terminal_launch_failed(&leaf);
                        ui.toast_overlay.add_toast(adw::Toast::new(&message));
                    }
                });
            }
        }
        leaf
    }

    /// Open a new tab connecting to a saved remote host over ssh.
    pub(crate) fn connect_remote(&self, host: &crate::config::RemoteHost) -> Option<PaneLeaf> {
        self.connect_remote_with_attempt(host, 0, false, None)
    }

    /// Open an observed, memory-only target as ordinary interactive SSH. It
    /// deliberately sends no `jsh` remote command; the observed server need
    /// not have any Forge tooling installed. The pane is still marked remote
    /// and reconnects through the same validated argv shape.
    pub(crate) fn connect_transient_plain_ssh(
        &self,
        target: &jterm_core::jsh_remote::RemoteHostConfig,
        overlay: &super::remote_fs::FsExecutionOverlay,
    ) -> Option<PaneLeaf> {
        let (host, _) = match super::remote_fs::plain_interactive_ssh_argv(target, overlay) {
            Ok(value) => value,
            Err(error) => {
                let detail = jterm_core::review_input::safe_inline_display(&error.to_string(), 512);
                self.toast_overlay.add_toast(adw::Toast::new(&format!(
                    "Cannot open temporary SSH target: {detail}"
                )));
                return None;
            }
        };
        self.connect_plain_ssh_with_attempt(&host, overlay, 0, None)
    }

    fn connect_plain_ssh_with_attempt(
        &self,
        host: &crate::config::RemoteHost,
        overlay: &super::remote_fs::FsExecutionOverlay,
        attempt: u32,
        replacement: Option<&gtk4::Widget>,
    ) -> Option<PaneLeaf> {
        let argv = match super::remote_fs::plain_interactive_ssh_argv_for_host(host, overlay) {
            Ok(argv) => argv,
            Err(error) => {
                let detail = jterm_core::review_input::safe_inline_display(&error.to_string(), 512);
                self.toast_overlay.add_toast(adw::Toast::new(&format!(
                    "Cannot open temporary SSH target: {detail}"
                )));
                return None;
            }
        };
        let terminal_mode = remote_tab_terminal_mode(&self.config.borrow().terminal_mode);
        Some(self.add_tab_with_argv(TabLaunch {
            working_directory: None,
            tab_name: Some(format!("ssh: {} (temporary)", host.name)),
            private_title: false,
            session_id: None,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override: Some(argv),
            remote: Some(RemoteLaunch {
                host: host.clone(),
                attempt,
                profile_session_overridden: false,
                plain_ssh_overlay: Some(overlay.clone()),
                replacement: replacement.cloned(),
            }),
            terminal_mode,
            task: None,
        }))
    }

    /// Like `connect_remote`, but seeds the new tab's reconnect-backoff counter.
    /// Used by auto-reconnect to carry the attempt count across respawns.
    fn connect_remote_with_attempt(
        &self,
        host: &crate::config::RemoteHost,
        attempt: u32,
        profile_session_overridden: bool,
        replacement: Option<&gtk4::Widget>,
    ) -> Option<PaneLeaf> {
        self.launch_remote(
            host,
            attempt,
            None,
            Some(host.name.clone()),
            profile_session_overridden,
            replacement,
        )
    }

    /// Restore a managed remote through the same direct-argv path as a fresh
    /// connection. This recreates the connection badge and reconnect record;
    /// feeding ssh through a local shell as an initial command would do neither.
    pub(crate) fn add_restored_remote_tab(
        &self,
        host: &crate::config::RemoteHost,
        session_id: String,
        tab_name: Option<String>,
    ) -> Option<gtk4::Widget> {
        self.launch_remote(host, 0, Some(session_id), tab_name, true, None)
            .map(|leaf| leaf.root_widget())
    }

    fn launch_remote(
        &self,
        host: &crate::config::RemoteHost,
        attempt: u32,
        session_id: Option<String>,
        tab_name: Option<String>,
        profile_session_overridden: bool,
        replacement: Option<&gtk4::Widget>,
    ) -> Option<PaneLeaf> {
        let argv = match crate::config::checked_remote_argv(host) {
            Ok(argv) => argv,
            Err(message) => {
                log::warn!("[remote] execution gate rejected a connection: {message}");
                self.toast_overlay.add_toast(adw::Toast::new(message));
                return None;
            }
        };
        let terminal_mode = remote_tab_terminal_mode(&self.config.borrow().terminal_mode);
        log::info!(
            "[remote] connecting to {} (attempt {})",
            jterm_core::review_input::safe_inline_display(&host.name, 512),
            attempt.saturating_add(1)
        );
        Some(self.add_tab_with_argv(TabLaunch {
            working_directory: None,
            tab_name,
            private_title: false,
            session_id,
            initial_commands: crate::terminal::InitialCommands::default(),
            argv_override: Some(argv),
            remote: Some(RemoteLaunch {
                host: host.clone(),
                attempt,
                profile_session_overridden,
                plain_ssh_overlay: None,
                replacement: replacement.cloned(),
            }),
            terminal_mode,
            task: None,
        }))
    }

    /// Close the tab with the given tab_num via the normal exit path.
    fn close_tab_by_num(&self, tab_num: u32) {
        for i in 0..self.notebook.n_pages() {
            if let Some(page_widget) = self.notebook.nth_page(Some(i)) {
                if page_widget.widget_name() == format!("tab-{}", tab_num) {
                    let eff_widget =
                        pane_leaf_root_of(&page_widget).unwrap_or_else(|| page_widget.clone());
                    self.handle_terminal_exited(&eff_widget);
                    break;
                }
            }
        }
    }

    /// Decide what to do when a tab's child process exits: for a remote tab that
    /// died abnormally (non-zero exit), schedule an auto-reconnect; otherwise
    /// close the tab normally.
    pub(crate) fn handle_tab_exit(&self, tab_num: u32, code: i32, dead_leaf: &gtk4::Widget) {
        if self.quit_draining.get() {
            return;
        }
        let conn = self.tab_connections.borrow().get(&tab_num).cloned();
        if let Some(conn) = conn {
            if code != 0 {
                self.schedule_reconnect(tab_num, conn, code, dead_leaf.clone());
                return;
            }
            // Clean exit (user typed `exit`/logout): drop record, close normally.
            self.tab_connections.borrow_mut().remove(&tab_num);
        }
        self.close_tab_by_num(tab_num);
    }

    /// Start a backoff countdown then respawn the remote connection in place.
    fn schedule_reconnect(
        &self,
        tab_num: u32,
        conn: TabConnection,
        code: i32,
        dead_leaf: gtk4::Widget,
    ) {
        const MAX_ATTEMPT: u32 = 6;
        // A session that stayed up long enough is treated as a healthy link that
        // dropped → reset backoff. A short-lived one (failed handshake/auth)
        // grows it.
        let stable = conn.spawn_at.elapsed() >= std::time::Duration::from_secs(10);
        let next_attempt = if stable { 0 } else { conn.attempt + 1 };

        if next_attempt > MAX_ATTEMPT {
            log::warn!(
                "[remote] giving up reconnect for '{}' (tab {}) after {} attempts",
                conn.host.name,
                tab_num,
                conn.attempt
            );
            if let Some(c) = self.tab_connections.borrow_mut().get_mut(&tab_num) {
                c.status = ConnStatus::Disconnected;
            }
            self.set_tab_conn_status(tab_num, ConnStatus::Disconnected);
            return;
        }

        let delay = if next_attempt == 0 {
            1u64
        } else {
            (1u64 << next_attempt.min(5)).min(30)
        };

        if let Some(c) = self.tab_connections.borrow_mut().get_mut(&tab_num) {
            c.status = ConnStatus::Disconnected;
            c.attempt = next_attempt;
        }
        self.set_tab_conn_status(tab_num, ConnStatus::Disconnected);

        let host = conn.host.clone();
        let profile_session_overridden = conn.profile_session_overridden;
        let plain_ssh_overlay = conn.plain_ssh_overlay.clone();
        let connection_identity = conn.identity;
        log::info!(
            "[remote] '{}' (tab {}) disconnected (exit {}); reconnecting in {}s (attempt {})",
            host.name,
            tab_num,
            code,
            delay,
            next_attempt
        );

        let ui = self.clone();
        let remaining = Rc::new(Cell::new(delay));
        let dead_terminal = PaneLeaf::from_widget(&dead_leaf).map(|leaf| leaf.focus_widget());
        self.set_tab_reconnect_countdown(tab_num, delay);

        glib::timeout_add_seconds_local(1, move || {
            if ui.quit_draining.get() {
                return glib::ControlFlow::Break;
            }
            // Follow the connection record rather than the old tab number: a
            // dead remote pane can move while this countdown is active.
            let current_tab_num =
                ui.tab_connections
                    .borrow()
                    .iter()
                    .find_map(|(number, connection)| {
                        (connection.identity == connection_identity).then_some(*number)
                    });
            let Some(current_tab_num) = current_tab_num else {
                return glib::ControlFlow::Break;
            };
            // If the destination page is gone, the user closed it.
            let exists = (0..ui.notebook.n_pages()).any(|i| {
                ui.notebook
                    .nth_page(Some(i))
                    .map(|w| w.widget_name() == format!("tab-{current_tab_num}"))
                    .unwrap_or(false)
            });
            if !exists {
                ui.tab_connections.borrow_mut().remove(&current_tab_num);
                return glib::ControlFlow::Break;
            }
            let direct_page = notebook_page_named(&ui.notebook, &format!("tab-{current_tab_num}"))
                .is_some_and(|page| page == dead_leaf);
            let zoomed_dead_leaf = dead_terminal.as_ref().is_some_and(|terminal| {
                ui.zoom_state
                    .borrow()
                    .as_ref()
                    .is_some_and(|state| state.zoomed_terminal == *terminal)
            });
            if !direct_page || zoomed_dead_leaf {
                // Reconnect-in-place is a whole-page operation. If the user
                // split or zoomed after the child died, remove only that dead
                // leaf and preserve every live sibling instead.
                ui.tab_connections.borrow_mut().remove(&current_tab_num);
                ui.clear_tab_conn_status(current_tab_num);
                let still_attached = dead_leaf.parent().is_some()
                    || ui.notebook.page_num(&dead_leaf).is_some()
                    || zoomed_dead_leaf;
                if still_attached {
                    ui.handle_terminal_exited(&dead_leaf);
                }
                ui.retitle_tab_from_active_leaf(current_tab_num);
                return glib::ControlFlow::Break;
            }
            let left = remaining.get();
            if left > 1 {
                remaining.set(left - 1);
                ui.set_tab_reconnect_countdown(current_tab_num, left - 1);
                return glib::ControlFlow::Continue;
            }
            ui.do_reconnect(
                current_tab_num,
                &host,
                next_attempt,
                profile_session_overridden,
                plain_ssh_overlay.as_ref(),
            );
            glib::ControlFlow::Break
        });
    }

    /// Respawn a dead remote tab in place: insert a fresh connection at the dead
    /// tab's notebook slot (preserving position), then remove the dead page. The
    /// rebuilt argv reuses the host's baked-in `--session` id so jsh restores the
    /// snapshot.
    fn do_reconnect(
        &self,
        dead_tab_num: u32,
        host: &crate::config::RemoteHost,
        attempt: u32,
        profile_session_overridden: bool,
        plain_ssh_overlay: Option<&super::remote_fs::FsExecutionOverlay>,
    ) {
        let dead_name = format!("tab-{}", dead_tab_num);
        let Some(dead_page) = notebook_page_named(&self.notebook, &dead_name) else {
            self.tab_connections.borrow_mut().remove(&dead_tab_num);
            return;
        };
        let was_current = self
            .notebook
            .current_page()
            .and_then(|index| self.notebook.nth_page(Some(index)))
            .as_ref()
            == Some(&dead_page);
        let focus = self.window.upcast_ref::<gtk4::Root>().focus();

        let replacement = if let Some(overlay) = plain_ssh_overlay {
            self.connect_plain_ssh_with_attempt(host, overlay, attempt, Some(&dead_page))
        } else {
            self.connect_remote_with_attempt(
                host,
                attempt,
                profile_session_overridden,
                Some(&dead_page),
            )
        };
        let Some(replacement) = replacement else {
            return;
        };
        if was_current {
            if let Some(index) = self.notebook.page_num(&replacement.root_widget()) {
                self.while_closing_terminal(|| self.notebook.set_current_page(Some(index)));
            }
        }
        self.remove_tab_by_widget_internal(&dead_page);
        if !self.restore_focus_after_close(focus.as_ref())
            && was_current
            && self.terminal_workspace_visible()
        {
            replacement.grab_focus();
        }
    }

    /// Core tab-creation routine. When `argv_override` is `Some`, the tab runs that
    /// argv (e.g. an ssh command) instead of the configured local shell. When
    /// `remote` is `Some`, the tab is tracked as an ssh connection (status badge +
    /// auto-reconnect) via `tab_connections`.
    fn add_tab_with_argv(&self, launch: TabLaunch<'_>) -> PaneLeaf {
        self.mount_terminal_tab(launch, false)
    }

    fn mount_terminal_tab(&self, launch: TabLaunch<'_>, hosted_attachment: bool) -> PaneLeaf {
        let TabLaunch {
            working_directory,
            tab_name,
            private_title: initial_private_title,
            session_id,
            initial_commands,
            argv_override,
            remote,
            terminal_mode,
            task,
        } = launch;
        let tab_num = self.tab_counter.get();
        let replacement = remote
            .as_ref()
            .and_then(|remote| remote.replacement.as_ref());
        let pinned = replacement.is_some_and(|page| self.tab_page_is_pinned(page));
        let tab_name = replacement
            .and_then(|page| custom_tab_title(&self.notebook, page))
            .or(tab_name);

        let allow_startup_welcome = {
            let pending = self.startup_welcome_pending.replace(false);
            pending
                && !hosted_attachment
                && session_id.is_none()
                && initial_commands.as_slice().is_empty()
                && argv_override.is_none()
                && remote.is_none()
                && task.is_none()
        };

        // Generate or reuse session ID for jsh session persistence
        let sid = session_id
            .filter(|sid| jterm_core::execution_journal::is_valid_jsh_session_id(sid))
            .unwrap_or_else(generate_session_id);

        let allow_local_recovery = remote.is_none() && task.is_none() && argv_override.is_none();
        let configured_shell = self.shell_argv.borrow();
        let shell_argv: &[String] = argv_override
            .as_deref()
            .unwrap_or(configured_shell.as_slice());

        #[cfg(not(all(forge_shared_terminal, target_os = "linux")))]
        let _ = task.as_ref().and_then(|extras| extras.pinned_directory);

        let task_role = task.as_ref().map(|extras| extras.role);
        // Create terminal view based on configured mode
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        let shared = {
            use super::shared_terminal::SharedPane;
            let config = self.config.borrow();
            // The recovery profile launches its own ordinary shell.
            if let Some(task) = task.as_ref() {
                SharedPane::open_task(
                    &config,
                    shell_argv,
                    working_directory.as_deref(),
                    task.pinned_directory,
                    &task.env_extra,
                    task.role == crate::agent_task::TaskTerminalRole::Agent,
                )
            } else if std::env::var_os("FORGE_SAFE_MODE").is_some() && !allow_local_recovery {
                None
            } else if hosted_attachment {
                working_directory
                    .as_deref()
                    .and_then(|cwd| SharedPane::open_hosted_attachment(&config, shell_argv, cwd))
            } else if remote.is_none() && matches!(terminal_mode, crate::config::TerminalMode::Vte)
            {
                if argv_override.is_some() {
                    SharedPane::open_explicit(&config, shell_argv, working_directory.as_deref())
                } else {
                    SharedPane::open(&config, shell_argv, working_directory.as_deref(), &sid)
                }
            } else {
                None
            }
            .map(|view| {
                if !hosted_attachment {
                    if let Some(pane) = view.terminal_pane() {
                        pane.schedule_initial_commands(initial_commands.as_slice());
                    }
                }
                PaneLeaf::Shared(view)
            })
        };
        #[cfg(not(all(forge_shared_terminal, target_os = "linux")))]
        let shared: Option<PaneLeaf> = {
            let _ = hosted_attachment;
            None
        };
        #[cfg(all(forge_shared_terminal, target_os = "linux", not(test)))]
        if let Some(PaneLeaf::Shared(view)) = &shared {
            if view.launch_error().is_none() {
                if let Some(on_launched) = task.and_then(|extras| extras.on_launched) {
                    glib::idle_add_local_once(on_launched);
                }
            }
        }
        #[cfg(all(forge_shared_terminal, target_os = "linux", test))]
        let task = if let Some(PaneLeaf::Shared(view)) = &shared {
            if view.launch_error().is_none() {
                if let Some(on_launched) = task.and_then(|extras| extras.on_launched) {
                    glib::idle_add_local_once(on_launched);
                }
            }
            None
        } else {
            task
        };
        let view_type = shared.unwrap_or_else(|| {
            match &terminal_mode {
                // Unified renders inside the same `TermView` (the OSC 133
                // engine with a single full-size surface); only the render
                // backend differs, and it follows *this* launch's mode — which
                // is why a remote tab (pinned to Block above) stays Block even
                // when `terminal_mode = "unified"`.
                crate::config::TerminalMode::Block
                | crate::config::TerminalMode::Chat
                | crate::config::TerminalMode::Unified => {
                    let term_view = {
                        let config = self.config.borrow();
                        TermView::new(
                            &config,
                            &terminal_mode,
                            shell_argv,
                            working_directory.as_deref(),
                            Some(&sid),
                            initial_commands.as_slice(),
                        )
                    };
                    match term_view {
                        Ok(term_view) => {
                            let term_view = Rc::new(term_view);
                            if matches!(
                                terminal_mode,
                                crate::config::TerminalMode::Block
                                    | crate::config::TerminalMode::Chat
                            ) {
                                TermView::arm_shell_integration_notice(&term_view, shell_argv);
                            }
                            let ui_for_welcome = UiState::clone(self);
                            term_view.set_menu_keybindings(
                                self.keybinding_map.clone(),
                                allow_startup_welcome.then_some(&self.config.borrow()),
                                move |change| {
                                    let mut config = ui_for_welcome.config.borrow_mut();
                                    match change {
                                        WelcomeChange::ShowOnStartup(enabled) => {
                                            config.show_welcome_on_startup = enabled;
                                        }
                                        WelcomeChange::Theme(theme) => config.welcome_theme = theme,
                                        WelcomeChange::WorkspaceWallpaper(enabled) => {
                                            config.workspace_wallpaper = enabled
                                        }
                                    }
                                    drop(config);
                                    ui_for_welcome.sync_block_configs();
                                    ui_for_welcome.persist_config();
                                },
                            );
                            term_view.start_history_load();
                            term_view.arm_completed_history_checkpoint();
                            PaneLeaf::Block(term_view)
                        }
                        Err(error) => {
                            #[cfg(all(forge_shared_terminal, target_os = "linux", not(test)))]
                            {
                                self.report_block_spawn_error(
                                    "creating a tab",
                                    &error,
                                    "Opened a shared terminal recovery pane.",
                                );
                                let config = self.config.borrow();
                                let view = super::shared_terminal::SharedPane::open(
                                    &config,
                                    shell_argv,
                                    working_directory.as_deref(),
                                    &sid,
                                )
                                .unwrap_or_else(|| {
                                    super::shared_terminal::SharedPane::failed(
                                        &config,
                                        shell_argv,
                                        &error.to_string(),
                                    )
                                });
                                if let Some(pane) = view.terminal_pane() {
                                    pane.schedule_initial_commands(initial_commands.as_slice());
                                }
                                PaneLeaf::Shared(view)
                            }
                            #[cfg(any(not(all(forge_shared_terminal, target_os = "linux")), test))]
                            {
                                self.report_block_spawn_error(
                                    "creating a tab",
                                    &error,
                                    "Opened a conventional terminal instead.",
                                );
                                let (env_extra, on_launched) = task
                                    .map(|extras| (extras.env_extra, extras.on_launched))
                                    .unwrap_or_default();
                                let vte_view = Rc::new(VteTerminalView::new(
                                    self.config.clone(),
                                    shell_argv,
                                    working_directory.as_deref(),
                                    Some(&sid),
                                    initial_commands.as_slice(),
                                    env_extra,
                                    on_launched,
                                ));
                                PaneLeaf::Vte(vte_view)
                            }
                        }
                    }
                }
                crate::config::TerminalMode::Vte => {
                    #[cfg(all(forge_shared_terminal, target_os = "linux", not(test)))]
                    {
                        PaneLeaf::Shared(super::shared_terminal::SharedPane::failed(
                            &self.config.borrow(),
                            shell_argv,
                            "the requested launch is unavailable through the shared terminal",
                        ))
                    }
                    #[cfg(any(not(all(forge_shared_terminal, target_os = "linux")), test))]
                    {
                        let (env_extra, on_launched) = task
                            .map(|extras| (extras.env_extra, extras.on_launched))
                            .unwrap_or_default();
                        let vte_view = Rc::new(VteTerminalView::new(
                            self.config.clone(),
                            shell_argv,
                            working_directory.as_deref(),
                            Some(&sid),
                            initial_commands.as_slice(),
                            env_extra,
                            on_launched,
                        ));
                        PaneLeaf::Vte(vte_view)
                    }
                }
            }
        });

        if let Some(role) = task_role {
            view_type.set_task_role(role);
        }
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        if allow_local_recovery {
            if let PaneLeaf::Vte(view) = &view_type {
                view.enable_local_launch_recovery();
            }
        }

        // Commit tab identity and reconnect state only after the terminal view
        // exists. In particular, a failed Block spawn cannot consume a tab
        // number or leave orphaned session/connection records.
        self.tab_counter.set(tab_num + 1);
        self.session_ids.borrow_mut().insert(tab_num, sid.clone());
        if let Some(remote) = &remote {
            self.tab_connections.borrow_mut().insert(
                tab_num,
                TabConnection {
                    identity: tab_num,
                    host: remote.host.clone(),
                    profile_session_overridden: remote.profile_session_overridden,
                    plain_ssh_overlay: remote.plain_ssh_overlay.clone(),
                    status: ConnStatus::Connecting,
                    attempt: remote.attempt,
                    spawn_at: std::time::Instant::now(),
                },
            );
        }

        // Setup click handler for hyperlinks and context menu (uses VTE inside both views)
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = view_type.terminal() {
            setup_terminal_click_handler(terminal);
            self.setup_context_menu(terminal);
        }

        // Connect callbacks based on view type. A local tab's original leaf may
        // later become one side of a split, so its exit must follow the same
        // pane-aware collapse path as leaves created by `split_current`.
        // Remote primaries retain tab-level reconnect semantics.
        let is_remote = remote.is_some();
        match &view_type {
            PaneLeaf::Block(term_view) => {
                let ui_for_exit = UiState::clone(self);
                let term_view_for_exit = Rc::downgrade(term_view);
                let root_for_exit = term_view.widget().downgrade();
                let tab_num_for_exit = tab_num;
                term_view.connect_exited(move |status| {
                    let Some(term_view) = term_view_for_exit.upgrade() else {
                        return;
                    };
                    let Some(root) = root_for_exit.upgrade() else {
                        return;
                    };
                    ui_for_exit.show_pty_exit_tail(status.tail);
                    let _ = term_view.save_history();
                    let current_tab_num = tab_num_for_widget(&root).unwrap_or(tab_num_for_exit);
                    let is_split = root
                        .parent()
                        .is_some_and(|parent| parent.is::<gtk4::Paned>())
                        || ui_for_exit
                            .zoom_state
                            .borrow()
                            .as_ref()
                            .is_some_and(|state| state.zoomed_terminal == term_view.focus_widget());
                    if is_remote && !is_split {
                        ui_for_exit.handle_tab_exit(current_tab_num, status.code, &root);
                    } else {
                        if is_remote && !ui_for_exit.quit_draining.get() {
                            ui_for_exit
                                .tab_connections
                                .borrow_mut()
                                .remove(&current_tab_num);
                            ui_for_exit.clear_tab_conn_status(current_tab_num);
                        }
                        ui_for_exit.handle_terminal_exited_with_code(&root, Some(status.code));
                    }
                });

                let conns_for_session = self.tab_connections.clone();
                let root_for_session = term_view.widget().downgrade();
                term_view.connect_remote_session_id(move |id| {
                    let Some(root) = root_for_session.upgrade() else {
                        return;
                    };
                    let current_tab_num = tab_num_for_widget(&root).unwrap_or(tab_num);
                    if let Some(conn) = conns_for_session.borrow_mut().get_mut(&current_tab_num) {
                        conn.host.session = Some(id.to_string());
                    }
                    if jterm_core::execution_journal::is_valid_jsh_session_id(id) {
                        if let Some(leaf) = PaneLeaf::from_widget(&root) {
                            leaf.set_managed_remote_session_id(id);
                        }
                    }
                });

                // Keep a lightweight cross-session index. Full block output
                // remains governed by block_history_path; this record contains
                // only command metadata and is safe for palette use.
                self.connect_block_command_history(term_view);
                self.connect_unified_navigation(term_view);
                self.connect_block_ai_action(term_view);
                self.connect_block_tab_attention(term_view, term_view.widget().upcast_ref());
                self.connect_bottom_bar_block_status(term_view);
                self.attach_ascii_organism_to_view(term_view, is_remote);
            }
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            PaneLeaf::Vte(vte_view) => {
                let ui_for_failure = UiState::clone(self);
                let root_for_failure = vte_view.widget().downgrade();
                vte_view.connect_launch_failed(move |message| {
                    let Some(root) = root_for_failure.upgrade() else {
                        return;
                    };
                    let Some(leaf) = PaneLeaf::from_widget(&root) else {
                        return;
                    };
                    ui_for_failure.note_task_terminal_launch_failed(&leaf);
                    ui_for_failure
                        .toast_overlay
                        .add_toast(adw::Toast::new(message));
                });
                let ui_for_exit = UiState::clone(self);
                let root_for_exit = vte_view.widget().downgrade();
                let terminal_for_exit = vte_view.vte().downgrade();
                let tab_num_for_exit = tab_num;
                vte_view.connect_exited(move |code| {
                    let Some(root) = root_for_exit.upgrade() else {
                        return;
                    };
                    let Some(terminal) = terminal_for_exit.upgrade() else {
                        return;
                    };
                    let current_tab_num = tab_num_for_widget(&root).unwrap_or(tab_num_for_exit);
                    let is_split = root
                        .parent()
                        .is_some_and(|parent| parent.is::<gtk4::Paned>())
                        || ui_for_exit
                            .zoom_state
                            .borrow()
                            .as_ref()
                            .is_some_and(|state| {
                                state.zoomed_terminal == *terminal.upcast_ref::<gtk4::Widget>()
                            });
                    if is_remote && !is_split {
                        ui_for_exit.handle_tab_exit(current_tab_num, code, &root);
                    } else {
                        if is_remote && !ui_for_exit.quit_draining.get() {
                            ui_for_exit
                                .tab_connections
                                .borrow_mut()
                                .remove(&current_tab_num);
                            ui_for_exit.clear_tab_conn_status(current_tab_num);
                        }
                        ui_for_exit.handle_terminal_exited_with_code(&root, Some(code));
                    }
                });
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            PaneLeaf::Shared(view) => self.connect_shared_pane(view),
        }

        // First child output is a visual connection signal only: backoff is
        // still reset by connection duration at exit, never by an SSH banner.
        if remote.is_some() {
            let ui_for_conn = self.clone();
            let root_for_conn = view_type.root_widget().downgrade();
            connect_remote_launch_status(&view_type, move |status| {
                let Some(root) = root_for_conn.upgrade() else {
                    return;
                };
                let current_tab_num = tab_num_for_widget(&root).unwrap_or(tab_num);
                {
                    let mut connections = ui_for_conn.tab_connections.borrow_mut();
                    let Some(connection) = connections
                        .get_mut(&current_tab_num)
                        .filter(|connection| connection.identity == tab_num)
                    else {
                        return;
                    };
                    connection.status = status;
                }
                ui_for_conn.set_tab_conn_status(current_tab_num, status);
            });
        }

        // Create tab header with a close button
        let tab_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let computed_default_title = default_tab_title(tab_num + 1, working_directory.as_deref());
        let (label_text, is_custom) = match tab_name {
            Some(name) => {
                let custom = name != computed_default_title;
                (
                    jterm_core::review_input::safe_inline_display(&name, 512),
                    custom,
                )
            }
            None => (computed_default_title, false),
        };
        let label = Label::new(Some(&label_text));
        let custom_title = Rc::new(Cell::new(is_custom));
        let private_title = Rc::new(Cell::new(
            initial_private_title
                || replacement
                    .and_then(tab_private_title_cell)
                    .is_some_and(|private| private.get()),
        ));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_width_chars(24);
        label.set_max_width_chars(64);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        // Auto-update tab title from CWD changes reported via OSC 7
        let label_for_pwd = label.clone();
        let custom_title_for_pwd = custom_title.clone();
        let tab_index_for_pwd = tab_num + 1;
        let strip_btn_label: Rc<RefCell<Option<Label>>> = Rc::new(RefCell::new(None));
        let strip_btn_label_for_pwd = strip_btn_label.clone();

        match &view_type {
            PaneLeaf::Block(term_view) => {
                let identity_for_pwd = view_type.root_widget().downgrade();
                let expected_name_for_pwd = format!("tab-{tab_num}");
                let ui_for_bar = UiState::clone(self);
                let view_for_pwd = Rc::downgrade(term_view);
                term_view.connect_cwd_changed(move |dir| {
                    ui_for_bar.refresh_bottom_bar();
                    let Some(identity) = identity_for_pwd.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name_for_pwd || custom_title_for_pwd.get()
                    {
                        return;
                    }
                    let reported = view_for_pwd
                        .upgrade()
                        .and_then(|view| view.window_title())
                        .unwrap_or_default();
                    let new_title =
                        pane_tab_title(&reported, &default_tab_title(tab_index_for_pwd, Some(dir)));
                    if label_for_pwd.text().as_str() != new_title {
                        label_for_pwd.set_text(&new_title);
                        if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                            if let Some(ref btn_label) = *strip_btn_label_for_pwd.borrow() {
                                btn_label.set_text(&new_title);
                            }
                        }
                    }
                });
            }
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            PaneLeaf::Vte(vte_view) => {
                let identity_for_pwd = view_type.root_widget().downgrade();
                let expected_name_for_pwd = format!("tab-{tab_num}");
                let ui_for_bar = UiState::clone(self);
                let terminal_for_pwd = vte_view.vte().downgrade();
                vte_view.connect_cwd_changed(move |dir| {
                    ui_for_bar.refresh_bottom_bar();
                    let Some(identity) = identity_for_pwd.upgrade() else {
                        return;
                    };
                    if identity.widget_name() != expected_name_for_pwd || custom_title_for_pwd.get()
                    {
                        return;
                    }
                    let reported = terminal_for_pwd
                        .upgrade()
                        .and_then(|terminal| terminal.window_title())
                        .unwrap_or_default();
                    let new_title =
                        pane_tab_title(&reported, &default_tab_title(tab_index_for_pwd, Some(dir)));
                    if label_for_pwd.text().as_str() != new_title {
                        label_for_pwd.set_text(&new_title);
                        if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                            if let Some(ref btn_label) = *strip_btn_label_for_pwd.borrow() {
                                btn_label.set_text(&new_title);
                            }
                        }
                    }
                });
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            PaneLeaf::Shared(_) => {}
        }

        // Keep the existing tab widgets alive for OSC 0/2 title changes.
        // Some applications animate their title with a spinner; replacing the
        // strip button for every frame loses in-flight click and drag gestures.
        let identity_for_title = view_type.root_widget().downgrade();
        let expected_name_for_title = format!("tab-{tab_num}");
        // An empty title is a program handing the title back (claude and codex
        // send `OSC 0 ;` on exit): the tab returns to its cwd-derived default
        // instead of keeping "✳ Claude Code" after the agent is gone.
        let update_title = |connect: &dyn Fn(TitleChangedCallback),
                            default_title: Box<dyn Fn() -> String>| {
            let label_for_title = label.clone();
            let strip_btn_label_for_title = strip_btn_label.clone();
            let custom_title_for_title = custom_title.clone();
            let identity_for_title = identity_for_title.clone();
            let expected_name_for_title = expected_name_for_title.clone();
            connect(Box::new(move |title| {
                let Some(identity) = identity_for_title.upgrade() else {
                    return;
                };
                if identity.widget_name() != expected_name_for_title {
                    return;
                }
                let default = if jterm_core::title_bar::tab_label(title, "").is_empty() {
                    default_title()
                } else {
                    String::new()
                };
                let Some(title) =
                    tab_label_for_osc_title(title, &default, custom_title_for_title.get())
                else {
                    return;
                };
                if label_for_title.text().as_str() == title {
                    return;
                }
                label_for_title.set_text(&title);
                if !tab_private_title_cell(&identity).is_some_and(|flag| flag.get()) {
                    if let Some(ref btn_label) = *strip_btn_label_for_title.borrow() {
                        btn_label.set_text(&title);
                    }
                }
            }));
        };
        match &view_type {
            PaneLeaf::Block(term_view) => {
                let view_for_default = Rc::downgrade(term_view);
                update_title(
                    &|callback| term_view.connect_title_changed(callback),
                    Box::new(move || {
                        let cwd = view_for_default
                            .upgrade()
                            .map(|view| {
                                jterm_core::review_input::safe_inline_display(&view.cwd(), 4 * 1024)
                            })
                            .unwrap_or_default();
                        default_tab_title(tab_index_for_pwd, Some(&cwd))
                    }),
                );
            }
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            PaneLeaf::Vte(vte_view) => {
                let terminal = vte_view.vte().downgrade();
                let dir = working_directory.clone();
                update_title(
                    &|callback| vte_view.connect_title_changed(callback),
                    Box::new(move || {
                        let cwd = vte_live_cwd(&terminal).or_else(|| dir.clone());
                        default_tab_title(tab_index_for_pwd, cwd.as_deref())
                    }),
                );
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            PaneLeaf::Shared(_) => {}
        }

        let close_button = gtk4::Button::from_icon_name("window-close-symbolic");
        close_button.set_focus_on_click(false);
        close_button.set_focusable(true);
        close_button.set_has_frame(false);
        close_button.add_css_class("flat");
        close_button.set_tooltip_text(Some("Close tab"));
        close_button.update_property(&[gtk4::accessible::Property::Label("Close tab")]);

        tab_box.append(&label);
        tab_box.append(&close_button);

        // PaneLeaf owns the distinction between Block and conventional VTE
        // roots. Tab construction only requires the common GTK leaf widget.
        let term_wrapper = view_type
            .root_widget()
            .downcast::<gtk4::Box>()
            .expect("pane root must be a Box");

        // Keep controller attachment behind PaneLeaf's single GTK object-data
        // boundary. Block tabs no longer publish a second legacy `term-view` key.
        let term_wrapper_for_name = term_wrapper.clone();
        term_wrapper_for_name.set_widget_name(&format!("tab-{}", tab_num));
        let term_wrapper_widget = term_wrapper.clone().upcast::<gtk4::Widget>();
        attach_tab_custom_title_cell(&term_wrapper_widget, custom_title.clone());
        attach_tab_private_title_cell(&term_wrapper_widget, private_title.clone());
        view_type.attach_to(&term_wrapper_widget);
        if pinned {
            Self::set_tab_page_pinned(&term_wrapper_widget, true);
        }
        view_type.set_session_id(&sid);
        view_type.set_remote(is_remote);
        if let Some(remote) = remote.as_ref() {
            view_type.set_managed_remote_name(&remote.host.name);
            if let Some(session_id) = remote.host.session.as_deref().filter(|session_id| {
                jterm_core::execution_journal::is_valid_jsh_session_id(session_id)
            }) {
                view_type.set_managed_remote_session_id(session_id);
            }
        }
        self.install_pane_rearrange(&view_type);

        let ui_for_close = UiState::clone(self);
        let page_name_for_close = format!("tab-{tab_num}");
        close_button.connect_clicked(move |_| {
            if let Some(page) = notebook_page_named(&ui_for_close.notebook, &page_name_for_close) {
                ui_for_close.remove_tab_by_widget(&page);
            }
        });

        // A reconnect takes the old tab's position without activating it.
        let desired_page = replacement
            .and_then(|page| self.notebook.page_num(page))
            .map_or_else(|| self.new_tab_slot(pinned), |index| index + 1);
        let page_num = self
            .notebook
            .insert_page(&term_wrapper, Some(&tab_box), Some(desired_page));
        self.notebook.set_tab_reorderable(&term_wrapper, true);
        if replacement.is_none() {
            self.notebook.set_current_page(Some(page_num));
        }
        // Force tabs hidden — GTK may re-show them after page insertion
        self.notebook.set_show_tabs(false);

        // Create tab strip toggle button
        let strip_label = Label::new(Some(if private_title.get() {
            "Private"
        } else {
            &label_text
        }));
        strip_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        strip_label.set_hexpand(true);
        strip_label.set_xalign(0.0);
        *strip_btn_label.borrow_mut() = Some(strip_label.clone());

        let strip_close_icon = gtk4::Image::from_icon_name("window-close-symbolic");
        strip_close_icon.add_css_class("tab-strip-close");
        strip_close_icon.set_opacity(0.0);

        // Process indicator label
        let process_label = Label::new(None);
        process_label.add_css_class("tab-process-indicator");
        process_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        process_label.set_max_width_chars(15);
        process_label.set_visible(false);

        // Pin indicator icon
        let pin_icon = gtk4::Image::new();
        pin_icon.set_icon_name(Some("bookmark-symbolic"));
        pin_icon.add_css_class("tab-pin-icon");
        pin_icon.set_visible(pinned);

        // Connection-status dot (remote tabs only): yellow→green→red.
        let conn_dot = Label::new(Some("\u{25CF}"));
        conn_dot.add_css_class("tab-conn-dot");
        if remote.is_some() {
            conn_dot.add_css_class("tab-connecting");
        } else {
            conn_dot.set_visible(false);
        }

        let strip_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        strip_box.append(&conn_dot);
        let strip_title = crate::jvide_tab::TabTitle::new(&strip_label, &custom_title);
        strip_box.append(&strip_title);
        strip_box.append(&process_label);
        strip_box.append(&pin_icon);
        strip_box.append(&strip_close_icon);

        let strip_btn = ToggleButton::new();
        strip_btn.set_child(Some(&strip_box));
        // Keep an explicit handle to the title label. The strip also contains
        // connection and process labels, so walking to the first Label filters
        // on the status dot rather than the tab title.
        unsafe {
            strip_btn.set_data::<Label>("tab-title-label", strip_label.clone());
        }
        attach_tab_process_label(&strip_btn, &process_label);
        self.track_tab_title_for_filter(&strip_btn, &strip_label);
        strip_btn.add_css_class("tab-strip-btn");
        strip_btn.add_css_class("flat");
        strip_btn.set_active(replacement.is_none());
        if pinned {
            strip_btn.add_css_class("tab-pinned");
        }
        if let Some(page) = replacement {
            let old_name = page.widget_name();
            if let Some(selected) = self
                .selected_tabs
                .borrow_mut()
                .iter_mut()
                .find(|name| name.as_str() == old_name.as_str())
            {
                *selected = term_wrapper.widget_name().to_string();
                strip_btn.add_css_class("tab-selected");
            }
        }
        strip_btn.set_hexpand(true); // Fill sidebar width

        // Show close icon on hover, hide on leave
        let hover_ctrl = gtk4::EventControllerMotion::new();
        let close_for_enter = strip_close_icon.clone();
        hover_ctrl.connect_enter(move |_, _, _| {
            close_for_enter.set_opacity(1.0);
        });
        let close_for_leave = strip_close_icon.clone();
        hover_ctrl.connect_leave(move |_| {
            close_for_leave.set_opacity(0.0);
        });
        strip_btn.add_controller(hover_ctrl);

        // Dynamic tooltip: working directory, process name, and status
        strip_btn.set_has_tooltip(true);
        let notebook_for_tooltip = self.notebook.clone();
        let tab_strip_for_tooltip = self.tab_strip.clone();
        let strip_btn_for_tooltip = strip_btn.clone();
        let tab_connections_for_tooltip = self.tab_connections.clone();
        let private_title_for_tooltip = private_title.clone();
        strip_btn.connect_query_tooltip(move |_, _x, _y, _keyboard, tooltip| {
            if private_title_for_tooltip.get() {
                tooltip.set_text(Some("Private tab · title details hidden"));
                return true;
            }
            // Build tooltip text with cwd, process name, and status
            let mut tooltip_parts = Vec::new();

            // Remote connection info, if this is a remote tab.
            if let Some(num) = strip_btn_for_tooltip
                .widget_name()
                .strip_prefix("tab-")
                .and_then(|s| s.parse::<u32>().ok())
            {
                if let Some(conn) = tab_connections_for_tooltip.borrow().get(&num) {
                    let state = match conn.status {
                        ConnStatus::Connecting => "connecting",
                        ConnStatus::Connected => "connected",
                        ConnStatus::Disconnected => "disconnected",
                    };
                    let name = jterm_core::review_input::safe_inline_display(&conn.host.name, 256);
                    tooltip_parts.push(format!("Remote: {name} ({state})"));
                }
            }

            if let Some(page) = notebook_page_named(
                &notebook_for_tooltip,
                strip_btn_for_tooltip.widget_name().as_str(),
            ) {
                if let Some(leaf) = PaneNode::from_widget(&page).and_then(|node| node.active_leaf())
                {
                    if let Some(cwd) = leaf.working_directory() {
                        let cwd = jterm_core::review_input::safe_inline_display(&cwd, 4 * 1024);
                        tooltip_parts.push(format!("Dir: {cwd}"));
                    }
                    if let Some(proc_name) = leaf.foreground_process_name() {
                        tooltip_parts.push(format!("Process: {proc_name}"));
                    }
                }
            }

            // Add status indicators
            let mut status = Vec::new();
            let btn_name = strip_btn_for_tooltip.widget_name();
            if !btn_name.is_empty() {
                let mut child = tab_strip_for_tooltip.first_child();
                while let Some(ref c) = child {
                    if c.widget_name() == btn_name {
                        if c.has_css_class("tab-activity") {
                            status.push("activity");
                        }
                        if c.has_css_class("tab-bell") {
                            status.push("bell");
                        }
                        if c.has_css_class("tab-pinned") {
                            status.push("pinned");
                        }
                        break;
                    }
                    child = c.next_sibling();
                }
            }
            if !status.is_empty() {
                tooltip_parts.push(format!("Status: {}", status.join(", ")));
            }

            if !tooltip_parts.is_empty() {
                tooltip.set_text(Some(&tooltip_parts.join("\n")));
                true
            } else {
                false
            }
        });

        // Give button a unique name to correlate with notebook page
        let tab_widget_name = format!("tab-{}", tab_num);
        strip_btn.set_widget_name(&tab_widget_name);
        self.make_tab_strip_button_keyboard_accessible(&strip_btn, &strip_label, &tab_widget_name);
        // Also name the wrapper widget so we can find the button when removing
        term_wrapper.set_widget_name(&tab_widget_name);

        // Bell signal: badge the tab (the current one too while the window is
        // inactive) and toast an inactive window.
        let ui_for_bell = self.clone();
        let root_for_bell = view_type.root_widget().downgrade();
        let last_bell_toast = Cell::new(None);
        let notify_bell = move || {
            if let Some(root) = root_for_bell.upgrade() {
                ui_for_bell.ring_tab_bell(&root, &last_bell_toast);
            }
        };
        match &view_type {
            PaneLeaf::Block(view) => view.connect_bell(notify_bell),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            PaneLeaf::Shared(view) => {
                if let Some(pane) = view.terminal_pane() {
                    pane.set_event_handler(move |event| {
                        if matches!(event, jterm_gtk_view::PaneEvent::Bell) {
                            notify_bell();
                        }
                    });
                }
            }
            #[cfg(any(test, forge_legacy_renderer))]
            PaneLeaf::Vte(view) => {
                view.vte().connect_bell(move |_| notify_bell());
            }
        }

        // Activity indicator: mark the tab when its pane *outputs*. Not VTE's
        // `commit`, which is input: agents enable focus reporting, so leaving
        // their tab alone committed a focus-out report and marked it active.
        self.connect_tab_activity(&view_type, &view_type.root_widget());

        let click_gesture = GestureClick::new();
        click_gesture.set_button(GDK_BUTTON_PRIMARY as u32);
        click_gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
        self.bind_tab_rename(
            &click_gesture,
            &label,
            &strip_label,
            &custom_title,
            &private_title,
        );

        // Right-click context menu on tab button
        let right_click_gesture = GestureClick::new();
        right_click_gesture.set_button(3);
        let ui_for_ctx = self.clone();
        let strip_btn_for_ctx = strip_btn.clone();
        let tab_name_for_ctx = tab_widget_name.clone();
        right_click_gesture.connect_pressed(move |gesture, _, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);

            // NOTE: We deliberately build this menu out of plain Buttons inside a
            // Popover rather than a PopoverMenu/gio::Menu model. The GAction-based
            // dispatch (insert_action_group + "tab-ctx.*" detailed names) silently
            // fails to activate in this GTK build, so direct connect_clicked closures
            // are used instead.
            let remote_hosts: Vec<_> = ui_for_ctx
                .config
                .borrow()
                .remote_hosts
                .iter()
                .take(crate::config::MAX_REMOTE_HOSTS)
                .filter(|host| crate::config::validate_remote_host(host).is_ok())
                .cloned()
                .collect();

            let popover = gtk4::Popover::new();
            popover.add_css_class("forge-popup");
            popover.add_css_class("terminal-context-menu");
            popover.set_parent(&strip_btn_for_ctx);
            popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.set_has_arrow(false);

            let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            vbox.add_css_class("menu");

            let make_item = |label: &str| -> gtk4::Button {
                let btn = gtk4::Button::with_label(label);
                btn.set_has_frame(false);
                btn.set_halign(gtk4::Align::Fill);
                if let Some(child) = btn.child() {
                    child.set_halign(gtk4::Align::Start);
                }
                btn.add_css_class("flat");
                btn
            };

            // Rename
            {
                let item = make_item("Rename");
                let popover_c = popover.clone();
                let window_for_rename = ui_for_ctx.window.clone();
                let label_for_rename = label.clone();
                let strip_label_for_rename = strip_label.clone();
                let custom_title_for_rename = custom_title.clone();
                let private_title_for_rename = private_title.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    show_rename_dialog_with_strip(
                        &window_for_rename,
                        &label_for_rename,
                        &strip_label_for_rename,
                        custom_title_for_rename.clone(),
                        private_title_for_rename.clone(),
                    );
                });
                vbox.append(&item);
            }

            // Per-tab privacy: keep the real title in the hidden Notebook
            // header while all visible tab chrome shows a neutral label.
            {
                let private = private_title.clone();
                let item = make_item(if private.get() {
                    "Show Title Details"
                } else {
                    "Hide Title Details"
                });
                let popover_c = popover.clone();
                let ui = ui_for_ctx.clone();
                let page_name = tab_name_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    let value = !private.get();
                    if let Some(page) = notebook_page_named(&ui.notebook, &page_name) {
                        ui.set_tab_title_privacy(&page, value);
                    }
                });
                vbox.append(&item);
            }

            // Duplicate
            {
                let item = make_item("Duplicate");
                let popover_c = popover.clone();
                let ui_duplicate_ctx = ui_for_ctx.clone();
                let page_name = tab_name_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    if let Some(page) = notebook_page_named(&ui_duplicate_ctx.notebook, &page_name)
                    {
                        ui_duplicate_ctx.duplicate_tab(&page);
                    }
                });
                vbox.append(&item);
            }

            #[cfg(target_os = "linux")]
            {
                // Capture the clicked tab's selected leaf while opening the
                // menu. A replaced split must never inherit the user's click.
                let ui = ui_for_ctx.clone();
                let page = tab_name_for_ctx.clone();
                let pane = ui.shareable_pane(&page);
                let item = make_item("Share / Manage Session…");
                let popup = popover.clone();
                item.connect_clicked(move |_| {
                    popup.popdown();
                    let Some(pane) = pane.as_ref().filter(|id| ui.shareable_pane(&page).as_ref() == Some(*id)) else {
                        ui.toast_overlay.add_toast(adw::Toast::new(
                            "Reopen the menu on a live, non-private local pane with terminal sharing enabled.",
                        ));
                        return;
                    };
                    ui.open_shared_session(crate::shared_session::Action::Manage(pane));
                });
                vbox.append(&item);

                let ui = ui_for_ctx.clone();
                let item = make_item("Mirror Shared Session");
                let popup = popover.clone();
                item.connect_clicked(move |_| {
                    popup.popdown();
                    ui.open_shared_session(crate::shared_session::Action::Mirror);
                });
                vbox.append(&item);
            }

            // Mark Important
            {
                let item = make_item("Mark Important");
                let popover_c = popover.clone();
                let strip_btn_mark = strip_btn_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    if strip_btn_mark.has_css_class("tab-marked") {
                        strip_btn_mark.remove_css_class("tab-marked");
                        unsafe {
                            strip_btn_mark.set_data::<bool>("marked", false);
                        }
                    } else {
                        strip_btn_mark.add_css_class("tab-marked");
                        unsafe {
                            strip_btn_mark.set_data::<bool>("marked", true);
                        }
                    }
                });
                vbox.append(&item);
            }

            // Pin Tab
            {
                let item = make_item("Pin Tab");
                let popover_c = popover.clone();
                let strip_btn_pin = strip_btn_for_ctx.clone();
                let ui_for_pin = ui_for_ctx.clone();
                let page_name = tab_name_for_ctx.clone();
                let pin_icon_pin = pin_icon.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    let pinned = !strip_btn_pin.has_css_class("tab-pinned");
                    if !pinned {
                        strip_btn_pin.remove_css_class("tab-pinned");
                        pin_icon_pin.set_visible(false);
                    } else {
                        strip_btn_pin.add_css_class("tab-pinned");
                        pin_icon_pin.set_visible(true);
                    }
                    unsafe {
                        strip_btn_pin.set_data::<bool>("pinned", pinned);
                    }
                    if let Some(page) = notebook_page_named(&ui_for_pin.notebook, &page_name) {
                        UiState::set_tab_page_pinned(&page, pinned);
                        ui_for_pin.reorder_pinned_first();
                    }
                });
                vbox.append(&item);
            }

            // Close
            {
                let item = make_item("Close");
                let popover_c = popover.clone();
                let ui_close_ctx = ui_for_ctx.clone();
                let page_name = tab_name_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    if let Some(page) = notebook_page_named(&ui_close_ctx.notebook, &page_name) {
                        ui_close_ctx.remove_tab_by_widget(&page);
                    }
                });
                vbox.append(&item);
            }

            // New Tab
            {
                let item = make_item("New Tab");
                let popover_c = popover.clone();
                let ui_new_ctx = ui_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_new_ctx.execute_action(Action::NewTab);
                });
                vbox.append(&item);
            }

            // Close Selected Tabs (only if there are selected tabs)
            if !ui_for_ctx.selected_tabs.borrow().is_empty() {
                let item = make_item("Close Selected Tabs");
                let popover_c = popover.clone();
                let ui_close_selected = ui_for_ctx.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_close_selected.close_selected_tabs();
                });
                vbox.append(&item);
            }

            // Remote connect items
            for h in &remote_hosts {
                let name = jterm_core::review_input::safe_inline_display(&h.name, 256);
                let item = make_item(&format!("Remote: {name}"));
                let popover_c = popover.clone();
                let ui_remote = ui_for_ctx.clone();
                let host = h.clone();
                item.connect_clicked(move |_| {
                    popover_c.popdown();
                    ui_remote.connect_remote(&host);
                });
                vbox.append(&item);
            }

            crate::block_view::history_archive::append_menu_items(
                &vbox,
                &popover,
                &ui_for_ctx.window,
                &ui_for_ctx.config.borrow(),
            );
            popover.set_child(Some(&crate::context_menu::scrolled_content(
                &vbox,
                &strip_btn_for_ctx,
            )));

            // Clean up the parent reference when the popover closes
            popover.connect_closed(move |p| {
                p.unparent();
            });

            popover.popup();
        });
        strip_btn.add_controller(right_click_gesture);

        // Close icon click: use a capture-phase gesture on the ToggleButton so we
        // intercept the press before the button's own toggle handler.
        let close_gesture = GestureClick::new();
        close_gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ui_for_strip_close = self.clone();
        let page_name_for_strip_close = tab_widget_name.clone();
        let close_icon_for_hit = strip_close_icon.clone();
        let strip_btn_for_close = strip_btn.clone();
        close_gesture.connect_pressed(move |gesture, _n, x, y| {
            // Check if the click landed on the close icon area
            let btn_widget = strip_btn_for_close.upcast_ref::<gtk4::Widget>();
            let icon_widget = close_icon_for_hit.upcast_ref::<gtk4::Widget>();
            let point = gtk4::graphene::Point::new(x as f32, y as f32);
            if let Some(mapped) = btn_widget.compute_point(icon_widget, &point) {
                let ix = mapped.x() as f64;
                let iy = mapped.y() as f64;
                let w = icon_widget.width() as f64;
                let h = icon_widget.height() as f64;
                if ix >= 0.0 && iy >= 0.0 && ix <= w && iy <= h {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    if let Some(page) = notebook_page_named(
                        &ui_for_strip_close.notebook,
                        &page_name_for_strip_close,
                    ) {
                        ui_for_strip_close.remove_tab_by_widget(&page);
                    }
                }
            }
        });
        strip_btn.add_controller(close_gesture);

        // Multi-select click handler: supports Ctrl+Click (toggle), Shift+Click (range), plain click (normal)
        let ui_for_select = self.clone();
        let tab_name_for_select = tab_widget_name.clone();
        let notebook_for_select = self.notebook.clone();

        click_gesture.connect_pressed(move |gesture, n_press, _, _| {
            if n_press != 1 {
                return; // Only handle single press
            }

            let event_state = gesture.current_event_state();
            let has_ctrl = event_state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
            let has_shift = event_state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);

            if has_ctrl {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                ui_for_select.toggle_tab_selection(&tab_name_for_select);
            } else if has_shift {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                // Find the last selected tab or current tab
                let selected = ui_for_select.selected_tabs.borrow();
                let from_name = if let Some(last) = selected.last() {
                    last.clone()
                } else {
                    // Use currently active tab
                    if let Some(page) = notebook_for_select.current_page() {
                        if let Some(page_widget) = notebook_for_select.nth_page(Some(page)) {
                            page_widget.widget_name().to_string()
                        } else {
                            tab_name_for_select.clone()
                        }
                    } else {
                        tab_name_for_select.clone()
                    }
                };
                drop(selected);
                ui_for_select.select_tab_range(&from_name, &tab_name_for_select);
            }
        });
        let ui_for_release = self.clone();
        let tab_name_for_release = tab_widget_name.clone();
        click_gesture.connect_released(move |gesture, n_press, _, _| {
            if n_press != 1 {
                return;
            }
            let modifiers = gesture.current_event_state();
            if modifiers.intersects(
                gtk4::gdk::ModifierType::CONTROL_MASK | gtk4::gdk::ModifierType::SHIFT_MASK,
            ) {
                return;
            }
            ui_for_release.activate_tab_named(&tab_name_for_release);
        });
        strip_btn.add_controller(click_gesture);

        // A ToggleButton flips its own `active` state when clicked (on release),
        // which fights the notebook-driven selection: clicking a tab would set
        // it active via switch-page, then the release toggle would clear it,
        // dropping the :checked styling. Re-assert the correct state after the
        // click settles. Only real clicks need this repair: listening to
        // `toggled` also queues full-strip rescans for programmatic selection
        // changes on every Ctrl+PageUp/Down switch.
        let ui_for_click_repair = self.clone();
        strip_btn.connect_clicked(move |_| {
            let ui_for_idle = ui_for_click_repair.clone();
            glib::idle_add_local_once(move || {
                ui_for_idle.sync_tab_strip_active(None);
            });
        });

        self.install_tab_drag_drop(&strip_btn);
        self.install_tab_width_resize(&strip_btn);

        // Insert strip button at the correct position
        if page_num as i32 >= self.tab_strip.observe_children().n_items() as i32 {
            self.tab_strip.append(&strip_btn);
        } else {
            // Insert before the sibling at page_num position
            let mut child = self.tab_strip.first_child();
            for _ in 0..page_num {
                child = child.and_then(|c| c.next_sibling());
            }
            if let Some(sibling) = child {
                strip_btn.insert_before(&self.tab_strip, Some(&sibling));
            } else {
                self.tab_strip.append(&strip_btn);
            }
        }

        // Size the new button for the active placement (sidebar vs top bar)
        self.apply_strip_btn_placement(&strip_btn);
        self.apply_tab_filter(self.tab_search_entry.text().as_str());

        // Deactivate all other strip buttons
        self.sync_tab_strip_active(replacement.is_none().then_some(page_num));
        self.sync_tab_bar_visibility();

        if replacement.is_none() {
            view_type.grab_focus();
        }
        view_type
    }

    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    pub(super) fn connect_shared_pane(&self, view: &super::shared_terminal::SharedPane) {
        let Some(pane) = view.terminal_pane() else {
            return;
        };
        // A quiet editor may have published its last title before focus moved
        // to this split. Do not wait for another byte of terminal output.
        let ui_for_focus = self.clone();
        let root_for_focus = view.root().downgrade();
        view.focus_widget().connect_has_focus_notify(move |widget| {
            if widget.has_focus() {
                if let Some(root) = root_for_focus.upgrade() {
                    ui_for_focus.update_shared_tab_title(&root);
                }
            }
        });
        let root = view.root().downgrade();
        let ui = self.clone();
        let pending = Rc::new(Cell::new(false));
        let last_bell = Cell::new(None);
        pane.set_event_handler(move |event| {
            let Some(root) = root.upgrade() else { return };
            match event {
                jterm_gtk_view::PaneEvent::Output => {
                    if !pending.get() {
                        ui.update_shared_tab_title(&root);
                    }
                    ui.note_tab_activity(&root, &pending);
                }
                jterm_gtk_view::PaneEvent::TitleChanged(_) => ui.update_shared_tab_title(&root),
                jterm_gtk_view::PaneEvent::Bell => ui.ring_tab_bell(&root, &last_bell),
                jterm_gtk_view::PaneEvent::Exited(status) => {
                    ui.show_pty_exit_tail(status.tail);
                    ui.handle_terminal_exited_with_code(&root, Some(status.code))
                }
            }
        });
    }

    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    fn update_shared_tab_title(&self, root: &gtk4::Widget) {
        let Some(tab_num) = tab_num_for_widget(root) else {
            return;
        };
        let Some(page) = notebook_page_named(&self.notebook, &root.widget_name()) else {
            return;
        };
        self.refresh_pane_headers_for(&page);
        let Some(leaf) = PaneNode::from_widget(&page).and_then(|node| node.active_leaf()) else {
            return;
        };
        if &leaf.root_widget() == root {
            self.show_active_leaf_title(&page, tab_num, &leaf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display"]
    fn duplicate_tab_uses_source_mode_and_privacy_without_replaying_its_launch() {
        use crate::config::{Config, TerminalMode};

        gtk4::init().expect("GTK display");
        let notebook = gtk4::Notebook::new();
        let view = VteTerminalView::new(
            Rc::new(RefCell::new(Config::safe_defaults())),
            &["/bin/true".to_string()],
            Some("/tmp"),
            None,
            &[],
            Vec::new(),
            None,
        );
        let leaf = PaneLeaf::Vte(Rc::new(view));
        let page = leaf.root_widget();
        leaf.attach_to(&page);
        leaf.set_session_id("original");
        set_tab_private_title(&page, true);
        set_tab_custom_title(&page, true);
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        header.append(&Label::new(Some("Project")));
        notebook.append_page(&page, Some(&header));
        let other = Label::new(Some("other"));
        notebook.append_page(&other, None::<&gtk4::Widget>);
        notebook.set_current_page(Some(1));

        let launch = duplicate_tab_launch(&notebook, &page, &TerminalMode::Block).unwrap();
        assert_eq!(launch.terminal_mode, TerminalMode::Vte);
        assert_eq!(launch.tab_name.as_deref(), Some("Project"));
        assert!(launch.private_title);
        assert!(launch.session_id.is_none());
        assert!(launch.initial_commands.as_slice().is_empty());
        assert!(launch.argv_override.is_none() && launch.task.is_none() && launch.remote.is_none());

        notebook.remove_page(Some(0));
        assert!(duplicate_tab_launch(&notebook, &page, &TerminalMode::Block).is_none());
        let _ = PaneLeaf::detach_from(&page);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn process_badge_visibility_tracks_only_actual_process_state() {
        gtk4::init().expect("GTK display");
        let label = Label::new(None);
        label.set_visible(false);
        let changes = Rc::new(RefCell::new(Vec::new()));
        let observed = changes.clone();
        label.connect_notify_local(Some("visible"), move |label, _| {
            observed.borrow_mut().push(label.is_visible());
        });

        update_tab_process_label(&label, None);
        update_tab_process_label(&label, Some("vim"));
        update_tab_process_label(&label, Some("vim"));
        assert_eq!(label.text(), "vim");
        update_tab_process_label(&label, None);
        update_tab_process_label(&label, None);

        assert!(label.text().is_empty());
        assert_eq!(changes.borrow().as_slice(), &[true, false]);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn closed_terminal_callbacks_cannot_retarget_a_promoted_sibling_or_new_tab() {
        gtk4::init().expect("GTK display");
        let notebook = gtk4::Notebook::new();
        let a = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
        let b = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
        a.set_widget_name("tab-1");
        b.set_widget_name("tab-1");
        let split = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        split.set_start_child(Some(&a));
        split.set_end_child(Some(&b));
        notebook.append_page(&split, None::<&gtk4::Widget>);
        assert!(terminal_target_is_attached(&notebook, None, &a));
        assert!(terminal_target_is_attached(&notebook, None, &b));
        split.set_start_child(None::<&gtk4::Widget>);
        split.set_end_child(None::<&gtk4::Widget>);
        notebook.remove_page(Some(0));
        notebook.append_page(&b, None::<&gtk4::Widget>);
        assert!(!terminal_target_is_attached(&notebook, None, &a));
        assert!(terminal_target_is_attached(&notebook, None, &b));
        notebook.remove_page(Some(0));
        let replacement = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
        replacement.set_widget_name("tab-1");
        notebook.append_page(&replacement, None::<&gtk4::Widget>);
        assert!(!terminal_target_is_attached(&notebook, None, &b));
        assert!(terminal_target_is_attached(&notebook, None, &replacement));
        let original = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
        original.downcast_ref::<gtk4::Box>().unwrap().append(&a);
        let zoomed = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
        assert!(terminal_target_is_attached(
            &notebook,
            Some((&original, &zoomed)),
            &a
        ));
        assert!(terminal_target_is_attached(
            &notebook,
            Some((&original, &zoomed)),
            &zoomed
        ));
        assert!(!terminal_target_is_attached(&notebook, None, &a));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn failed_remote_launch_diagnostics_never_mark_the_attempt_connected() {
        gtk4::init().expect("GTK display");
        let context = glib::MainContext::default();
        let _guard = context.acquire().expect("own GTK main context");
        for fail in [true, false] {
            let argv = if fail {
                vec!["/forge-test/nonexistent-ssh".to_string()]
            } else {
                vec!["/bin/sh".into(), "-c".into(), "printf remote-output".into()]
            };
            let view = Rc::new(VteTerminalView::new(
                Rc::new(RefCell::new(crate::config::Config::safe_defaults())),
                &argv,
                Some("/tmp"),
                None,
                &[],
                Vec::new(),
                None,
            ));
            let leaf = PaneLeaf::Vte(view.clone());
            let statuses = Rc::new(RefCell::new(Vec::new()));
            let observed = statuses.clone();
            connect_remote_launch_status(&leaf, move |status| observed.borrow_mut().push(status));
            let output_seen = Rc::new(Cell::new(false));
            let output_callback = output_seen.clone();
            view.vte()
                .connect_contents_changed(move |_| output_callback.set(true));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while (!output_seen.get() || statuses.borrow().is_empty())
                && std::time::Instant::now() < deadline
            {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(
                output_seen.get(),
                "exercise actual VTE output, including the launch diagnostic"
            );
            let statuses = statuses.borrow();
            assert_eq!(statuses.len(), 1, "one outcome for this attempt");
            if fail {
                assert!(
                    matches!(statuses[0], ConnStatus::Disconnected),
                    "locally rendered launch failure is not remote connection evidence"
                );
            } else {
                assert!(
                    matches!(statuses[0], ConnStatus::Connected),
                    "actual child output still marks the attempt connected"
                );
            }
        }

        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        {
            let failed = super::super::shared_terminal::SharedPane::failed(
                &crate::config::Config::safe_defaults(),
                &["/forge-test/nonexistent-ssh".to_string()],
                "remote transport could not start",
            );
            let statuses = Rc::new(RefCell::new(Vec::new()));
            let observed = statuses.clone();
            connect_remote_launch_status(&PaneLeaf::Shared(failed), move |status| {
                observed.borrow_mut().push(status);
            });
            assert!(matches!(
                statuses.borrow().as_slice(),
                [ConnStatus::Disconnected]
            ));
        }
    }

    /// VTE's `commit` is the *input* signal: agents enable focus reporting,
    /// so a tab hooked to it went "active" the moment the user left it, while
    /// a background agent that really streamed output never marked. Tab
    /// activity must come from the panes' output activity instead.
    #[test]
    fn tab_activity_is_fed_by_output_not_by_vte_input() {
        let input_signal = concat!("connect_", "commit");
        for (file, source) in [
            ("tabs.rs", include_str!("tabs.rs")),
            ("panes.rs", include_str!("panes.rs")),
            ("tab_strip.rs", include_str!("tab_strip.rs")),
        ] {
            assert!(
                !source.contains(input_signal),
                "{file} hooks tab chrome to VTE input"
            );
        }
    }

    /// claude and codex send `OSC 0 ;` (an empty title) on exit. Dropping it
    /// left "✳ Claude Code" on the tab long after the agent was gone.
    #[test]
    fn an_empty_osc_title_restores_the_default_tab_label() {
        assert_eq!(
            tab_label_for_osc_title("", "2: ~/projects", false).as_deref(),
            Some("2: ~/projects")
        );
        assert_eq!(
            tab_label_for_osc_title("✳ Claude Code", "2: ~/projects", false).as_deref(),
            Some("✳ Claude Code")
        );
        assert_eq!(tab_label_for_osc_title("", "2: ~/projects", true), None);
        assert_eq!(tab_label_for_osc_title("vim", "2: ~/projects", true), None);
        assert_eq!(tab_label_for_osc_title("JVide · .env", "cwd", true), None);
        assert_eq!(
            tab_label_for_osc_title("JVide [+] · .env", "cwd", false).as_deref(),
            Some("JVide")
        );
        assert_eq!(pane_tab_title("JVide · id_rsa", "new cwd"), "JVide");
    }

    #[test]
    fn plain_enter_and_space_activate_focused_tab_buttons() {
        for key in [Key::Return, Key::KP_Enter, Key::space] {
            assert!(is_plain_tab_activation_key(key, ModifierType::empty()));
            assert!(is_plain_tab_activation_key(key, ModifierType::LOCK_MASK));
        }
    }

    #[test]
    fn modified_or_unrelated_keys_do_not_activate_tab_buttons() {
        for modifiers in [
            ModifierType::CONTROL_MASK,
            ModifierType::SHIFT_MASK,
            ModifierType::ALT_MASK,
            ModifierType::SUPER_MASK,
        ] {
            assert!(!is_plain_tab_activation_key(Key::Return, modifiers));
        }
        assert!(!is_plain_tab_activation_key(Key::a, ModifierType::empty()));
    }

    /// Regression guard for the mode a managed remote tab launches with. A
    /// remote pane must stay Block under every configured `terminal_mode` —
    /// Unified records no `BlockData`, saves no history and restores none, and
    /// reconnect reads exactly that. The mode decided here is the one
    /// `TermView::new` selects its backend from, so "Block here" means "Block
    /// rendered".
    #[test]
    fn managed_remote_tabs_stay_block_under_every_configured_mode() {
        use crate::config::TerminalMode;

        for configured in [
            TerminalMode::Block,
            TerminalMode::Chat,
            TerminalMode::Vte,
            TerminalMode::Unified,
        ] {
            let launched = remote_tab_terminal_mode(&configured);
            assert_eq!(launched, TerminalMode::Block);
            assert!(!launched.is_unified());
        }
        // The other half of the invariant: only `Unified` selects the Unified
        // backend, so nothing else can convert a Block-pinned pane.
        assert!(TerminalMode::Unified.is_unified());
        assert!(!TerminalMode::Block.is_unified());
        assert!(!TerminalMode::Vte.is_unified());
    }
}
