//! Application-side execution for the agent Tasks panel.
//!
//! Plain-GTK port of anvil's Relm4 `task_ops.rs`: the panel stages
//! [`TaskPanelAction`] values; this module resolves the task again at
//! execution time, drives the ported `agent_task` domain (task manager,
//! native runtime, diff worker), spawns task terminals as pruned tabs, and
//! pushes composed snapshots back to the panel. The flow mirrors ember's
//! `app/tasks.rs` action executor and poll loop.
//!
//! Unlike anvil's per-pane `Pane` records, forge keeps task terminal markers
//! on the [`PaneLeaf`] itself (GObject data), so they survive tab moves and
//! split rearrangements without any index bookkeeping. Validation cwd pins are
//! keyed by the synthetic task session id for the same reason, and are
//! released from the spawn-resolved hook once the child has entered
//! its working directory (forge has no `PaneLaunched` message).

use std::collections::{HashMap, HashSet};
use std::os::fd::AsFd;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::agent_task::{
    AgentProvider, ApprovalDecision, CodexAppServerPhase, NativePromptPolicy, NewTask, TaskId,
    TaskManager, TaskRuntimeKind, TaskStatus, TaskTerminalRole, TaskValidationStatus,
};
use crate::agent_task_ui::{self, row_status_line, TaskPanelAction, TaskRowSnapshot};
use crate::ui::tabs::TaskSpawnExtras;
use crate::ui::tasks_panel::{DiffSync, TaskDetailSync, TasksPanelSync};
use crate::ui::{PaneLeaf, UiState};
use jterm_core::agent_workspace::WorkspaceAttention;

const HOSTED_VALIDATION_VIEW: &str = "forge-hosted-validation-view";

fn is_hosted_validation_view(leaf: &PaneLeaf) -> bool {
    // Marker lifetime follows the leaf widget rather than a tab index.
    unsafe {
        leaf.root_widget()
            .data::<bool>(HOSTED_VALIDATION_VIEW)
            .is_some_and(|value| *value.as_ref())
    }
}

/// Read-only history remains available when the attach capability has expired.
/// It is never supplied to the task reducer as execution evidence.
fn validation_history_preview(
    detail: Option<&str>,
    history: Option<&jterm_core::agent_workspace::HostedValidationSnapshot>,
    max_bytes: usize,
    multiline: bool,
) -> Option<String> {
    let mut text = detail.unwrap_or_default().to_string();
    if let Some(history) = history {
        if history.preparing {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("Preparing validation in the session host…");
        }
        if !history.output.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(if history.output_truncated {
                "Saved validation output (earlier output was not retained):\n"
            } else {
                "Saved validation output:\n"
            });
            text.push_str(&history.output);
        }
    }
    if text.is_empty() {
        return None;
    }
    let redacted = jterm_core::redact::redact_secrets(&text);
    Some(if multiline {
        jterm_core::review_input::safe_multiline_display(&redacted, max_bytes)
    } else {
        jterm_core::review_input::safe_inline_display(&redacted, max_bytes)
    })
}

/// Poll cadence while any task machinery is active; the runtime's own frame
/// budgets make each tick a bounded, nonblocking drain.
const TASKS_POLL_FAST: Duration = Duration::from_millis(120);
/// Idle cadence while tasks exist but nothing is running; keeps archived
/// tasks from ever waking the loop.
const TASKS_POLL_SLOW: Duration = Duration::from_millis(2_000);

/// Native Codex agent task domain owned by the window: the reducer, the
/// app-server runtime, and the single-flight diff worker, plus the panel
/// visibility preference (memory-only; the AI panel's persisted visibility
/// keeps its own config key).
pub(crate) struct AgentTaskDomain {
    pub(crate) task_manager: TaskManager,
    pub(crate) agent_runtime: crate::agent_task::AgentRuntimeManager,
    pub(crate) hosted_followups: HashMap<String, agent_task_ui::TaskFollowUpRequest>,
    pub(crate) agent_diff: crate::agent_task::AgentDiffPanel,
    pub(crate) selected_task: Option<TaskId>,
    pub(crate) pending_task_creation: Option<agent_task_ui::PendingTaskCreation>,
    #[cfg(feature = "eva-handoff-recovery")]
    pending_eva_save: Option<(TaskId, agent_task_ui::TaskProjectRequest)>,
    /// Validation cwd pins retained between tab spawn and the spawn-resolved
    /// hook, keyed by the synthetic task session id so tab/pane rearrangement
    /// cannot mis-key them. The child enters the worktree through the
    /// validated descriptor.
    pub(crate) pending_validation_pins: HashMap<String, crate::agent_task::PreparedTaskValidation>,
    pub(crate) panel_visible: bool,
    /// The tick always re-arms through this flag so a burst of work cannot
    /// stack multiple timers.
    pub(crate) timer_armed: bool,
    #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
    workspace_watch: Option<jterm_gtk_view::WorkspaceChangeWatch>,
    /// Mints the per-terminal component of `forge-<pid>-<serial>` task
    /// session identities. Runtime-only like the terminals themselves.
    pub(crate) next_task_terminal_serial: u64,
}

impl AgentTaskDomain {
    pub(crate) fn new() -> Self {
        Self {
            task_manager: TaskManager::new(),
            agent_runtime: crate::agent_task::AgentRuntimeManager::hosted(format!(
                "forge:{}",
                crate::config::config_file_path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "default".into())
            )),
            hosted_followups: HashMap::new(),
            agent_diff: crate::agent_task::AgentDiffPanel::new(),
            selected_task: None,
            pending_task_creation: None,
            #[cfg(feature = "eva-handoff-recovery")]
            pending_eva_save: None,
            pending_validation_pins: HashMap::new(),
            panel_visible: false,
            timer_armed: false,
            #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
            workspace_watch: None,
            next_task_terminal_serial: 0,
        }
    }

    fn task_interrupted(&self, id: TaskId) -> bool {
        self.agent_runtime
            .workspace_row(id)
            .is_some_and(|row| row.attention() == Some(WorkspaceAttention::Interrupted))
    }
}

/// Build the semantic evidence for a new task from one block snapshot.
///
/// The synthetic execution id is panel-local provenance: it never crosses a
/// provider boundary, but keeps the task's evidence keyed to the exact block
/// it came from. Command/cwd exactness flags come from the block lifecycle,
/// so a screen scrape can never pose as the shell's own report.
fn semantic_context_from_evidence(
    leaf: &PaneLeaf,
    evidence: crate::block_view::BlockAgentEvidence,
    source_shell: Option<String>,
) -> Option<crate::agent_task::SemanticCommandContext> {
    let source_session_id = leaf
        .session_id()
        .filter(|session_id| jterm_core::execution_journal::is_valid_jsh_session_id(session_id))?;
    Some(crate::agent_task::SemanticCommandContext {
        source_session_id,
        source_execution_id: format!("block-{}", evidence.block_id),
        source_sequence: evidence.block_id,
        source_shell,
        command: evidence.command,
        command_exact: evidence.command_exact,
        command_truncated: evidence.command_truncated,
        cwd: evidence.cwd.clone(),
        cwd_after: evidence.cwd,
        exit_code: evidence.exit_code,
        duration_ms: evidence.duration_ms,
        output_text: evidence.output_text,
        output_available: evidence.output_available,
        output_truncated: evidence.output_truncated,
        output_total_bytes: evidence.output_total_bytes,
        started_at: evidence.started_at,
        finished_at: evidence.finished_at,
    })
}

/// Select the owning current notebook page before focusing this exact leaf.
fn focus_task_leaf(notebook: &gtk4::Notebook, leaf: &PaneLeaf) -> bool {
    let target = leaf.root_widget();
    let page = (0..notebook.n_pages()).find(|index| {
        notebook
            .nth_page(Some(*index))
            .is_some_and(|page| page == target || target.is_ancestor(&page))
    });
    let Some(page) = page else { return false };
    notebook.set_current_page(Some(page));
    leaf.grab_focus();
    true
}

/// Disabling task creation must not revoke controls for already-owned work.
fn task_action_allowed(enabled: bool, action: &TaskPanelAction) -> bool {
    enabled
        || matches!(
            action,
            TaskPanelAction::Select(_)
                | TaskPanelAction::Close
                | TaskPanelAction::LoadNativeHistory(_, _)
                | TaskPanelAction::StopCodex(_)
                | TaskPanelAction::FinishCodex(_)
                | TaskPanelAction::Deny(_, _)
                | TaskPanelAction::FocusTerminal(_)
                | TaskPanelAction::FocusValidation(_)
                | TaskPanelAction::ReviewDiff(_)
                | TaskPanelAction::ReviewRepair(_, _)
                | TaskPanelAction::ApplyRepair(_, _, _)
                | TaskPanelAction::ReviewRepairResolution(_)
                | TaskPanelAction::ResolveRepair(_, _, _)
                | TaskPanelAction::Archive(_)
                | TaskPanelAction::Restore(_)
                | TaskPanelAction::Complete(_)
                | TaskPanelAction::AcceptReviewed(_)
        )
}

/// Why Hide is unavailable. The manager's own error names a raw task ID.
const ARCHIVE_BLOCKED: &str =
    "Stop the Agent and wait for any running validation before hiding this task.";

impl UiState {
    pub(crate) fn focus_eva_project_pane(&self, pane_uuid: &str) -> bool {
        let mut matches = (0..self.notebook.n_pages())
            .filter_map(|index| self.notebook.nth_page(Some(index)))
            .filter_map(|page| super::pane_node::PaneNode::from_widget(&page))
            .flat_map(|node| node.leaves())
            .filter(|leaf| {
                !leaf.is_remote()
                    && crate::eva_companion::native_pane_id(&leaf.focus_widget()).as_deref()
                        == Some(pane_uuid)
            });
        let Some(leaf) = matches.next().filter(|_| matches.next().is_none()) else {
            return false;
        };
        self.workspace_stack.set_visible_child_name("terminal");
        if !focus_task_leaf(&self.notebook, &leaf) {
            return false;
        }
        self.sync_tab_strip_active(self.notebook.current_page());
        true
    }

