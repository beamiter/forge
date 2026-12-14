//! Typed terminal-pane leaf shared by Block and conventional VTE tabs.
//!
//! The GTK widget tree is a rendering detail; callers should not need to know
//! whether a pane root owns a structured `TermView` or a conventional
//! `VteTerminalView` just to get its live terminal, focus it, or retain the
//! controller on a widget. This is the first step toward a native Block-pane
//! model without introducing Relm4 or enabling unsafe Block splits prematurely.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk4::glib::prelude::ObjectExt;
use gtk4::prelude::*;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;

use crate::block_view::TermView;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
use crate::terminal::{focus_terminal, VteTerminalView};

const PANE_LEAF_DATA_KEY: &str = "terminal-view-type";
const PANE_SESSION_ID_DATA_KEY: &str = "terminal-session-id";
const PANE_REMOTE_DATA_KEY: &str = "terminal-remote-pane";
const PANE_REMOTE_NAME_DATA_KEY: &str = "terminal-managed-remote-name";
const PANE_REMOTE_SESSION_ID_DATA_KEY: &str = "terminal-managed-remote-session-id";
const PANE_FOCUS_SERIAL_DATA_KEY: &str = "terminal-pane-focus-serial";
const PANE_TASK_ROLE_DATA_KEY: &str = "terminal-agent-task-role";
const PANE_TASK_SESSION_ID_DATA_KEY: &str = "terminal-agent-task-session-id";
static NEXT_PANE_FOCUS_SERIAL: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) enum PaneLeaf {
    Block(Rc<TermView>),
    #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
    Vte(Rc<VteTerminalView>),
    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    Shared(Rc<super::shared_terminal::SharedPane>),
}