    pub(super) fn task_toast(&self, message: impl AsRef<str>) {
        // Task messages carry paths, Git output and provider errors; never
        // interpret them as Pango markup.
        let toast = adw::Toast::new("");
        toast.set_use_markup(false);
        toast.set_title(message.as_ref());
        self.toast_overlay.add_toast(toast);
    }

    fn task_provider_name(&self, task_id: TaskId) -> &'static str {
        self.agent_tasks
            .borrow()
            .task_manager
            .get(task_id)
            .map_or("the Agent", |task| task.provider.display_name())
    }

    fn task_prompt_policy(&self) -> NativePromptPolicy {
        let config = self.config.borrow();
        let mut policy = agent_task_ui::prompt_policy(&config);
        // Preparation compares this policy before consuming any ready result.
        policy.share_command_context &= config.agent_tasks_enabled;
        policy
    }

    fn active_pane_leaf(&self) -> Option<PaneLeaf> {
        let page = self
            .notebook
            .current_page()
            .and_then(|num| self.notebook.nth_page(Some(num)))?;
        let node = crate::ui::PaneNode::from_widget(&page)?;
        node.active_leaf()
    }

    fn next_task_terminal_serial(&self) -> u64 {
        let mut domain = self.agent_tasks.borrow_mut();
        domain.next_task_terminal_serial = domain.next_task_terminal_serial.saturating_add(1);
        domain.next_task_terminal_serial
    }

    /// Keep the top-bar Tasks button in step with the domain. It is shown
    /// only where tasks can be used and counts attention by the shared rule.
    pub(crate) fn sync_task_badge(&self) {
        {
            use gtk4::prelude::*;
            let domain = self.agent_tasks.borrow();
            crate::eva_companion::report_agent_tasks(
                self.window.upcast_ref(),
                &domain.task_manager,
                &domain.agent_runtime,
                |id| domain.task_interrupted(id),
            );
        }
        let (has_tasks, counts) = {
            let domain = self.agent_tasks.borrow();
            (
                !domain.task_manager.tasks().is_empty(),
                domain.task_manager.attention_counts(),
            )
        };
        let visible = self.config.borrow().agent_tasks_enabled || has_tasks;
        let state = (visible, counts.total(), counts.summary());
        if self.task_badge_state.borrow().as_ref() == Some(&state) {
            return;
        }
        *self.task_badge_state.borrow_mut() = Some(state.clone());
        let (visible, count, summary) = state;
        self.tasks_button.set_visible(visible);
        self.tasks_badge.set_visible(visible && count > 0);
        self.tasks_badge.set_label(&count.to_string());
        let (tooltip, label) = super::tasks_button_presentation(count, summary.as_deref());
        self.tasks_button.set_tooltip_text(Some(&tooltip));
        self.tasks_button
            .update_property(&[gtk4::accessible::Property::Label(&label)]);
    }

    pub(crate) fn toggle_tasks_panel(&self) {
        // Safe mode needs no separate guard: it loads safe defaults, which
        // keep `agent_tasks_enabled` false and land on the same opt-in toast.
        if !self.config.borrow().agent_tasks_enabled
            && self.agent_tasks.borrow().task_manager.tasks().is_empty()
        {
            self.task_toast(
                "Agent tasks are opt-in: set agent_tasks_enabled = true in the config file first",
            );
            return;
        }
        let visible = self.workspace_stack.visible_child_name().as_deref() != Some("tasks");
        self.agent_tasks.borrow_mut().panel_visible = visible;
        self.sync_side_panel();
        if visible {
            self.workspace_stack.set_visible_child_name("tasks");
            // Opening the panel (for example from the attention badge) shows
            // the ordinary views, never a hidden-tasks list left from before.
            self.tasks_panel.leave_hidden();
            self.sync_tasks_panel();
        }
        self.ensure_agent_tasks_timer();
    }

    /// Keep one self-re-arming poll timer alive while task machinery has
    /// anything to do. The tick drains only already-buffered state.
    pub(crate) fn ensure_agent_tasks_timer(&self) {
        self.ensure_agent_tasks_timer_with(TASKS_POLL_FAST);
    }

    fn ensure_agent_tasks_timer_with(&self, interval: Duration) {
        {
            let mut domain = self.agent_tasks.borrow_mut();
            if domain.timer_armed {
                return;
            }
            domain.timer_armed = true;
        }
        let ui = self.clone();
        glib::timeout_add_local_once(interval, move || {
            ui.agent_tasks_tick();
        });
    }

    #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
    pub(crate) fn install_workspace_task_wake(self: &std::rc::Rc<Self>) {
        let hint = jterm_core::agent_workspace::native_catalog_hint_path().ok();
        let ui = std::rc::Rc::downgrade(self);
        let (watch, wake) =
            jterm_gtk_view::WorkspaceChangeWatch::watch(hint.as_deref(), move |changed| {
                if let Some(ui) = ui.upgrade() {
                    if changed {
                        ui.agent_tasks
                            .borrow_mut()
                            .agent_runtime
                            .invalidate_hosted_catalog();
                    }
                    ui.poll_agent_tasks();
                }
            });
        let mut domain = self.agent_tasks.borrow_mut();
        domain.agent_runtime.set_hosted_reply_wake(wake);
        domain.workspace_watch = Some(watch);
    }

    /// One nonblocking drain of every task-facing worker: native runtime
    /// events, pending worktree creation, and the diff worker. Rearms the
    /// timer at the cadence current activity justifies.
    pub(crate) fn agent_tasks_tick(&self) {
        self.agent_tasks.borrow_mut().timer_armed = false;
        self.poll_agent_tasks();
    }

    fn poll_agent_tasks(&self) {
        let mut keep_fast = false;

        // Poll already-owned workers even after opt-out. The policy below
        // cancels pending provider preparation before it can launch.
        {
            let policy = self.task_prompt_policy();
            let report = {
                let mut domain = self.agent_tasks.borrow_mut();
                let selected = domain
                    .panel_visible
                    .then_some(domain.selected_task)
                    .flatten();
                domain.agent_runtime.select_hosted_view(selected);
                let AgentTaskDomain {
                    agent_runtime,
                    task_manager,
                    ..
                } = &mut *domain;
                agent_runtime.poll(task_manager, policy)
            };
            #[cfg(feature = "eva-handoff-recovery")]
            {
                let outcomes = self
                    .agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .take_eva_draft_outcomes();
                for outcome in outcomes {
                    let request = {
                        let mut domain = self.agent_tasks.borrow_mut();
                        if domain
                            .pending_eva_save
                            .as_ref()
                            .is_some_and(|(id, _)| *id == outcome.task_id)
                        {
                            domain.pending_eva_save.take().map(|(_, request)| request)
                        } else {
                            None
                        }
                    };
                    if let Some(request) = request {
                        self.finish_task_registration(
                            Some(request),
                            outcome.result.map(|()| outcome.task_id),
                        );
                    }
                }
            }
            #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
            if report.events_drained > 0 {
                self.sync_workspace_navigation();
            }
            let outcomes = self
                .agent_tasks
                .borrow_mut()
                .agent_runtime
                .take_prompt_outcomes();
            for outcome in outcomes {
                let request = self
                    .agent_tasks
                    .borrow_mut()
                    .hosted_followups
                    .remove(&outcome.receipt);
                if let Some(request) = request {
                    self.tasks_panel.resolve_follow_up(request, outcome.result);
                }
            }
            let owned_launches = self
                .agent_tasks
                .borrow_mut()
                .agent_runtime
                .take_owned_terminal_launches();
            for (task_id, terminal) in owned_launches {
                let visible = {
                    let domain = self.agent_tasks.borrow();
                    domain.selected_task == Some(task_id) && domain.panel_visible
                };
                if visible {
                    self.open_hosted_validation_terminal(task_id, terminal);
                }
            }
            let handoffs = self
                .agent_tasks
                .borrow_mut()
                .agent_runtime
                .take_terminal_handoffs();
            for (task_id, session) in handoffs {
                let visible = {
                    let domain = self.agent_tasks.borrow();
                    domain.selected_task == Some(task_id) && domain.panel_visible
                };
                if visible {
                    self.open_hosted_native_terminal(session);
                }
            }
            if let Some(issue) = report.issues.last() {
                self.task_toast(format!("Native Agent issue: {}", issue.detail));
            }
            // Completion feedback is reported even when the same poll also
            // surfaced a runtime issue for another (or the same) task.
            let message = agent_task_ui::task_completion_feedback(
                &self.agent_tasks.borrow().task_manager,
                report
                    .completions
                    .iter()
                    .map(|completion| (completion.task_id, completion.outcome)),
            );
            if let Some(message) = message {
                agent_task_ui::show_task_feedback(&self.toast_overlay, &message);
            }
            keep_fast |=
                report.made_progress() || self.agent_tasks.borrow().agent_runtime.needs_fast_poll();

            let pending_outcome = {
                let domain = self.agent_tasks.borrow();
                domain
                    .pending_task_creation
                    .as_ref()
                    .map(|pending| pending.receiver.try_recv())
            };
            match pending_outcome {
                Some(Ok(Ok(prepared))) => {
                    self.agent_tasks.borrow_mut().pending_task_creation = None;
                    if self.config.borrow().agent_tasks_enabled {
                        self.register_prepared_task(prepared);
                    } else {
                        if let Some(request) = prepared.project_request {
                            request.finish(Err("Agent tasks were disabled while preparing the worktree. Your draft is preserved.".into()));
                        }
                        self.task_toast("Task creation finished after tasks were disabled; its worktree was preserved without starting an agent");
                    }
                }
                Some(Ok(Err(error))) => {
                    self.agent_tasks.borrow_mut().pending_task_creation = None;
                    self.task_toast(format!("Could not create task worktree: {error}"));
                }
                Some(Err(TryRecvError::Empty)) => {
                    keep_fast = true;
                }
                Some(Err(TryRecvError::Disconnected)) => {
                    self.agent_tasks.borrow_mut().pending_task_creation = None;
                    self.task_toast("Task worktree worker stopped without a result");
                }
                None => {}
            }

            let (diff_progress, diff_loading) = {
                let mut domain = self.agent_tasks.borrow_mut();
                (domain.agent_diff.poll(), domain.agent_diff.state().loading)
            };
            keep_fast |= diff_progress || diff_loading;

            if self.agent_tasks.borrow().panel_visible {
                self.sync_tasks_panel();
            }
        }
        self.sync_task_badge();

        let (has_tasks, panel_visible) = {
            let domain = self.agent_tasks.borrow();
            (
                domain.task_manager.tasks().iter().next().is_some(),
                domain.panel_visible,
            )
        };
        if keep_fast
            || has_tasks
            || panel_visible
            || self.agent_tasks.borrow().agent_runtime.has_any_activity()
            || self.agent_tasks.borrow().agent_runtime.needs_host_poll()
        {
            self.ensure_agent_tasks_timer_with(if keep_fast {
                TASKS_POLL_FAST
            } else {
                TASKS_POLL_SLOW
            });
        }
    }

    fn existing_task_terminal(
        &self,
        binding: Option<&str>,
        role: TaskTerminalRole,
    ) -> Option<PaneLeaf> {
        agent_task_ui::resolve_task_terminal(
            binding,
            self.configuration_leaves()
                .into_iter()
                .filter(|leaf| leaf.task_role() == Some(role))
                .filter_map(|leaf| leaf.task_session_id().map(|identity| (identity, leaf))),
        )
    }

    fn focus_task_terminal(&self, task_id: TaskId, role: TaskTerminalRole) {
        let binding = {
            let domain = self.agent_tasks.borrow();
            if !agent_task_ui::task_focus_allowed(
                domain.panel_visible,
                domain.selected_task,
                task_id,
            ) {
                return;
            }
            domain
                .task_manager
                .get(task_id)
                .and_then(|task| agent_task_ui::task_terminal_binding(task, role))
                .map(str::to_owned)
        };
        if role == TaskTerminalRole::Validation
            && self
                .existing_task_terminal(binding.as_deref(), role)
                .is_none()
        {
            let terminal = self
                .agent_tasks
                .borrow()
                .agent_runtime
                .hosted_validation_terminal(task_id)
                .cloned();
            if let Some(terminal) = terminal {
                self.open_hosted_validation_terminal(task_id, terminal);
                return;
            }
        }
        let Some(leaf) = self.existing_task_terminal(binding.as_deref(), role) else {
            self.task_toast("Task terminal is no longer available");
            return;
        };
        crate::enter_ownership::claim_held();
        if !focus_task_leaf(&self.notebook, &leaf) {
            // A retained split leaf can be detached while another leaf is zoomed.
            let state = self.zoom_state.borrow_mut().take();
            if let Some(state) = state {
                self.unzoom_pane(state);
            }
            if !focus_task_leaf(&self.notebook, &leaf) {
                self.task_toast("Task terminal is no longer available");
                return;
            }
        }
        self.sync_tab_strip_active(self.notebook.current_page());
    }

    /// Stage a panel action against the live domain. Every branch resolves
    /// the task again; a stale panel snapshot can never retarget an action.
    fn dispatch_repair_action(&self, action: TaskPanelAction) {
        let result = {
            let mut domain = self.agent_tasks.borrow_mut();
            let selected = domain
                .panel_visible
                .then_some(domain.selected_task)
                .flatten();
            dispatch_reviewed_repair(&mut domain.agent_runtime, selected, action)
        };
        if let Err(error) = result {
            self.task_toast(error);
        }
        self.poll_agent_tasks();
    }

    pub(crate) fn execute_task_panel_action(&self, action: TaskPanelAction) {
        if !task_action_allowed(self.config.borrow().agent_tasks_enabled, &action) {
            if let TaskPanelAction::FollowUp(request) = &action {
                self.tasks_panel.resolve_follow_up(
                    request.clone(),
                    Err("Agent tasks are disabled. Your follow-up draft is preserved.".into()),
                );
            }
            if let TaskPanelAction::CreateProject(request) = &action {
                request.finish(Err("Agent tasks are disabled in the configuration".into()));
            }
            self.task_toast("Agent tasks are disabled in the configuration");
            return;
        }
        let mutation = match &action {
            TaskPanelAction::Complete(id) => Some((
                *id,
                jterm_core::agent_workspace::NativeTaskMutation::Complete,
            )),
            TaskPanelAction::AcceptReviewed(id) => Some((
                *id,
                jterm_core::agent_workspace::NativeTaskMutation::AcceptReviewed,
            )),
            TaskPanelAction::Archive(id) => Some((
                *id,
                jterm_core::agent_workspace::NativeTaskMutation::Archive,
            )),
            TaskPanelAction::Restore(id) => Some((
                *id,
                jterm_core::agent_workspace::NativeTaskMutation::Restore,
            )),
            _ => None,
        };
        if let Some((task_id, mutation)) = mutation {
            let hosted = self
                .agent_tasks
                .borrow()
                .agent_runtime
                .conversation_id(task_id)
                .is_some();
            if hosted {
                let result = self
                    .agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .mutate_hosted_task(task_id, mutation);
                if let Err(error) = result {
                    self.task_toast(error.to_string());
                }
                self.ensure_agent_tasks_timer();
                return;
            }
        }
        match action {
            action @ (TaskPanelAction::ReviewRepair(..)
            | TaskPanelAction::ApplyRepair(..)
            | TaskPanelAction::ReviewRepairResolution(..)
            | TaskPanelAction::ResolveRepair(..)) => self.dispatch_repair_action(action),
            TaskPanelAction::CreateFromBlock => self.create_task_from_block(),
            TaskPanelAction::ComposeProject => self.compose_project_task(),
            TaskPanelAction::CreateProject(draft) => self.create_project_task(draft),
            TaskPanelAction::Select(task_id) => {
                self.agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .select_hosted_view(Some(task_id));
                self.agent_tasks.borrow_mut().selected_task = Some(task_id);
                self.sync_tasks_panel();
            }
            TaskPanelAction::Close => {
                self.agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .select_hosted_view(None);
                self.agent_tasks.borrow_mut().panel_visible = false;
                self.sync_side_panel();
            }
            TaskPanelAction::LoadNativeHistory(task_id, reset) => {
                let result = self
                    .agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .load_native_history(task_id, reset);
                if let Err(error) = result {
                    self.task_toast(format!("Could not load provider history: {error}"));
                }
            }
            TaskPanelAction::StartNative(task_id) => {
                let policy = self.task_prompt_policy();
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    let Some(provider) = domain.task_manager.get(task_id).map(|task| task.provider)
                    else {
                        return;
                    };
                    let AgentTaskDomain {
                        agent_runtime,
                        task_manager,
                        ..
                    } = &mut *domain;
                    match provider {
                        AgentProvider::Codex => {
                            agent_runtime.start_codex(task_manager, task_id, policy)
                        }
                        AgentProvider::Claude => {
                            agent_runtime.start_claude(task_manager, task_id, policy)
                        }
                        AgentProvider::Kimi => {
                            agent_runtime.start_kimi(task_manager, task_id, policy)
                        }
                        AgentProvider::OpenCode => {
                            drop(domain);
                            self.task_toast("Use Start terminal for OpenCode");
                            return;
                        }
                    }
                };
                match result {
                    Ok(()) => self.task_toast("Preparing the selected provider in the background…"),
                    Err(error) => self.task_toast(format!("Could not start the provider: {error}")),
                }
            }
            TaskPanelAction::StartTerminal(task_id) => self.start_task_agent_terminal(task_id),
            TaskPanelAction::FocusTerminal(task_id) => {
                self.focus_task_terminal(task_id, TaskTerminalRole::Agent)
            }
            TaskPanelAction::FocusValidation(task_id) => {
                self.focus_task_terminal(task_id, TaskTerminalRole::Validation)
            }
            TaskPanelAction::StopCodex(task_id) => {
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    domain.agent_runtime.cancel(task_id)
                };
                match result {
                    Ok(()) => {
                        let provider = self.task_provider_name(task_id);
                        if self.agent_tasks.borrow().agent_runtime.has_running(task_id) {
                            self.task_toast(format!(
                                "Stopping {provider} and waiting for process cleanup…"
                            ));
                        } else {
                            self.task_toast(format!(
                                "Native {provider} preparation cancelled; finishing background cleanup…"
                            ));
                        }
                    }
                    Err(error) => self.task_toast(error.to_string()),
                }
            }
            TaskPanelAction::FollowUp(request) => {
                let policy = self.task_prompt_policy();
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    let AgentTaskDomain {
                        agent_runtime,
                        task_manager,
                        ..
                    } = &mut *domain;
                    agent_runtime
                        .prompt_native_tracked(
                            task_manager,
                            request.task_id,
                            &request.text,
                            policy,
                            request.request_id.to_string(),
                        )
                        .map_err(|error| error.to_string())
                };
                match &result {
                    Ok(()) => self.task_toast(format!(
                        "Follow-up queued on the existing {} session…",
                        self.task_provider_name(request.task_id)
                    )),
                    Err(error) => self.task_toast(error.clone()),
                }
                if result.is_ok() && self.agent_tasks.borrow().agent_runtime.needs_host_poll() {
                    self.agent_tasks
                        .borrow_mut()
                        .hosted_followups
                        .insert(request.request_id.to_string(), request);
                } else {
                    self.tasks_panel.resolve_follow_up(request, result);
                }
            }
            TaskPanelAction::FinishCodex(task_id) => {
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    let AgentTaskDomain {
                        agent_runtime,
                        task_manager,
                        ..
                    } = &mut *domain;
                    agent_runtime.finish_codex(task_manager, task_id)
                };
                match result {
                    Ok(()) => self.task_toast(format!(
                        "Finishing {} and waiting for containment cleanup before validation…",
                        self.task_provider_name(task_id)
                    )),
                    Err(error) => self.task_toast(error.to_string()),
                }
            }
            TaskPanelAction::Approve(task_id, approval_id) => {
                self.decide_native_approval(task_id, approval_id, ApprovalDecision::Approve)
            }
            TaskPanelAction::Deny(task_id, approval_id) => self.decide_native_approval(
                task_id,
                approval_id,
                ApprovalDecision::Deny { reason: None },
            ),
            TaskPanelAction::RunValidation(task_id) => self.start_task_validation(task_id),
            TaskPanelAction::Complete(task_id) => {
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    domain.task_manager.complete_after_validation(task_id)
                };
                match result {
                    Ok(()) => self.task_toast("Task marked complete after passing validation"),
                    Err(error) => self.task_toast(error.to_string()),
                }
            }
            TaskPanelAction::AcceptReviewed(task_id) => {
                let result = self
                    .agent_tasks
                    .borrow_mut()
                    .task_manager
                    .complete_after_manual_review(task_id);
                match result {
                    Ok(()) => self.task_toast("Reviewed work accepted"),
                    Err(error) => self.task_toast(error.to_string()),
                }
            }
            TaskPanelAction::ReviewDiff(task_id) => {
                let task_review = {
                    let domain = self.agent_tasks.borrow();
                    domain
                        .task_manager
                        .get(task_id)
                        .map(|task| (task.worktree_path.clone(), task.base_commit.clone()))
                };
                let Some((worktree, base_commit)) = task_review else {
                    self.task_toast("Task is no longer available");
                    return;
                };
                let request_result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    domain.agent_diff.is_open = true;
                    domain.agent_diff.request_from(worktree, base_commit)
                };
                if let Err(error) = request_result {
                    self.task_toast(format!("Could not open task diff: {error}"));
                }
            }
            TaskPanelAction::Archive(task_id) => {
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    let archived = domain.task_manager.archive(task_id);
                    if archived.is_ok() {
                        // Keep any retained native view: Restore brings the
                        // task back with its transcript and recovery evidence.
                        if domain.selected_task == Some(task_id) {
                            domain.selected_task = None;
                        }
                    }
                    archived
                };
                match result {
                    Ok(()) => self.task_toast(
                        "Task hidden; its worktree is unchanged. Restore it from Hidden tasks.",
                    ),
                    Err(_) => self.task_toast(ARCHIVE_BLOCKED),
                }
            }
            TaskPanelAction::Restore(task_id) => {
                let result = {
                    let mut domain = self.agent_tasks.borrow_mut();
                    let restored = domain.task_manager.restore(task_id);
                    if restored.is_ok() {
                        // Keep it selected so the restored task is easy to find.
                        domain.selected_task = Some(task_id);
                    }
                    restored.map(|()| {
                        domain
                            .task_manager
                            .get(task_id)
                            .map_or("restored", |task| task.status.label())
                    })
                };
                match result {
                    Ok(state) => self.task_toast(format!("Task restored · {state}")),
                    Err(error) => self.task_toast(error.to_string()),
                }
            }
        }
        self.sync_task_badge();
        self.ensure_agent_tasks_timer();
        if self.agent_tasks.borrow().panel_visible {
            self.sync_tasks_panel();
        }
    }

    fn decide_native_approval(
        &self,
        task_id: TaskId,
        approval_id: crate::agent_task::ApprovalId,
        decision: ApprovalDecision,
    ) {
        let label = if matches!(&decision, ApprovalDecision::Approve) {
            "Approval sent to Codex"
        } else {
            "Denial sent to Codex"
        };
        let result = {
            let mut domain = self.agent_tasks.borrow_mut();
            // A panel snapshot can lag cancellation/replacement. Re-check the live
            // runtime immediately before dispatch; the worker still checks its
            // private request identity and all existing authority guards.
            let current = domain.panel_visible
                && domain.selected_task == Some(task_id)
                && domain
                    .task_manager
                    .get(task_id)
                    .is_some_and(|task| task.status == TaskStatus::WaitingForApproval)
                && domain
                    .agent_runtime
                    .snapshot(task_id)
                    .is_some_and(|snapshot| {
                        snapshot.phase == CodexAppServerPhase::WaitingForApproval
                            && snapshot
                                .pending_approvals
                                .iter()
                                .any(|approval| approval.id == approval_id)
                    });
            if !current {
                drop(domain);
                self.task_toast(
                    "This approval is no longer current. Review the current task request.",
                );
                return;
            }
            domain
                .agent_runtime
                .decide_approval(task_id, approval_id, decision)
        };
        match result {
            Ok(()) => self.task_toast(label),
            Err(error) => self.task_toast(error.to_string()),
        }
    }

    /// Begin task creation from the active pane's selected block. The block
    /// preflight is the exact one ember shares between its block menu and
    /// panel: exact shell-reported command and cwd are mandatory, and the
    /// sharing consent gates nothing here because no provider is contacted
    /// until Start Codex.
    fn create_task_from_block(&self) {
        let Some(leaf) = self.active_pane_leaf() else {
            self.task_toast("No active terminal pane");
            return;
        };
        self.create_task_from_block_in_leaf(&leaf, false);
    }

    /// The failed-block menu's Fix action (ember's `FixWithAgent`): create the
    /// worktree task for the failed block right-clicked in `leaf`, rather than
    /// whatever pane happens to be active. The Tasks panel's own opt-in gate
    /// applies unchanged — safe mode loads safe defaults, which keep
    /// `agent_tasks_enabled` false and land on the same toast — plus a
    /// failed-outcome recheck at dispatch. No provider is contacted until the
    /// user starts Codex, so the `ai_share_command_context` consent posture
    /// stays exactly where the native prompt gate already put it.
    pub(crate) fn fix_block_with_agent(&self, leaf: &PaneLeaf) {
        if !self.config.borrow().agent_tasks_enabled {
            self.task_toast(
                "Agent tasks are opt-in: set agent_tasks_enabled = true in the config file first",
            );
            return;
        }
        self.create_task_from_block_in_leaf(leaf, true);
    }

    fn compose_project_task(&self) {
        if self.agent_tasks.borrow().pending_task_creation.is_some() {
            self.task_toast("Another task worktree is still being created");
            return;
        }
        let directory = self
            .active_pane_leaf()
            .and_then(|leaf| leaf.working_directory())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_dir().ok());
        let state = self.clone();
        agent_task_ui::task_composer::show(
            &self.window,
            directory,
            self.shell_argv.borrow().first().cloned(),
            move |draft| {
                state.execute_task_panel_action(TaskPanelAction::CreateProject(draft));
            },
        );
    }

    /// An approved Eva handoff opens the ordinary task composer prefilled. The
    /// user still chooses repository, provider and validation and creates the
    /// task; starting the agent stays a separate action in the task panel.
    pub(crate) fn compose_eva_handoff(&self, handoff: crate::eva_companion::EvaHandoff) {
        use crate::eva_companion::{report_handoff, HandoffReport};
        use gtk4::prelude::*;
        let window: &gtk4::Window = self.window.upcast_ref();
        if !self.config.borrow().agent_tasks_enabled {
            report_handoff(
                window,
                &handoff.operation_id,
                HandoffReport::Unavailable("agent_tasks_disabled"),
            );
            self.task_toast("Eva suggested an agent task, but agent tasks are off in Settings.");
            return;
        }
        if self.agent_tasks.borrow().pending_task_creation.is_some() {
            report_handoff(
                window,
                &handoff.operation_id,
                HandoffReport::Unavailable("task_creation_busy"),
            );
            self.task_toast("Another task worktree is still being created");
            return;
        }
        let directory = self
            .active_pane_leaf()
            .and_then(|leaf| leaf.working_directory())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_dir().ok());
        let weak = self.window.downgrade();
        let operation = handoff.operation_id.clone();
        let on_abandoned: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                report_handoff(window.upcast_ref(), &operation, HandoffReport::Closed);
            }
        });
        let state = self.clone();
        agent_task_ui::task_composer::show_prefilled(
            &self.window,
            directory,
            self.shell_argv.borrow().first().cloned(),
            Some(agent_task_ui::task_composer::TaskSeed {
                title: handoff.title,
                goal: handoff.goal,
                provider: AgentProvider::ALL[0],
                eva_operation: Some(handoff.operation_id.clone()),
                on_abandoned: Some(on_abandoned),
            }),
            move |draft| state.execute_task_panel_action(TaskPanelAction::CreateProject(draft)),
        );
        report_handoff(window, &handoff.operation_id, HandoffReport::Opened);
    }

    /// A reviewed handoff becomes an editable new task. The ordinary composer
    /// still owns validation, explicit creation, and the worktree receipt.
    pub(crate) fn compose_handoff_task(
        &self,
        title: String,
        cwd: String,
        provider: String,
        body: String,
    ) {
        if !self.config.borrow().agent_tasks_enabled {
            self.task_toast("Enable agent tasks in Settings before creating a handoff task.");
            return;
        }
        if self.agent_tasks.borrow().pending_task_creation.is_some() {
            self.task_toast("Another task worktree is still being created");
            return;
        }
        let Some(provider) = AgentProvider::from_config_value(&provider) else {
            self.task_toast("Choose a supported agent provider for this new task.");
            return;
        };
        let state = self.clone();
        agent_task_ui::task_composer::show_prefilled(
            &self.window,
            (!cwd.is_empty()).then(|| std::path::PathBuf::from(cwd)),
            self.shell_argv.borrow().first().cloned(),
            Some(agent_task_ui::task_composer::TaskSeed {
                title,
                goal: body,
                provider,
                eva_operation: None,
                on_abandoned: None,
            }),
            move |draft| state.execute_task_panel_action(TaskPanelAction::CreateProject(draft)),
        );
    }

    fn create_project_task(&self, request: agent_task_ui::TaskProjectRequest) {
        #[cfg(feature = "eva-handoff-recovery")]
        if self.agent_tasks.borrow().pending_eva_save.is_some()
            || (request.draft.eva_operation.is_some()
                && !request.draft.provider.supports_native_driver())
        {
            let message = if self.agent_tasks.borrow().pending_eva_save.is_some() {
                "Another Eva task is being saved."
            } else {
                "Choose Codex, Claude or Kimi to save this Eva task for recovery."
            };
            request.finish(Err(message.into()));
            self.task_toast(message);
            return;
        }
        if self.agent_tasks.borrow().pending_task_creation.is_some() {
            self.task_toast("Another task worktree is still being created");
            request.finish(Err("Another task worktree is still being created".into()));
            return;
        }
        match agent_task_ui::begin_project_worktree_creation(request.clone()) {
            Ok(pending) => {
                self.agent_tasks.borrow_mut().pending_task_creation = Some(pending);
                self.task_toast("Creating the isolated project task…");
                self.ensure_agent_tasks_timer();
                self.sync_tasks_panel();
            }
            Err(error) => {
                request.finish(Err(error.clone()));
                self.task_toast(format!("Could not create task: {error}"));
            }
        }
    }

    /// Shared task creation from one pane's selected block. `require_failed`
    /// is the block menu's Fix gate: only a genuinely failed command block
    /// may anchor a fix task, re-checked here because the menu's visibility
    /// gate is renderer-side and could be stale by dispatch time.
    fn create_task_from_block_in_leaf(&self, leaf: &PaneLeaf, require_failed: bool) {
        if self.agent_tasks.borrow().pending_task_creation.is_some() {
            self.task_toast("Another task worktree is still being created");
            return;
        }
        let Some(view) = leaf.block_view() else {
            self.task_toast("Select a finished block in a Block-mode pane to create an agent task");
            return;
        };
        let Some(evidence) = view.selected_block_agent_evidence(80) else {
            self.task_toast("Select a finished block in a Block-mode pane to create an agent task");
            return;
        };
        if require_failed
            && !jterm_core::block_contract::classify_completed(
                evidence.command.as_deref(),
                evidence.exit_code,
            )
            .is_failed()
        {
            self.task_toast("Fix tasks are available for failed command blocks");
            return;
        }
        if let Some(reason) = crate::agent_task::context::block_agent_context_disabled_reason(
            evidence.command.as_deref(),
            evidence.command_exact,
            evidence.command_truncated,
            evidence.cwd.as_deref(),
            Some(evidence.output_available),
        ) {
            self.task_toast(format!("Cannot create an agent task: {reason}"));
            return;
        }
        let source_shell = self.shell_argv.borrow().first().cloned();
        let Some(context) = semantic_context_from_evidence(leaf, evidence, source_shell) else {
            self.task_toast("Cannot create an agent task: the pane has no verified shell session");
            return;
        };
        match agent_task_ui::begin_worktree_creation(context, AgentProvider::Codex) {
            Ok(pending) => {
                self.agent_tasks.borrow_mut().pending_task_creation = Some(pending);
                self.task_toast("Creating the isolated task worktree in the background…");
                self.ensure_agent_tasks_timer();
                if self.agent_tasks.borrow().panel_visible {
                    self.sync_tasks_panel();
                }
            }
            Err(error) => self.task_toast(format!("Could not create task: {error}")),
        }
    }

    fn register_prepared_task(&self, prepared: agent_task_ui::PreparedTask) {
        if prepared
            .project_request
            .as_ref()
            .is_some_and(|request| request.cancelled())
        {
            return;
        }
        let project_request = prepared.project_request;
        let new_task = NewTask {
            title: prepared.title,
            provider: prepared.provider,
            repo_root: prepared.worktree.repository.clone(),
            worktree_path: prepared.worktree.path.clone(),
            branch: prepared.worktree.branch.clone(),
            base_commit: prepared.worktree.head.clone(),
            source_context: prepared.context,
        };
        #[cfg(feature = "eva-handoff-recovery")]
        if let Some((request, operation)) = project_request.as_ref().and_then(|request| {
            request
                .draft
                .eva_operation
                .as_deref()
                .map(|operation| (request, operation))
        }) {
            use gtk4::prelude::*;
            let binding =
                crate::eva_companion::handoff_binding(self.window.upcast_ref(), operation);
            let saved = match (binding, prepared.brief) {
                (Some(binding), Some(brief)) => self
                    .agent_tasks
                    .borrow_mut()
                    .agent_runtime
                    .save_eva_draft(new_task, brief, binding)
                    .map_err(|error| error.to_string()),
                _ => Err("The Eva handoff is no longer available. Reopen it from Eva.".into()),
            };
            match saved {
                Ok(id) => {
                    request.mark_eva_save_pending();
                    self.agent_tasks.borrow_mut().pending_eva_save = Some((id, request.clone()));
                }
                Err(error) => self.finish_task_registration(project_request, Err(error)),
            }
            self.ensure_agent_tasks_timer();
            return;
        }
        let result = {
            let mut domain = self.agent_tasks.borrow_mut();
            match prepared.brief {
                Some(brief) => domain.task_manager.create_with_brief(new_task, brief),
                None => domain.task_manager.create(new_task),
            }
        };
        self.finish_task_registration(project_request, result.map_err(|error| error.to_string()));
        self.ensure_agent_tasks_timer();
        if self.agent_tasks.borrow().panel_visible {
            self.sync_tasks_panel();
        }
    }

    fn finish_task_registration(
        &self,
        project_request: Option<agent_task_ui::TaskProjectRequest>,
        result: Result<TaskId, String>,
    ) {
        if let Some(request) = &project_request {
            request.finish(result.as_ref().map(|_| ()).map_err(ToString::to_string));
        }
        match result {
            Ok(task_id) => {
                self.agent_tasks.borrow_mut().selected_task = Some(task_id);
                if let Some(operation) = project_request
                    .as_ref()
                    .and_then(|request| request.draft.eva_operation.as_deref())
                {
                    use gtk4::prelude::*;
                    crate::eva_companion::report_handoff(
                        self.window.upcast_ref(),
                        operation,
                        crate::eva_companion::HandoffReport::Created(task_id.to_string()),
                    );
                }
                self.task_toast("Task created in an isolated worktree; choose Start when ready");
            }
            Err(error) => {
                self.task_toast(format!("Could not register task: {error}"));
            }
        }
    }

    /// Open the provider CLI in an ordinary PTY inside the task worktree.
    /// This is the compatibility path: no native events, no approval cards;
    /// containment is the worktree plus the exact audited launcher argv.
    fn start_task_agent_terminal(&self, task_id: TaskId) {
        let hosted = {
            let domain = self.agent_tasks.borrow();
            domain.agent_runtime.conversation_id(task_id).is_some()
                && domain.agent_runtime.can_continue_in_terminal(task_id)
        };
        if hosted {
            let result = self
                .agent_tasks
                .borrow_mut()
                .agent_runtime
                .handoff_to_terminal(task_id);
            if let Err(error) = result {
                self.task_toast(error.to_string());
            }
            self.ensure_agent_tasks_timer();
            return;
        }

        let (provider, title, repository, worktree, failed_terminal_retry, native_recovery) = {
            let domain = self.agent_tasks.borrow();
            if domain.agent_runtime.has_preparing(task_id) {
                drop(domain);
                self.task_toast(format!(
                    "Cancel native {} preparation before starting a terminal",
                    self.task_provider_name(task_id)
                ));
                return;
            }
            let failed_terminal_retry = domain
                .task_manager
                .terminal_retry_session_id(task_id)
                .ok()
                .map(str::to_owned);
            let native_recovery = failed_terminal_retry.is_none()
                && domain.agent_runtime.can_continue_in_terminal(task_id)
                && domain
                    .task_manager
                    .native_terminal_fallback_eligible(task_id)
                    .is_ok();
            let launch = domain.task_manager.get(task_id).and_then(|task| {
                ((task.status == TaskStatus::Created && task.terminal_session_id.is_none())
                    || (native_recovery && task.terminal_session_id.is_none())
                    || failed_terminal_retry
                        .as_deref()
                        .is_some_and(|old| task.terminal_session_id.as_deref() == Some(old)))
                .then(|| {
                    (
                        task.provider,
                        task.title.clone(),
                        task.repo_root.clone(),
                        task.worktree_path.clone(),
                    )
                })
            });
            let Some((provider, title, repository, worktree)) = launch else {
                drop(domain);
                self.task_toast("Task is no longer waiting for an Agent terminal");
                return;
            };
            (
                provider,
                title,
                repository,
                worktree,
                failed_terminal_retry,
                native_recovery,
            )
        };
        let launch =
            match crate::agent_task::AgentLaunchSpec::resolve(provider, &repository, &worktree) {
                Ok(launch) => launch,
                Err(error) => {
                    if failed_terminal_retry.is_none() && !native_recovery {
                        // update_status preserves TerminalFallback provenance, so
                        // a failed compatibility launch remains terminal-only.
                        let _ = self.agent_tasks.borrow_mut().task_manager.update_status(
                            task_id,
                            TaskStatus::Created,
                            Some(error.to_string()),
                        );
                    }
                    self.task_toast(error.to_string());
                    return;
                }
            };
        let prepared_launch = {
            let domain = self.agent_tasks.borrow();
            let Some(task) = domain.task_manager.get(task_id) else {
                return;
            };
            let authored = task.brief.is_some();
            agent_task_ui::prepare_authored_terminal(task, self.task_prompt_policy(), launch)
                .map(|launch| (launch, authored))
        };
        let (launch, authored) = match prepared_launch {
            Ok(prepared) => prepared,
            Err(error) => {
                self.task_toast(error);
                return;
            }
        };
        if failed_terminal_retry.is_none() && !native_recovery {
            let _ = self.agent_tasks.borrow_mut().task_manager.update_status(
                task_id,
                TaskStatus::Starting,
                None,
            );
        }

        let session_name = format!(
            "{} · {}",
            provider.display_name(),
            crate::review_text::visible_bounded(&title, 96)
        );
        let serial = self.next_task_terminal_serial();
        let session_id = agent_task_ui::terminal_session_id(serial);
        let leaf = self.add_task_terminal_tab(
            &session_name,
            launch.argv,
            Some(worktree.to_string_lossy().into_owned()),
            TaskSpawnExtras {
                role: TaskTerminalRole::Agent,
                env_extra: Vec::new(),
                pinned_directory: None,
                on_launched: None,
            },
        );
        leaf.set_task_session_id(&session_id);

        let binding = {
            let mut domain = self.agent_tasks.borrow_mut();
            if let Some(old_session) = failed_terminal_retry.as_deref() {
                domain.task_manager.bind_terminal_retry_session(
                    task_id,
                    old_session,
                    session_id.clone(),
                )
            } else if native_recovery {
                domain
                    .task_manager
                    .bind_native_terminal_fallback_session(task_id, session_id.clone())
            } else {
                domain
                    .task_manager
                    .bind_terminal_session(task_id, session_id.clone())
            }
        };
        if let Err(error) = binding {
            // The pane never gained task authority; close it so a stray shell
            // cannot linger inside the task worktree.
            leaf.kill();
            if failed_terminal_retry.is_none() && !native_recovery {
                let _ = self.agent_tasks.borrow_mut().task_manager.update_status(
                    task_id,
                    TaskStatus::Created,
                    Some(error.to_string()),
                );
            }
            self.task_toast(error.to_string());
            return;
        }

        if native_recovery {
            self.agent_tasks
                .borrow_mut()
                .agent_runtime
                .clear_retained(task_id);
        }
        // No explicit persist: the Notebook page-added signal already queues
        // the snapshot, and the pruning side drops this tab from it.
        self.task_toast(if authored {
            format!(
                "Opened {} · Task brief: {}. Ask the Agent to read this file before working.",
                provider.display_name(),
                crate::agent_task::pty_task_brief_relative()
            )
        } else {
            format!(
                "Opened {} in an isolated task terminal; task context remains in Forge",
                provider.display_name()
            )
        });
    }

    /// Open only the already admitted host PTY. Closing or exiting this
    /// helper is a view event; the host alone reduces validation outcomes.
    fn open_hosted_validation_terminal(
        &self,
        task_id: TaskId,
        terminal: jterm_core::agent_workspace::OwnedTerminalDescriptor,
    ) {
        let session_id = self
            .agent_tasks
            .borrow()
            .task_manager
            .get(task_id)
            .and_then(|task| task.validation.terminal_session_id.clone());
        let Some(session_id) = session_id else {
            self.task_toast("Validation is no longer bound to this task");
            return;
        };
        if terminal.id.0 != format!("jterm:validation:{task_id}:{session_id}") {
            self.task_toast("A newer validation replaced this transcript; open its current output");
            return;
        }
        if self
            .existing_task_terminal(Some(&session_id), TaskTerminalRole::Validation)
            .is_some()
        {
            self.focus_task_terminal(task_id, TaskTerminalRole::Validation);
            return;
        }
        let launch = match jterm_core::agent_workspace::owned_terminal_launch(&terminal) {
            Ok(launch) => launch,
            Err(error) => {
                self.task_toast(error);
                return;
            }
        };
        let leaf = self.add_hosted_attachment_tab(terminal.label, launch);
        leaf.set_task_role(TaskTerminalRole::Validation);
        leaf.set_task_session_id(&session_id);
        unsafe {
            leaf.root_widget().set_data(HOSTED_VALIDATION_VIEW, true);
        }
    }

    /// Request a host-owned attempt, or prepare a local task's exact command
    /// in a fresh PTY with its validated cwd descriptor retained until spawn.
    fn start_task_validation(&self, task_id: TaskId) {
        let hosted = self
            .agent_tasks
            .borrow()
            .agent_runtime
            .conversation_id(task_id)
            .is_some();
        if hosted {
            let result = self
                .agent_tasks
                .borrow_mut()
                .agent_runtime
                .start_hosted_validation(task_id);
            if let Err(error) = result {
                self.task_toast(error.to_string());
            }
            self.ensure_agent_tasks_timer();
            return;
        }

        let next_attempt = {
            let domain = self.agent_tasks.borrow();
            match domain.task_manager.next_validation_attempt(task_id) {
                Ok(attempt) => attempt,
                Err(error) => {
                    drop(domain);
                    self.task_toast(error.to_string());
                    return;
                }
            }
        };
        let prepared = {
            let domain = self.agent_tasks.borrow();
            let Some(task) = domain.task_manager.get(task_id) else {
                drop(domain);
                self.task_toast("Task is no longer available");
                return;
            };
            match crate::agent_task::prepare_task_validation(task) {
                Ok(prepared) => prepared,
                Err(error) => {
                    drop(domain);
                    self.task_toast(format!("Could not prepare validation: {error}"));
                    return;
                }
            }
        };
        let argv = match agent_task_ui::validation_command_argv(
            Some(prepared.source_shell.as_str()),
            &prepared.command,
        ) {
            Ok(argv) => argv,
            Err(error) => {
                self.task_toast(format!("Could not resolve validation shell: {error}"));
                return;
            }
        };
        let task_title = {
            let domain = self.agent_tasks.borrow();
            match domain.task_manager.get(task_id) {
                Some(task) => task.title.clone(),
                None => {
                    drop(domain);
                    self.task_toast("Task is no longer available");
                    return;
                }
            }
        };
        let session_name = format!(
            "Validate #{} · {}",
            next_attempt,
            crate::review_text::visible_bounded(&task_title, 88)
        );
        let pinned_path = prepared.pinned_cwd.proc_path();
        let env_extra: Vec<(String, String)> = agent_task_ui::VALIDATION_ENV_OVERRIDES
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        // The synthetic identity is minted before the tab so the
        // spawn-resolved hook can release exactly this terminal's pin.
        let serial = self.next_task_terminal_serial();
        let session_id = agent_task_ui::terminal_session_id(serial);
        let pin_session = session_id.clone();
        let domain_for_launch = self.agent_tasks.clone();
        let on_launched: Box<dyn FnOnce()> = Box::new(move || {
            domain_for_launch
                .borrow_mut()
                .pending_validation_pins
                .remove(&pin_session);
        });
        let leaf = self.add_task_terminal_tab(
            &session_name,
            argv,
            Some(pinned_path.to_string_lossy().into_owned()),
            TaskSpawnExtras {
                role: TaskTerminalRole::Validation,
                env_extra,
                pinned_directory: Some(prepared.pinned_cwd.as_fd()),
                on_launched: Some(on_launched),
            },
        );
        leaf.set_task_session_id(&session_id);

        let binding = {
            let mut domain = self.agent_tasks.borrow_mut();
            domain
                .task_manager
                .bind_validation_session(task_id, session_id.clone())
        };
        if let Err(error) = binding {
            leaf.kill();
            self.task_toast(error.to_string());
            return;
        }
        // Hold the validated descriptor open until the spawn resolves (or the
        // pane dies trying); see the spawn hook and the task terminal exit
        // paths.
        self.agent_tasks
            .borrow_mut()
            .pending_validation_pins
            .insert(session_id, prepared);
        self.task_toast(format!(
            "Validation #{next_attempt} is running in the isolated task worktree"
        ));
    }

    /// A pane process exited and its leaf carried a task marker. Apply the
    /// authoritative exit to the task model before the pane collapses.
    pub(crate) fn note_task_terminal_exited(&self, leaf: &PaneLeaf, exit_code: i32) {
        if is_hosted_validation_view(leaf) {
            return;
        }
        let Some((session_id, role)) = leaf.task_session_id().zip(leaf.task_role()) else {
            return;
        };
        let (outcome, panel_visible) = {
            let mut domain = self.agent_tasks.borrow_mut();
            domain.pending_validation_pins.remove(&session_id);
            domain
                .task_manager
                .handle_terminal_session_exit(&session_id, Some(exit_code));
            let outcome = domain
                .task_manager
                .handle_terminal_session_closed(&session_id)
                .and_then(|task_id| {
                    (role == TaskTerminalRole::Validation)
                        .then(|| {
                            agent_task_ui::task_validation_feedback(
                                &domain.task_manager,
                                task_id,
                                &session_id,
                            )
                        })
                        .flatten()
                });
            (outcome, domain.panel_visible)
        };
        if let Some(message) = outcome {
            agent_task_ui::show_task_feedback(&self.toast_overlay, &message);
        }
        if panel_visible {
            self.sync_tasks_panel();
        }
    }

    /// No child-exited signal follows a rejected spawn. Record the
    /// missing result while retaining the pane's diagnostic and task binding
    /// for retry; do not invent an exit code or call this user cancellation.
    pub(crate) fn note_task_terminal_launch_failed(&self, leaf: &PaneLeaf) {
        if is_hosted_validation_view(leaf) {
            return;
        }
        let Some(session_id) = leaf.task_session_id() else {
            return;
        };
        let panel_visible = {
            let mut domain = self.agent_tasks.borrow_mut();
            domain.pending_validation_pins.remove(&session_id);
            domain
                .task_manager
                .handle_terminal_session_exit(&session_id, None);
            domain.panel_visible
        };
        if panel_visible {
            self.sync_tasks_panel();
        }
    }

    /// A task-terminal pane is being removed without a process-exit signal
    /// (the user closed its tab). This is the close half of ember's
    /// exit/closed split: a validation still marked Running becomes Cancelled
    /// rather than silently retaining a stale Running state, and any retained
    /// cwd pin is released. Safe to call after `note_task_terminal_exited`:
    /// the reducer ignores closes for terminals already in a terminal state.
    pub(crate) fn note_task_terminal_closed(&self, leaf: &PaneLeaf) {
        if is_hosted_validation_view(leaf) {
            return;
        }
        let Some(session_id) = leaf.task_session_id() else {
            return;
        };
        let (closed, panel_visible) = {
            let mut domain = self.agent_tasks.borrow_mut();
            domain.pending_validation_pins.remove(&session_id);
            let closed = domain
                .task_manager
                .handle_terminal_session_closed(&session_id)
                .is_some();
            (closed, domain.panel_visible)
        };
        if closed && panel_visible {
            self.sync_tasks_panel();
        }
    }

    /// Push the composed panel state. Rows are rebuilt from the domain every
    /// time; the panel never holds its own task copies.
    pub(crate) fn sync_tasks_panel(&self) {
        {
            let d = self.agent_tasks.borrow();
            let selected = d.selected_task.and_then(|id| d.task_manager.get(id));
            crate::eva_companion::observe_task(
                self.window.upcast_ref(),
                selected,
                selected.is_some_and(|task| d.task_interrupted(task.id)),
            );
        }
        let policy = self.task_prompt_policy();
        let native_ai_enabled = policy.share_command_context;
        let mut agent_terminals = HashSet::new();
        let mut validation_terminals = HashSet::new();
        for leaf in self.configuration_leaves() {
            if let Some(identity) = leaf.task_session_id() {
                match leaf.task_role() {
                    Some(TaskTerminalRole::Agent) => {
                        agent_terminals.insert(identity);
                    }
                    Some(TaskTerminalRole::Validation) => {
                        validation_terminals.insert(identity);
                    }
                    None => {}
                }
            }
        }

        let domain = self.agent_tasks.borrow();
        let rows: Vec<TaskRowSnapshot> = domain
            .task_manager
            .tasks()
            .iter()
            .map(|task| TaskRowSnapshot {
                id: task.id,
                title: task.title.clone(),
                provider: task.provider,
                status: task.status,
                interrupted: domain.task_interrupted(task.id),
                runtime_kind: task.runtime_kind,
                branch: task.branch.clone(),
                has_agent_terminal: task
                    .terminal_session_id
                    .as_ref()
                    .is_some_and(|id| agent_terminals.contains(id)),
                has_validation_terminal: domain
                    .agent_runtime
                    .hosted_validation_terminal(task.id)
                    .is_some()
                    || task
                        .validation
                        .terminal_session_id
                        .as_ref()
                        .is_some_and(|id| validation_terminals.contains(id)),
                has_active_agent_stream: domain.task_manager.has_active_agent_event_stream(task.id),
                native_preparing: domain.agent_runtime.has_preparing(task.id),
                validation_status: task.validation.status,
                validation_attempt: task.validation.attempt,
                needs_attention: task.needs_attention(),
                status_detail: task.status_detail.clone(),
                validation_detail: validation_history_preview(
                    task.validation.status_detail.as_deref(),
                    domain.agent_runtime.hosted_validation_snapshot(task.id),
                    1024,
                    false,
                ),
            })
            .collect();

        let selected = domain
            .selected_task
            .filter(|id| domain.task_manager.get(*id).is_some());
        let detail = selected.and_then(|id| {
            let task = domain.task_manager.get(id)?;
            let agent = task
                .terminal_session_id
                .as_ref()
                .is_some_and(|id| agent_terminals.contains(id));
            let validation = domain
                .agent_runtime
                .hosted_validation_terminal(id)
                .is_some()
                || task
                    .validation
                    .terminal_session_id
                    .as_ref()
                    .is_some_and(|id| validation_terminals.contains(id));
            task_detail_sync(&domain, id, native_ai_enabled, agent, validation)
        });

        let create_hint = if domain.pending_task_creation.is_some() {
            "Creating the isolated task worktree…".to_string()
        } else if !native_ai_enabled {
            "Enable AI and command-context sharing in Settings to start a native Agent. Existing terminal sessions remain available."
                .to_string()
        } else {
            String::new()
        };
        // Hidden tasks stay in the projection so the panel can offer them for
        // restore; its scope excludes them from every ordinary view. The
        // panel chooses the final order, so no intermediate sort happens here.
        let dashboard = crate::agent_task::DashboardSnapshot::project_unsorted(
            domain.task_manager.tasks(),
            |id| crate::agent_task::DashboardActivity {
                has_active_agent_stream: domain.task_manager.has_active_agent_event_stream(id),
                native_preparing: domain.agent_runtime.has_preparing(id),
                ..Default::default()
            },
            Default::default(),
        );
        let workspaces = domain
            .task_manager
            .tasks()
            .iter()
            .map(|task| (task.id, task.repo_root.clone()))
            .collect();
        let sync = TasksPanelSync {
            rows,
            workspaces,
            dashboard,
            selected,
            detail: detail.map(Box::new),
            create_enabled: true,
            create_hint,
            pending_creation: domain.pending_task_creation.is_some(),
        };
        drop(domain);
        self.tasks_panel.sync(sync);
        super::reference_shell::refresh_task_overview(self);
    }
}

/// Everything the detail pane renders for the selected task, resolved once
/// against the live domain so the view never reaches into it.
fn task_detail_sync(
    domain: &AgentTaskDomain,
    task_id: TaskId,
    native_ai_enabled: bool,
    can_focus_terminal: bool,
    can_focus_validation: bool,
) -> Option<TaskDetailSync> {
    let task = domain.task_manager.get(task_id)?;
    // One shared view per provider change; idle ticks reuse it.
    let view = domain.agent_runtime.shared_snapshot(task_id);
    let has_stream = domain.task_manager.has_active_agent_event_stream(task_id);
    let native_idle = task.status == TaskStatus::ReadyForReview
        && has_stream
        && view
            .as_ref()
            .is_some_and(|view| view.phase == CodexAppServerPhase::Ready);
    let native_preparing = domain.agent_runtime.has_preparing(task_id);
    let terminal_retry_available = domain
        .task_manager
        .terminal_retry_session_id(task_id)
        .is_ok();
    let native_terminal_fallback_available = domain.agent_runtime.can_continue_in_terminal(task_id)
        && domain
            .task_manager
            .native_terminal_fallback_eligible(task_id)
            .is_ok();
    let interrupted = domain.task_interrupted(task_id);
    let mut status_line = row_status_line(&TaskRowSnapshot {
        id: task.id,
        title: task.title.clone(),
        provider: task.provider,
        status: task.status,
        interrupted,
        runtime_kind: task.runtime_kind,
        branch: task.branch.clone(),
        has_agent_terminal: task.terminal_session_id.is_some(),
        has_validation_terminal: task.validation.terminal_session_id.is_some(),
        has_active_agent_stream: has_stream,
        native_preparing,
        validation_status: task.validation.status,
        validation_attempt: task.validation.attempt,
        needs_attention: task.needs_attention(),
        status_detail: task.status_detail.clone(),
        validation_detail: validation_history_preview(
            task.validation.status_detail.as_deref(),
            domain.agent_runtime.hosted_validation_snapshot(task.id),
            1024,
            false,
        ),
    });
    if let Some(detail) = &task.status_detail {
        status_line = format!("{status_line} · {detail}");
    }
    if task.validation.attempt > 0 {
        status_line = format!(
            "{status_line} · validation #{} {}",
            task.validation.attempt,
            task.validation.status.label()
        );
        if let Some(detail) = &task.validation.status_detail {
            status_line = format!("{status_line} · {detail}");
        }
    }

    let can_start_terminal = (task.status == TaskStatus::Created
        && matches!(task.runtime_kind, TaskRuntimeKind::Unassigned)
        && !native_preparing)
        || (task.status == TaskStatus::Created
            && matches!(
                task.runtime_kind,
                TaskRuntimeKind::Terminal | TaskRuntimeKind::TerminalFallback
            ))
        || native_terminal_fallback_available
        || (task.status == TaskStatus::Failed && terminal_retry_available);
    let follow_up_hint = if native_idle && !native_ai_enabled {
        "Enable AI features and command-context sharing before sending another turn".to_string()
    } else if native_idle {
        format!(
            "{} session · Enter for a new line · Ctrl+Enter to send. Finish the session when ready to validate.",
            task.provider.display_name()
        )
    } else {
        String::new()
    };
    let diff = domain
        .agent_diff
        .requested_cwd()
        .filter(|requested| *requested == task.worktree_path)
        .map(|_| DiffSync {
            header: format!(
                "git diff {} · {}",
                domain.agent_diff.requested_base().unwrap_or("HEAD"),
                crate::agent_task::diff::visible_diff_cwd(&task.worktree_path)
            ),
            scope: if domain.agent_diff.requested_base() == Some("HEAD")
                || domain.agent_diff.requested_base().is_none()
            {
                "Current working tree; this view can include changes that predate the Agent task."
                    .to_string()
            } else {
                "Compared with the immutable task baseline; includes Agent commits plus current working-tree changes."
                    .to_string()
            },
            loading: domain.agent_diff.state().loading,
            error: domain.agent_diff.state().error.clone(),
            truncated: domain.agent_diff.state().truncated,
            text: domain.agent_diff.state().text.clone(),
        });

    let mut inspector = agent_task_ui::task_inspector_text(task, interrupted);
    if let Some(history) = validation_history_preview(
        None,
        domain.agent_runtime.hosted_validation_snapshot(task_id),
        8192,
        true,
    ) {
        inspector.push_str("\n\n");
        inspector.push_str(&history);
    }

    // Redaction may remove a recipe from this display replica. The host
    // retains the original task's review mode without exposing its command.
    let manual_review = domain
        .agent_runtime
        .hosted_manual_review(task_id)
        .unwrap_or_else(|| task.requires_manual_review());
    let archived = task.status == TaskStatus::Archived;
    let archive_check = domain.task_manager.can_archive(task_id);
    Some(TaskDetailSync {
        repair: domain
            .agent_runtime
            .hosted_repair_view(task_id)
            .map(Into::into),
        id: task.id,
        provider: task.provider,
        archived,
        can_archive: !archived && archive_check.is_ok(),
        archive_note: (!archived && archive_check.is_err()).then(|| ARCHIVE_BLOCKED.to_string()),
        can_restore: archived && task.archived_from.is_some(),
        title: task.title.clone(),
        status_line,
        interrupted,
        branch: task.branch.clone(),
        inspector,
        validation_status: task.validation.status,
        guidance: if interrupted {
            crate::agent_task::TaskGuidance {
                title: "Review the unconfirmed result",
                detail: agent_task_ui::INTERRUPTED_TASK_REVIEW,
                reason: None,
            }
        } else {
            crate::agent_task::TaskGuidance::from_task(
                task,
                crate::agent_task::DashboardActivity {
                    has_agent_terminal: can_focus_terminal,
                    has_validation_terminal: can_focus_validation,
                    has_active_agent_stream: has_stream,
                    native_preparing,
                },
            )
        },
        native_label: if domain.agent_runtime.can_resume_codex(task_id) {
            "Resume native".into()
        } else {
            format!("Start {}", task.provider.display_name())
        },
        manual_review,
        can_accept_review: manual_review
            && task.status == TaskStatus::ReadyForReview
            && task.validation.status == TaskValidationStatus::NotRun
            && !has_stream,
        approvals: view
            .as_ref()
            .map(|snapshot| snapshot.pending_approvals.clone())
            .unwrap_or_default(),
        completed_turns: view.as_ref().map_or(0, |snapshot| snapshot.completed_turns),
        stream: view,
        can_start_native: native_ai_enabled
            && !native_preparing
            && (domain.agent_runtime.can_resume_codex(task_id)
                || (task.provider.supports_native_driver()
                    && (task.brief.is_some() || task.source_context.is_some())
                    && task.status == TaskStatus::Created
                    && task.runtime_kind == TaskRuntimeKind::Unassigned)),
        can_start_terminal,
        can_focus_terminal,
        can_focus_validation,
        can_stop: (native_preparing || has_stream) && !native_idle,
        can_finish: native_idle,
        can_run_validation: !manual_review
            && (if domain.agent_runtime.conversation_id(task_id).is_some() {
                domain.agent_runtime.can_start_hosted_validation(task_id)
            } else {
                task.validation_command().is_some()
            })
            && task.status == TaskStatus::ReadyForReview
            && task.validation.status != TaskValidationStatus::Running
            && !has_stream,
        can_complete: !manual_review
            && task.status == TaskStatus::ReadyForReview
            && task.validation.status == TaskValidationStatus::Passed
            && !has_stream,
        can_follow_up: native_idle
            && native_ai_enabled
            && domain.agent_runtime.can_prompt_native(task_id),
        follow_up_hint,
        diff,
    })
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    #[ignore = "requires an isolated GTK process and display"]
    fn task_terminal_focus_tracks_reordered_split_and_closed_leaf() {
        gtk4::init().expect("GTK display");
        let create = |identity: &str| {
            let view = Rc::new(crate::terminal::VteTerminalView::new(
                Rc::new(RefCell::new(crate::config::Config::safe_defaults())),
                &["/forge-test/no-process".into()],
                None,
                None,
                &[],
                Vec::new(),
                None,
            ));
            let leaf = PaneLeaf::Vte(view);
            leaf.attach_to(&leaf.root_widget());
            leaf.set_task_session_id(identity);
            leaf.set_task_role(TaskTerminalRole::Agent);
            leaf
        };
        let a = create("task-first");
        let b = create("task-second");
        let c = create("task-other");
        let split = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        split.set_start_child(Some(&a.root_widget()));
        split.set_end_child(Some(&b.root_widget()));
        let notebook = gtk4::Notebook::new();
        notebook.append_page(&split, None::<&gtk4::Widget>);
        notebook.append_page(&c.root_widget(), None::<&gtk4::Widget>);
        let window = gtk4::Window::new();
        window.set_default_size(700, 400);
        window.set_child(Some(&notebook));
        window.present();
        let settle = || {
            let until = std::time::Instant::now() + Duration::from_millis(120);
            while std::time::Instant::now() < until {
                while glib::MainContext::default().iteration(false) {}
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        settle();
        let target = agent_task_ui::resolve_task_terminal(
            Some("task-second"),
            [&c, &b, &a]
                .into_iter()
                .map(|leaf| (leaf.task_session_id().unwrap(), leaf.clone())),
        )
        .unwrap();
        assert!(focus_task_leaf(&notebook, &target));
        settle();
        assert!(b.focus_widget().has_focus());
        assert_eq!(notebook.current_page(), notebook.page_num(&split));
        let count = notebook.n_pages();
        notebook.reorder_child(&split, Some(1));
        assert!(focus_task_leaf(&notebook, &target));
        settle();
        assert_eq!(notebook.current_page(), Some(1));
        assert!(b.focus_widget().has_focus());
        assert_eq!(notebook.n_pages(), count);
        let split_widget = split.clone().upcast::<gtk4::Widget>();
        let zoom =
            crate::ui::detach_leaf_for_zoom(&notebook, &split_widget, &a.root_widget()).unwrap();
        assert!(
            !focus_task_leaf(&notebook, &target),
            "hidden split leaf must first be restored"
        );
        crate::ui::restore_zoomed_leaf(&notebook, &zoom).unwrap();
        assert!(focus_task_leaf(&notebook, &target));
        settle();
        assert!(b.focus_widget().has_focus());
        split.set_end_child(None::<&gtk4::Widget>);
        let replacement = create("replacement");
        split.set_end_child(Some(&replacement.root_widget()));
        assert!(
            !focus_task_leaf(&notebook, &target),
            "a replacement at the same slot is not the old terminal"
        );
        assert_eq!(notebook.n_pages(), count);
        window.close();
        for leaf in [&a, &b, &c, &replacement] {
            let _ = PaneLeaf::detach_from(&leaf.root_widget());
        }
    }
}

#[cfg(test)]
mod disabled_task_lifecycle_tests {
    use super::*;

    #[test]
    fn opt_out_preserves_stop_and_review_but_never_starts_work() {
        let task = TaskId::new();
        let approval = crate::agent_task::ApprovalId::new();
        for action in [
            TaskPanelAction::CreateFromBlock,
            TaskPanelAction::StartNative(task),
            TaskPanelAction::StartTerminal(task),
            TaskPanelAction::FollowUp(agent_task_ui::TaskFollowUpRequest::new(
                task,
                "next turn".into(),
            )),
            TaskPanelAction::Approve(task, approval),
            TaskPanelAction::RunValidation(task),
        ] {
            assert!(task_action_allowed(true, &action));
            assert!(!task_action_allowed(false, &action));
            assert!(
                task_action_allowed(true, &action),
                "re-enable restores access"
            );
        }
        for action in [
            TaskPanelAction::Select(task),
            TaskPanelAction::Close,
            TaskPanelAction::StopCodex(task),
            TaskPanelAction::FinishCodex(task),
            TaskPanelAction::Deny(task, approval),
            TaskPanelAction::FocusTerminal(task),
            TaskPanelAction::FocusValidation(task),
            TaskPanelAction::ReviewDiff(task),
            TaskPanelAction::Archive(task),
            TaskPanelAction::Complete(task),
        ] {
            assert!(task_action_allowed(false, &action));
        }
    }

    #[test]
    fn drain_survives_opt_out_without_registering_or_starting_new_work() {
        let source = include_str!("task_ops.rs");
        let tick = source
            .split("pub(crate) fn agent_tasks_tick(")
            .nth(1)
            .unwrap()
            .split("fn existing_task_terminal(")
            .next()
            .unwrap();
        let before_poll = tick.split(".poll(").next().unwrap();
        assert!(!before_poll.contains("if self.config.borrow().agent_tasks_enabled"));
        assert!(
            tick.contains(".has_any_activity()"),
            "cleanup remains scheduled even with no task rows"
        );
        assert!(tick.contains("if self.config.borrow().agent_tasks_enabled {"));
        assert!(tick.contains("its worktree was preserved without starting an agent"));
        let policy = source
            .split("fn task_prompt_policy(")
            .nth(1)
            .unwrap()
            .split("\n    }")
            .next()
            .unwrap();
        assert!(policy.contains("policy.share_command_context &= config.agent_tasks_enabled"));
        let dispatch = source
            .split("pub(crate) fn execute_task_panel_action(")
            .nth(1)
            .unwrap()
            .split("fn decide_native_approval(")
            .next()
            .unwrap();
        assert!(dispatch
            .contains("task_action_allowed(self.config.borrow().agent_tasks_enabled, &action)"));
        assert!(
            dispatch.contains(".cancel(task_id)"),
            "Stop keeps the requested stable identity"
        );
    }
}

#[cfg(test)]
mod hosted_validation_history_tests {
    use super::validation_history_preview;
    use jterm_core::agent_workspace::HostedValidationSnapshot;

    #[test]
    fn saved_output_is_readable_without_a_terminal_and_safe_for_both_views() {
        let secret = format!("sk-{}", "x".repeat(32));
        let history = HostedValidationSnapshot {
            run_id: "synthetic-validation".into(),
            evidence: None,
            shell_validation: None,
            preparing: false,
            terminal: None,
            output: format!("first line\n{secret}\n\u{1b}[31m\u{202e}failure"),
            output_truncated: true,
        };
        let detail = validation_history_preview(None, Some(&history), 8192, true).unwrap();
        assert!(detail.contains("first line\n"));
        assert!(detail.contains("earlier output was not retained"));
        assert!(detail.contains("REDACTED"));
        assert!(!detail.contains(&secret));
        assert!(!detail.contains('\u{1b}'));
        assert!(!detail.contains('\u{202e}'));
        let row =
            validation_history_preview(Some("Host restarted"), Some(&history), 96, false).unwrap();
        assert!(row.starts_with("Host restarted"));
        assert!(row.len() <= 96);
        assert!(!row.contains('\n'));
        assert!(!row.contains(&secret));
    }
}

fn dispatch_reviewed_repair(
    runtime: &mut crate::agent_task::AgentRuntimeManager,
    selected: Option<TaskId>,
    action: TaskPanelAction,
) -> Result<(), String> {
    if let TaskPanelAction::ApplyRepair(_, _, token) | TaskPanelAction::ResolveRepair(_, _, token) =
        &action
    {
        if !token.claim() {
            return Err("The displayed repair approval has expired. Review it again.".into());
        }
    }
    let target = match &action {
        TaskPanelAction::ReviewRepair(id, _)
        | TaskPanelAction::ApplyRepair(id, _, _)
        | TaskPanelAction::ReviewRepairResolution(id)
        | TaskPanelAction::ResolveRepair(id, _, _) => *id,
        _ => return Err("This is not a repair action.".into()),
    };
    if selected != Some(target) {
        return Err("The selected task changed. Review the repair again.".into());
    }
    let view = runtime
        .hosted_repair_view(target)
        .ok_or("Repair controls are unavailable for this task.")?;
    if view.busy {
        return Err("Wait for the current repair request to finish.".into());
    }
    match action {
        TaskPanelAction::ReviewRepair(_, source) => {
            if !view.can_review || !view.candidates.iter().any(|(id, _)| *id == source) {
                return Err("Choose a current accepted repair task.".into());
            }
            runtime.review_hosted_repair(target, source)
        }
        TaskPanelAction::ApplyRepair(_, digest, _) => {
            if view.error.is_some()
                || !view.can_review
                || view
                    .review
                    .as_ref()
                    .is_none_or(|review| review.digest != digest)
            {
                return Err(
                    "The displayed repair approval is no longer current. Review it again.".into(),
                );
            }
            runtime.apply_hosted_repair(target, &digest)
        }
        TaskPanelAction::ReviewRepairResolution(_) => {
            if view.pending_operation.is_none() {
                return Err("There is no interrupted repair to review.".into());
            }
            runtime.review_hosted_repair_resolution(target)
        }
        TaskPanelAction::ResolveRepair(_, digest, _) => {
            if view.error.is_some()
                || view.pending_operation.is_none()
                || view
                    .resolution
                    .as_ref()
                    .is_none_or(|review| review.digest != digest)
            {
                return Err("The observed repair outcome changed. Review it again.".into());
            }
            runtime.resolve_hosted_repair(target, &digest)
        }
        _ => unreachable!(),
    }
    .map_err(|error| error.to_string())
}