impl PaneLeaf {
    /// Root widget inserted into a Notebook page or Paned leaf.
    pub(crate) fn root_widget(&self) -> gtk4::Widget {
        match self {
            Self::Block(view) => view.widget(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.widget(),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.root().clone(),
        }
    }

    /// The live, input-capable VTE owned by this pane.
    ///
    /// Finished Block snapshots contain additional read-only VTE widgets, so
    /// generic widget-tree traversal cannot reliably identify this terminal.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn terminal(&self) -> Option<&Terminal> {
        match self {
            #[cfg(any(test, forge_legacy_renderer))]
            Self::Block(view) => view.legacy_terminal(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => Some(view.vte()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(_) => None,
        }
    }

    pub(crate) fn focus_widget(&self) -> gtk4::Widget {
        match self {
            Self::Block(view) => view.focus_widget(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.vte().clone().upcast(),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.focus_widget(),
        }
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn local_reference_text_at(
        &self,
        screen: &gtk4::TextView,
        x: f64,
        y: f64,
    ) -> Option<(String, usize)> {
        match self {
            Self::Block(view) => view.local_reference_text_at(screen, x, y),
            #[cfg(target_os = "linux")]
            Self::Shared(view) => {
                let pane = view.terminal_pane()?;
                if pane.screen() != screen {
                    return None;
                }
                pane.local_reference_text_at(x, y)
            }
            #[cfg(any(test, not(target_os = "linux")))]
            Self::Vte(_) => None,
        }
    }

    pub(crate) fn working_directory(&self) -> Option<String> {
        match self {
            Self::Block(view) => {
                #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
                if let Some(terminal) = view.legacy_terminal() {
                    return crate::terminal::terminal_working_directory(terminal);
                }
                // A remote OSC 7 path may be useful to the block's display,
                // but starting a local shell requires the local child's cwd.
                crate::process::process_cwd(view.pid_i32())
            }
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => crate::terminal::terminal_working_directory(view.vte()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.working_directory(),
        }
    }

    pub(crate) fn reported_directory_uri(&self) -> Option<String> {
        match self {
            Self::Block(view) => view.reported_directory_uri(),
            #[cfg(any(test, forge_legacy_renderer))]
            Self::Vte(view) => {
                use vte4::TerminalExt;
                view.vte()
                    .current_directory_uri()
                    .map(|uri| uri.to_string())
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.terminal_pane()?.reported_directory_uri(),
        }
    }

    pub(crate) fn window_title(&self) -> Option<String> {
        match self {
            Self::Block(view) => view.window_title(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => {
                use vte4::TerminalExt;
                view.vte().window_title().map(|title| title.to_string())
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.terminal_pane()?.window_title(),
        }
    }

    pub(crate) fn grid_size(&self) -> (u16, u16) {
        match self {
            Self::Block(view) => view.child_grid_size(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => {
                use vte4::TerminalExt;
                let dimension = |count: i64| count.clamp(0, i64::from(u16::MAX)) as u16;
                (
                    dimension(view.vte().column_count()),
                    dimension(view.vte().row_count()),
                )
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.terminal_pane().map_or((0, 0), |pane| pane.grid_size()),
        }
    }

    pub(crate) fn input_generation(&self) -> Option<(u64, u64)> {
        match self {
            Self::Block(view) => Some(view.path_drop_generation()),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(_) => None,
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.terminal_pane().map(|pane| (pane.input_revision(), 0)),
        }
    }

    /// This pane's status strip, shown only while its tab is split.
    pub(crate) fn pane_header(&self) -> &super::PaneHeader {
        match self {
            Self::Block(view) => view.pane_header(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.pane_header(),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.header(),
        }
    }

    /// Wire this pane for rearranging: its header becomes a drag handle
    /// carrying the pane's session id, and the whole leaf becomes a drop zone.
    ///
    /// Session ids, not indices or tab numbers, cross the drag boundary: both
    /// of those shift when an unrelated pane or tab closes mid-drag.
    /// The drag closure resolves the leaf from a weak root reference instead of
    /// capturing it. A strong capture would form
    /// `root -> controller -> PaneLeaf -> view -> root` and pin the pane's PTY
    /// and scrollback for the life of the process.
    pub(crate) fn install_pane_drag(&self, on_drop: impl Fn(&str) -> bool + 'static) {
        let root = self.root_widget();
        let source_root = root.downgrade();
        self.pane_header()
            .install_drag_source(move || Self::from_widget(&source_root.upgrade()?)?.session_id());
        super::pane_header::install_pane_drop_target(&root, on_drop);
    }

    /// Make the four outer edges of this leaf accept a single-pane tab.
    ///
    /// The closure receives only stable identities and a pure direction. It
    /// resolves both widgets again at drop time before any GTK reparenting.
    pub(crate) fn install_tab_split_drop(
        &self,
        on_drop: impl Fn(&str, super::pane_dnd::SplitDropZone) -> bool + 'static,
    ) {
        super::pane_header::install_tab_split_drop_target(&self.root_widget(), on_drop);
    }

    /// Focus the actual live surface rather than the first VTE found in the tree.
    pub(crate) fn grab_focus(&self) {
        self.mark_active();
        match self {
            Self::Block(view) => view.grab_focus(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => focus_terminal(view.vte()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => {
                view.focus_widget().grab_focus();
            }
        }
    }

    /// Whether `widget` is this leaf root or one of its descendants.
    ///
    /// Block panes contain focusable finished-block VTEs and other controls in
    /// addition to their live input VTE. Directional pane navigation must treat
    /// focus on any of those descendants as focus belonging to the Block pane.
    pub(crate) fn owns_widget(&self, widget: &gtk4::Widget) -> bool {
        let root = self.root_widget();
        *widget == root || widget.is_ancestor(&root)
    }

    pub(crate) fn focus_serial(&self) -> u64 {
        let root = self.root_widget();
        unsafe {
            root.data::<std::cell::Cell<u64>>(PANE_FOCUS_SERIAL_DATA_KEY)
                .map(|serial| serial.as_ref().get())
                .unwrap_or(0)
        }
    }

    pub(super) fn mark_active(&self) {
        let serial = NEXT_PANE_FOCUS_SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = self.root_widget();
        unsafe {
            if let Some(stored) = root.data::<std::cell::Cell<u64>>(PANE_FOCUS_SERIAL_DATA_KEY) {
                stored.as_ref().set(serial);
            }
        }
    }

    /// Insert bytes into the pane's live input surface without submitting a
    /// trailing newline. Palettes and workflows use this review-first path for
    /// both terminal backends.
    #[must_use = "Block-mode PTY input may be rejected by bounded backpressure"]
    pub(crate) fn write_input(&self, data: &[u8]) -> Result<(), crate::pty::PtyWriteError> {
        match self {
            Self::Block(view) => view.write_input(data),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => {
                view.write_input(data);
                Ok(())
            }
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view
                .terminal_pane()
                .ok_or(crate::pty::PtyWriteError::ImmediateUnavailable)?
                .write_input(data.to_vec())
                .map_err(|_| crate::pty::PtyWriteError::ImmediateUnavailable),
        }
    }

    /// Insert one command for review without submitting it. Unlike the generic
    /// input path, this rejects all terminal control characters so a history,
    /// workflow, file name, or model response cannot smuggle Enter into the PTY.
    pub(crate) fn write_review_input(&self, text: &str) -> Result<(), String> {
        let text = jterm_core::review_input::validate(text).map_err(|error| error.to_string())?;
        self.write_input(text.as_bytes())
            .map_err(|error| error.to_string())
    }

    pub(crate) fn block_view(&self) -> Option<Rc<TermView>> {
        match self {
            Self::Block(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// The mounted leaf owns the mode, independently of the new-tab setting.
    pub(crate) fn presentation(&self) -> crate::config::TerminalMode {
        match self {
            Self::Block(view) => view.terminal_mode(),
            _ => crate::config::TerminalMode::Vte,
        }
    }

    /// `(pty master fd, shell pid)` used for foreground-process inspection.
    /// Block mode owns an `OwnedPty`, while conventional mode lets VTE own it;
    /// keeping that distinction here prevents feature code from accidentally
    /// asking the Block live VTE for a PTY it does not own.
    pub(crate) fn process_probe(&self) -> (i32, i32) {
        match self {
            Self::Block(view) => (view.pty_fd_i32(), view.pid_i32()),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => (view.pty_fd_i32(), view.pid_i32()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => (
                -1,
                view.terminal_pane()
                    .and_then(|pane| pane.runtime())
                    .and_then(|runtime| runtime.child_pid())
                    .unwrap_or_default(),
            ),
        }
    }

    pub(crate) fn matches_vim_source(
        &self,
        invocation: &jterm_core::vim9::Vim9ShellInvocation,
    ) -> bool {
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let Self::Shared(view) = self {
            return view.matches_vim_source(invocation);
        }
        invocation.matches_pty(self.process_probe().0)
    }

    /// Persist the per-pane session identity on the actual leaf root. Split
    /// descendants cannot all be represented by the tab-number keyed map.
    pub(crate) fn set_session_id(&self, session_id: &str) {
        unsafe {
            self.root_widget()
                .set_data::<String>(PANE_SESSION_ID_DATA_KEY, session_id.to_owned());
        }
    }

    pub(crate) fn session_id(&self) -> Option<String> {
        unsafe {
            self.root_widget()
                .data::<String>(PANE_SESSION_ID_DATA_KEY)
                .map(|value| value.as_ref().clone())
        }
    }

    /// Mark the process hosted by this exact leaf as a remote connection.
    ///
    /// A tab may later be split, at which point tab-level connection metadata is
    /// no longer enough to tell the remote primary from a local sibling. Keeping
    /// the bit on the leaf lets structural operations avoid moving a controller
    /// whose reconnect callbacks are intentionally bound to its original tab.
    pub(crate) fn set_remote(&self, remote: bool) {
        unsafe {
            self.root_widget()
                .set_data::<bool>(PANE_REMOTE_DATA_KEY, remote);
        }
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        if let Self::Vte(view) = self {
            view.set_organism_local(!remote);
        }
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let Self::Shared(view) = self {
            if remote {
                view.root().add_css_class("eva-remote-surface");
            } else {
                view.root().remove_css_class("eva-remote-surface");
            }
        }
    }

    pub(crate) fn is_remote(&self) -> bool {
        Self::widget_is_remote(&self.root_widget())
    }

    pub(crate) fn widget_is_remote(widget: &gtk4::Widget) -> bool {
        unsafe {
            widget
                .data::<bool>(PANE_REMOTE_DATA_KEY)
                .is_some_and(|value| *value.as_ref())
        }
    }

    /// Record the stable configuration identifier for a managed remote pane.
    /// Window snapshots persist this name instead of the mutable ssh/docker
    /// argv, then resolve it against the current validated configuration.
    pub(crate) fn set_managed_remote_name(&self, name: &str) {
        unsafe {
            self.root_widget()
                .set_data::<String>(PANE_REMOTE_NAME_DATA_KEY, name.to_owned());
        }
    }

    pub(crate) fn managed_remote_name(&self) -> Option<String> {
        unsafe {
            self.root_widget()
                .data::<String>(PANE_REMOTE_NAME_DATA_KEY)
                .map(|value| value.as_ref().clone())
        }
    }

    /// The remote jsh can publish a newer resumable session id after launch.
    /// Keep it on the concrete pane so later tab moves do not sever it from the
    /// remote profile metadata used by snapshotting.
    pub(crate) fn set_managed_remote_session_id(&self, session_id: &str) {
        unsafe {
            self.root_widget()
                .set_data::<String>(PANE_REMOTE_SESSION_ID_DATA_KEY, session_id.to_owned());
        }
    }

    pub(crate) fn managed_remote_session_id(&self) -> Option<String> {
        unsafe {
            self.root_widget()
                .data::<String>(PANE_REMOTE_SESSION_ID_DATA_KEY)
                .map(|value| value.as_ref().clone())
        }
    }

    /// Mark this leaf as hosting a native agent task terminal (the codex CLI
    /// or a validation rerun). Task terminals exist only at runtime: their
    /// task metadata is never persisted, so session snapshots exclude the
    /// whole tab instead of restoring a stray shell inside the task worktree.
    pub(crate) fn set_task_role(&self, role: crate::agent_task::TaskTerminalRole) {
        unsafe {
            self.root_widget()
                .set_data::<crate::agent_task::TaskTerminalRole>(PANE_TASK_ROLE_DATA_KEY, role);
        }
    }

    pub(crate) fn task_role(&self) -> Option<crate::agent_task::TaskTerminalRole> {
        unsafe {
            self.root_widget()
                .data::<crate::agent_task::TaskTerminalRole>(PANE_TASK_ROLE_DATA_KEY)
                .map(|value| *value.as_ref())
        }
    }

    /// Stable synthetic session identity binding this pane to its task in the
    /// task manager (`forge-<pid>-<pane_serial>`). `None` for ordinary panes.
    pub(crate) fn set_task_session_id(&self, session_id: &str) {
        unsafe {
            self.root_widget()
                .set_data::<String>(PANE_TASK_SESSION_ID_DATA_KEY, session_id.to_owned());
        }
    }

    pub(crate) fn task_session_id(&self) -> Option<String> {
        unsafe {
            self.root_widget()
                .data::<String>(PANE_TASK_SESSION_ID_DATA_KEY)
                .map(|value| value.as_ref().clone())
        }
    }

    pub(crate) fn restorable_command(&self) -> Option<Vec<String>> {
        let (pty_fd, shell_pid) = self.process_probe();
        crate::process::restorable_command(pty_fd, shell_pid)
    }

    /// Observe SSH at the real process boundary, including provenance-checked
    /// jsh deployment launchers that a generic restorable-command probe cannot
    /// safely reconstruct.
    pub(crate) fn observed_ssh_command(&self) -> Option<crate::process::ObservedSshCommand> {
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let Self::Shared(view) = self {
            return view
                .terminal_pane()?
                .runtime()?
                .inspect_child(crate::process::observed_ssh_command_via_stat);
        }
        let (pty_fd, shell_pid) = self.process_probe();
        crate::process::observed_ssh_command(pty_fd, shell_pid)
    }

    pub(crate) fn foreground_process_name(&self) -> Option<String> {
        Self::foreground_name_for_pty(self.process_probe())
    }

    pub(super) fn foreground_name_for_pty((pty_fd, shell_pid): (i32, i32)) -> Option<String> {
        crate::process::foreground_process_name(pty_fd, shell_pid)
            .map(|name| jterm_core::review_input::safe_inline_display(&name, 256))
    }

    pub(crate) fn child_cleanup(&self) -> Option<crate::gtk_process::ChildDrain> {
        match self {
            Self::Block(view) => Some(view.child_lifecycle().into()),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.child_cleanup(),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.child_cleanup(),
        }
    }

    pub(crate) fn close_blocker(&self) -> Option<String> {
        match self {
            Self::Block(view) => self
                .foreground_process_name()
                .or_else(|| view.close_blocker()),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.close_blocker(self.foreground_process_name()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.close_blocker(),
        }
    }

    pub(crate) fn withdrawal_work_probe(&self) -> Box<dyn Fn() -> bool> {
        match self {
            Self::Block(view) => view.withdrawal_work_probe(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => crate::gtk_process::vte_withdrawal_work_probe(view.vte()),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.withdrawal_work_probe(),
        }
    }

    /// Terminate this leaf's shell and everything in its PTY session through
    /// the backend-neutral process teardown path.
    ///
    /// Each backend terminates its own child lifecycle, which knows who reaps
    /// that child: the application's owned reaper for normal Block and VTE
    /// children; an exceptional pre-watch unwind remains separate. Repeated calls are no-ops, so a pane
    /// closed explicitly and then dropped tears down only once.
    pub(crate) fn kill(&self) {
        if let (Some(window), Some(child)) = (
            self.root_widget()
                .root()
                .and_then(|root| root.downcast::<gtk4::Window>().ok()),
            self.child_cleanup(),
        ) {
            crate::gtk_process::retain_children(&window, vec![child]);
        }
        match self {
            // Block mode also owns a dedicated PTY input worker. Route teardown
            // through TermView so the channel and cloned master fd close before
            // the escalation ladder starts.
            Self::Block(view) => view.kill(),
            #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
            Self::Vte(view) => view.kill(),
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            Self::Shared(view) => view.stop(),
        }
    }

    /// Store the typed controller on its GTK leaf root. Keeping the unsafe GTK
    /// object-data boundary here prevents feature code from repeating raw pointer
    /// access and accidentally using different data keys or types.
    pub(crate) fn attach_to(&self, widget: &gtk4::Widget) {
        unsafe {
            widget.set_data::<Self>(PANE_LEAF_DATA_KEY, self.clone());
            widget.set_data::<std::cell::Cell<u64>>(
                PANE_FOCUS_SERIAL_DATA_KEY,
                std::cell::Cell::new(0),
            );
        }
        let root = widget.downgrade();
        self.focus_widget()
            .connect_has_focus_notify(move |terminal| {
                if terminal.has_focus() {
                    let Some(root) = root.upgrade() else {
                        return;
                    };
                    let serial = NEXT_PANE_FOCUS_SERIAL.fetch_add(1, Ordering::Relaxed);
                    unsafe {
                        if let Some(stored) =
                            root.data::<std::cell::Cell<u64>>(PANE_FOCUS_SERIAL_DATA_KEY)
                        {
                            stored.as_ref().set(serial);
                        }
                    }
                }
            });
    }

    /// Release the strong controller stored on a leaf root before that widget is
    /// permanently removed from the pane tree.
    ///
    /// The root is also owned by the controller, so leaving the qdata attached
    /// after unparenting would form `root -> PaneLeaf -> controller -> root` and
    /// keep the PTY, callbacks, and finished Block widgets alive indefinitely.
    /// Temporary reparenting (split moves and zoom) must not call this method.
    pub(crate) fn detach_from(widget: &gtk4::Widget) -> Option<Self> {
        unsafe { widget.steal_data::<Self>(PANE_LEAF_DATA_KEY) }
    }

    /// Recover a directly attached pane leaf from a GTK root widget.
    ///
    /// Split roots are `Paned` containers and intentionally return `None`; focus
    /// and navigation code can then select a concrete child leaf geometrically.
    pub(crate) fn from_widget(widget: &gtk4::Widget) -> Option<Self> {
        unsafe {
            widget
                .data::<Self>(PANE_LEAF_DATA_KEY)
                .map(|pointer| pointer.as_ref().clone())
        }
    }
}
