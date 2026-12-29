//! Unified fuzzy command palette over actions, persistent history, workflows
//! and the review-first AI command entry.

use adw::prelude::*;
use gtk4::gdk::{Key, ModifierType};
use gtk4::{
    Box as GBox, Button, EventControllerKey, Image, Label, ListBox, Orientation, ScrolledWindow,
    SearchEntry, Spinner,
};
use jterm_core::command_history::RecentHistory;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use super::command_review::{
    set_review_feedback, CommandReviewCard, CommandReviewSpec, ReviewPresentation,
};
use super::dialogs::reveal_dialog_selection;
use super::UiState;
use crate::block_view::TermView;
use crate::find_input::FindInput;
use crate::keybindings::{Action, KeybindingMap};
use crate::list_paging::ListMove;
use crate::palette::{
    history_age, Accept, Entry, HistoryEntry, HistoryMatches, PaletteMode, Query,
    MAX_PALETTE_QUERY_CHARS,
};

const PALETTE_CONTENT_WIDTH: i32 = 620;

/// The live header search, action, history and workflow entry points all use
/// this constructor, so new palette modes retain the workspace surface scope.
fn unified_palette_dialog(mode: PaletteMode) -> adw::Dialog {
    let dialog = adw::Dialog::builder()
        .title(palette_title(mode))
        .content_width(PALETTE_CONTENT_WIDTH)
        .content_height(520)
        .build();
    super::reference_shell::style_workspace_dialog(&dialog);
    dialog
}

pub(super) fn fit_palette_width(dialog: &adw::Dialog, available_width: i32) {
    if available_width > 0 {
        let width = available_width.min(PALETTE_CONTENT_WIDTH);
        if dialog.content_width() != width {
            dialog.set_content_width(width);
        }
    }
}

/// One live review-first natural-language command suggestion. It is kept
/// separate from the multi-turn Shell Agent state machine, but intentionally
/// uses the same Block-pinned review surface and interaction vocabulary.
pub(crate) struct CommandSuggestionHandle {
    runtime: Rc<CommandSuggestionRuntime>,
}

impl CommandSuggestionHandle {
    pub(crate) fn shutdown(&self) {
        self.runtime.shutdown();
    }
}

struct CommandSuggestionRuntime {
    target: Rc<TermView>,
    config: Rc<RefCell<crate::config::Config>>,
    slot: Weak<RefCell<Option<CommandSuggestionHandle>>>,
    card: gtk4::Widget,
    review_box: GBox,
    status: Label,
    spinner: Spinner,
    stop: Button,
    retry: Button,
    request: String,
    cwd: String,
    shell: String,
    block_context: Option<crate::ai::BlockContext>,
    cancellation: RefCell<Option<crate::ai::AiCancellationToken>>,
    busy: Cell<bool>,
    alive: Cell<bool>,
}

impl CommandSuggestionRuntime {
    fn set_status(&self, message: &str, active: bool, error: bool) {
        self.status
            .set_text(&jterm_core::review_input::safe_inline_display(
                message,
                16 * 1024,
            ));
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
        if active {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
        self.stop.set_visible(active);
        self.stop.set_sensitive(active);
        self.retry.set_visible(!active && error && self.alive.get());
        self.retry
            .set_sensitive(!active && error && self.alive.get());
    }

    fn clear_review(&self) {
        while let Some(child) = self.review_box.first_child() {
            self.review_box.remove(&child);
        }
        self.review_box.set_visible(false);
    }

    fn stop_current_request(&self) {
        if !self.alive.get() || !self.busy.get() {
            return;
        }
        if let Some(cancellation) = self.cancellation.borrow().as_ref() {
            cancellation.cancel();
            self.stop.set_sensitive(false);
            self.set_status("Stopping this suggestion request…", true, false);
        }
    }

    fn request_model(runtime: Rc<Self>) {
        if !runtime.alive.get() || runtime.busy.get() {
            return;
        }
        let client = match crate::ai::client_from_config(&runtime.config.borrow()) {
            Ok(client) => client,
            Err(error) => {
                runtime.set_status(&error.to_string(), false, true);
                return;
            }
        };
        runtime.clear_review();
        runtime.busy.set(true);
        let provider = client.display_name();
        runtime.set_status(
            &format!("Drafting with {provider} for this Block pane…"),
            true,
            false,
        );
        let cancellation = crate::ai::AiCancellationToken::new();
        *runtime.cancellation.borrow_mut() = Some(cancellation.clone());
        let request = runtime.request.clone();
        let cwd = runtime.cwd.clone();
        let shell = runtime.shell.clone();
        let block_context = runtime.block_context.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if let Err(error) = crate::ai::spawn_request_worker("forge-command-suggestion", move || {
            let result = crate::ai::nl_to_command_with_context_blocking_cancellable(
                &client,
                &request,
                &cwd,
                &shell,
                std::env::consts::OS,
                block_context.as_ref(),
                &cancellation,
            );
            let _ = tx.send(result);
        }) {
            log::warn!("forge-command-suggestion could not start: {error}");
        }

        let rx = RefCell::new(rx);
        gtk4::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
            if !runtime.alive.get() {
                return gtk4::glib::ControlFlow::Break;
            }
            match rx.borrow().try_recv() {
                Ok(Ok(command)) => {
                    runtime.cancellation.borrow_mut().take();
                    runtime.busy.set(false);
                    runtime.set_status(
                        "Review the proposal below. Nothing has been inserted or run.",
                        false,
                        false,
                    );
                    Self::render_proposal(&runtime, command, &provider);
                    gtk4::glib::ControlFlow::Break
                }
                Ok(Err(error)) => {
                    runtime.cancellation.borrow_mut().take();
                    runtime.busy.set(false);
                    let message = if matches!(error, crate::ai::AiError::Cancelled) {
                        "Suggestion request stopped. Retry when ready.".to_string()
                    } else {
                        format!("Command suggestion failed: {error}")
                    };
                    runtime.set_status(&message, false, true);
                    gtk4::glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => gtk4::glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    runtime.cancellation.borrow_mut().take();
                    runtime.busy.set(false);
                    runtime.set_status(
                        "Command suggestion worker disconnected. Retry when ready.",
                        false,
                        true,
                    );
                    gtk4::glib::ControlFlow::Break
                }
            }
        });
    }

    fn render_proposal(runtime: &Rc<Self>, command: String, provider: &str) {
        runtime.clear_review();
        let command = match jterm_core::review_input::validate(&command) {
            Ok(command) => command.to_string(),
            Err(error) => {
                runtime.set_status(
                    &format!("AI returned an unsafe command: {error}. Regenerate to try again."),
                    false,
                    true,
                );
                return;
            }
        };
        runtime.review_box.set_visible(true);
        let review = CommandReviewCard::new(CommandReviewSpec {
            presentation: ReviewPresentation::Embedded,
            compact: runtime.config.borrow().block_compact,
            icon: "dialog-information-symbolic",
            title: "Command proposal".to_string(),
            badge: jterm_core::review_input::safe_inline_display(provider, 1024),
            description: format!("Generated for: {}", compact_one_line(&runtime.request, 140)),
            command,
            primary_label: "Insert for review".to_string(),
            primary_executes: false,
            auxiliary_label: None,
            secondary_label: Some("Regenerate".to_string()),
            close_button: false,
        });
        runtime.review_box.append(&review.root);

        if let Some(regenerate) = review.secondary.as_ref() {
            let weak = Rc::downgrade(runtime);
            regenerate.connect_clicked(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    Self::request_model(runtime);
                }
            });
        }
        {
            let weak = Rc::downgrade(runtime);
            let entry = review.entry.clone();
            let feedback = review.feedback.clone();
            review.primary.connect_clicked(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    Self::insert_for_review(runtime, &entry, &feedback);
                }
            });
        }
        {
            let weak = Rc::downgrade(runtime);
            let feedback = review.feedback.clone();
            review.entry.connect_activate(move |entry| {
                if let Some(runtime) = weak.upgrade() {
                    Self::insert_for_review(runtime, entry, &feedback);
                }
            });
        }
        review.focus();
    }

    fn insert_for_review(runtime: Rc<Self>, entry: &gtk4::Entry, feedback: &Label) {
        let command = match jterm_core::review_input::validate(&entry.text()) {
            Ok(command) => command.to_string(),
            Err(error) => {
                set_review_feedback(feedback, &format!("Cannot insert: {error}"), true);
                return;
            }
        };
        let prompt_status = runtime.target.command_prompt_status();
        if !prompt_status.is_ready() {
            set_review_feedback(feedback, prompt_status.blocked_message(), true);
            return;
        }
        runtime.target.grab_focus();
        if let Err(error) = runtime.target.write_input(command.as_bytes()) {
            set_review_feedback(
                feedback,
                &format!("Command was not inserted: {error}"),
                true,
            );
            return;
        }
        Self::dismiss(runtime);
    }

    fn dismiss(runtime: Rc<Self>) {
        if let Some(slot) = runtime.slot.upgrade() {
            let is_current = slot
                .borrow()
                .as_ref()
                .is_some_and(|handle| Rc::ptr_eq(&handle.runtime, &runtime));
            if is_current {
                slot.borrow_mut().take();
            }
        }
        runtime.shutdown();
    }

    fn shutdown(&self) {
        if !self.alive.replace(false) {
            return;
        }
        if let Some(cancellation) = self.cancellation.borrow_mut().take() {
            cancellation.cancel();
            if !cancellation.wait_for_inactive(std::time::Duration::from_millis(500)) {
                log::warn!("Timed out waiting for the command suggestion request to stop");
            }
        }
        self.busy.set(false);
        self.spinner.stop();
        self.target.remove_inline_notice(&self.card);
    }
}

fn compact_one_line(text: &str, max_chars: usize) -> String {
    let text = jterm_core::review_input::safe_inline_display(text, 16 * 1024);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn clear_rows_from(list: &ListBox, index: usize) {
    while let Some(row) = list.row_at_index(index as i32) {
        list.remove(&row);
    }
}

fn focused_palette_result(list: &ListBox) -> Option<gtk4::Widget> {
    list.root()?.focus().filter(|focus| focus.is_ancestor(list))
}

fn select_palette_row(list: &ListBox, row: &gtk4::ListBoxRow) {
    list.select_row(Some(row));
    // Space activates GTK's focused row, whereas Enter uses the selection.
    // Keep them together after Tab without moving focus out of the editor.
    if focused_palette_result(list).is_some() {
        row.grab_focus();
    }
}

fn render_rows(list: &ListBox, previous: &[Entry], entries: &[Entry]) {
    let prior_focus = focused_palette_result(list);
    clear_rows_from(list, previous.len().min(entries.len()));
    for (index, entry) in entries.iter().enumerate() {
        // Scores and tiers affect ordering only. Never recycle a row for a
        // different action, even if its clipped command looks identical.
        if let Some(old) = previous.get(index) {
            if old.label == entry.label
                && old.sublabel == entry.sublabel
                && old.right == entry.right
                && old.accept == entry.accept
            {
                continue;
            }
            if let Some(row) = list.row_at_index(index as i32) {
                list.remove(&row);
            }
        }
        let title = jterm_core::review_input::safe_inline_display(&entry.label, 16 * 1024);
        let available = entry.accept.is_available();
        let row = adw::ActionRow::builder()
            .title(&title)
            .use_markup(false)
            .activatable(available)
            .selectable(available)
            .focusable(available)
            .build();
        if let Some(subtitle) = entry.sublabel.as_deref() {
            row.set_subtitle(&jterm_core::review_input::safe_inline_display(
                subtitle,
                16 * 1024,
            ));
        }
        if let Some(right) = entry.right.as_deref() {
            let right = jterm_core::review_input::safe_inline_display(right, 4 * 1024);
            let label = Label::new(Some(&right));
            label.set_valign(gtk4::Align::Center);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            label.set_max_width_chars(14);
            label.set_tooltip_text(Some(&right));
            label.add_css_class("dim-label");
            label.add_css_class("palette-shortcut");
            row.add_suffix(&label);
        }
        list.insert(&row, index as i32);
    }
    if let Some(first) = list.row_at_index(0) {
        list.select_row(Some(&first));
        // GTK can leave focus empty or on a detached row until the next frame.
        // Hand it off now so keys immediately after a page turn still arrive.
        // Respect any newer focus owner, including the search editor.
        if prior_focus.is_some_and(|old| {
            list.root()
                .is_some_and(|root| root.focus().is_none_or(|current| current == old))
        }) {
            first.grab_focus();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaletteRefresh {
    Query,
    Sources,
    Previous,
    Next,
}

pub(super) type PaletteRefreshHandler = Rc<dyn Fn(&str, PaletteRefresh)>;

/// A background load can reorder rows. Match the action, original command or
/// workflow path, since labels may be clipped or shared by multiple entries.
fn refreshed_selection(previous: &[Entry], selected: usize, next: &[Entry]) -> Option<usize> {
    let selected = &previous.get(selected)?.accept;
    next.iter().position(|entry| entry.accept == *selected)
}

fn palette_navigation_hint(accept: Option<&Accept>) -> &'static str {
    match accept {
        Some(Accept::Action(_)) | Some(Accept::SetWallpaper(_)) => {
            "↑↓ Navigate  ·  ↵ Select  ·  Esc Close"
        }
        Some(Accept::TypeCommand(_)) => "↑↓ Navigate  ·  ↵ Insert for review  ·  Esc Close",
        Some(Accept::PrepareWorkflow(_)) => "↑↓ Navigate  ·  ↵ Prepare workflow  ·  Esc Close",
        Some(Accept::AskAi(_)) => "↑↓ Navigate  ·  ↵ Draft command  ·  Esc Close",
        Some(Accept::Unavailable) | None => "Esc Close",
    }
}

struct PaletteSnapshot {
    opened_at: Option<u64>,
    history: Arc<PaletteHistoryLoad>,
    workflows: Vec<crate::workflows::Workflow>,
}

const MAX_PALETTE_HISTORY: usize = 2_000;
const MAX_PALETTE_RESULTS: usize = 100;

struct PaletteHistoryLoad {
    entries: Vec<HistoryEntry>,
    tail_truncated: bool,
    failed: bool,
}

fn palette_history_result(result: std::io::Result<RecentHistory>) -> Result<RecentHistory, ()> {
    match result {
        Ok(records) => Ok(records),
        // The first persisted command creates the history file. Opening
        // the palette before then must not turn an empty history into an error.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(RecentHistory {
            records: Vec::new(),
            tail_truncated: false,
        }),
        Err(error) => {
            log::warn!("command palette history snapshot: {error}");
            Err(())
        }
    }
}

fn start_palette_history_load(
    live: Vec<HistoryEntry>,
    load: impl FnOnce() -> Result<RecentHistory, ()> + Send + 'static,
) -> jterm_core::workflows::BackgroundRefresh<PaletteHistoryLoad> {
    let state = jterm_core::workflows::BackgroundRefresh::new(PaletteHistoryLoad {
        entries: live.clone(),
        tail_truncated: false,
        failed: false,
    });
    state.refresh(move || match load() {
        Ok(persisted) => PaletteHistoryLoad {
            entries: merge_palette_history(live, persisted.records, MAX_PALETTE_HISTORY),
            tail_truncated: persisted.tail_truncated,
            failed: false,
        },
        Err(()) => PaletteHistoryLoad {
            entries: live,
            tail_truncated: false,
            failed: true,
        },
    });
    state
}

/// Merge newest-first live Block commands with the newest-first JSONL tail.
/// Live commands win duplicate identity because they are the UI's freshest
/// observation; persisted metadata remains available for older commands.
fn merge_palette_history(
    live: Vec<HistoryEntry>,
    persisted: Vec<jterm_core::command_history::CommandHistoryRecord>,
    limit: usize,
) -> Vec<HistoryEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let mut indices = std::collections::HashMap::new();
    let mut merged = Vec::with_capacity(limit.min(live.len().saturating_add(persisted.len())));
    for entry in live {
        if merged.len() == limit {
            break;
        }
        if !indices.contains_key(entry.command()) {
            indices.insert(entry.command().clone(), merged.len());
            merged.push(entry);
        }
    }
    let mut saved = std::collections::HashSet::new();
    for record in persisted {
        if !saved.insert(record.command.clone()) {
            continue;
        }
        if let Some(&i) = indices.get(record.command.as_str()) {
            merged[i].attach_recorded(record);
        } else if merged.len() < limit {
            if let Some(entry) = HistoryEntry::from_record(record) {
                indices.insert(entry.command().clone(), merged.len());
                merged.push(entry);
            }
        }
    }
    merged
}

fn palette_target_matches<T: PartialEq>(
    expected: Option<&T>,
    current: Option<&T>,
    mapped: bool,
) -> bool {
    mapped && expected.is_some() && expected == current
}

fn palette_title(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::History => "Command History",
        PaletteMode::Workflows => "Workflows",
        _ => "Command Palette",
    }
}

fn palette_placeholder(mode: PaletteMode) -> &'static str {
    match mode {
        PaletteMode::History => r#"Filter history · cmd:"cargo test" · tree:/project"#,
        PaletteMode::Workflows => "Filter workflows · > actions · @ history · ? ask AI",
        _ => "Search all · > actions · @ history · : workflows · ? ask AI",
    }
}

#[derive(Default)]
struct HistoryPages {
    matches: HistoryMatches,
    opened_at: Option<u64>,
    start: usize,
}

impl HistoryPages {
    /// Only a source refresh may follow the old selection to another page.
    /// An explicit page turn reuses the scores and selects the first new row.
    fn update(
        &mut self,
        reason: PaletteRefresh,
        query: &str,
        history: &[HistoryEntry],
        selected: Option<&Accept>,
    ) -> bool {
        match reason {
            PaletteRefresh::Next if self.has_next() => self.start += MAX_PALETTE_RESULTS,
            PaletteRefresh::Previous if self.has_previous() => self.start -= MAX_PALETTE_RESULTS,
            PaletteRefresh::Previous | PaletteRefresh::Next => return false,
            PaletteRefresh::Sources | PaletteRefresh::Query => {
                self.matches = HistoryMatches::search_at(query, history, self.opened_at);
                self.start = selected
                    .filter(|_| reason == PaletteRefresh::Sources)
                    .and_then(|accept| self.matches.position(history, accept))
                    .map_or(0, |position| {
                        position / MAX_PALETTE_RESULTS * MAX_PALETTE_RESULTS
                    });
            }
        }
        true
    }

    fn rows(&self, history: &[HistoryEntry]) -> Vec<Entry> {
        self.matches.page(history, self.start, MAX_PALETTE_RESULTS)
    }

    fn multiple(&self) -> bool {
        self.matches.len() > MAX_PALETTE_RESULTS
    }

    fn has_previous(&self) -> bool {
        self.start > 0
    }

    fn has_next(&self) -> bool {
        self.start + MAX_PALETTE_RESULTS < self.matches.len()
    }
}

fn palette_count(entries: &[Entry], history: Option<&HistoryPages>) -> String {
    if let Some(pages) = history.filter(|pages| pages.multiple()) {
        return format!(
            "{}–{} / {}",
            pages.start + 1,
            pages.start + entries.len(),
            pages.matches.len()
        );
    }
    match entries
        .iter()
        .filter(|entry| entry.accept.is_available())
        .count()
    {
        1 => "1 result".to_string(),
        MAX_PALETTE_RESULTS if history.is_none() => format!("{MAX_PALETTE_RESULTS} shown"),
        n => format!("{n} results"),
    }
}

fn palette_toggle_key(
    mode: PaletteMode,
    key: Key,
    state: ModifierType,
    bindings: &KeybindingMap,
) -> bool {
    let toggle = match mode {
        PaletteMode::History => Action::HistoryPalette,
        PaletteMode::Workflows => Action::WorkflowsPalette,
        _ => Action::ToggleCommandPalette,
    };
    crate::app::chord_from_gdk(key, state).and_then(|chord| bindings.lookup(&chord)) == Some(toggle)
}

struct HistoryPager {
    previous: Button,
    next: Button,
}

impl HistoryPager {
    fn new() -> Self {
        let button = |icon: &str, name: &str, shortcut: &str| {
            let button = Button::from_icon_name(icon);
            button.add_css_class("flat");
            button.set_tooltip_text(Some(&format!("{name} ({shortcut})")));
            button.update_property(&[
                gtk4::accessible::Property::Label(name),
                gtk4::accessible::Property::KeyShortcuts(shortcut),
            ]);
            // Keep Tab and Enter on the editor/results path. Both page
            // commands already have dedicated keyboard shortcuts.
            button.set_focus_on_click(false);
            button.set_focusable(false);
            button
        };
        Self {
            previous: button(
                "go-previous-symbolic",
                "Previous history page",
                "Alt+PageUp",
            ),
            next: button("go-next-symbolic", "Next history page", "Alt+PageDown"),
        }
    }

    fn sync(&self, pages: Option<&HistoryPages>) {
        let pages = pages.filter(|pages| pages.multiple());
        self.previous.set_visible(pages.is_some());
        self.next.set_visible(pages.is_some());
        self.previous
            .set_sensitive(pages.is_some_and(HistoryPages::has_previous));
        self.next
            .set_sensitive(pages.is_some_and(HistoryPages::has_next));
    }

    fn connect(&self, filter: &SearchEntry, input: &FindInput, refresh: &PaletteRefreshHandler) {
        for (button, reason) in [
            (&self.previous, PaletteRefresh::Previous),
            (&self.next, PaletteRefresh::Next),
        ] {
            let filter = filter.downgrade();
            let input = input.clone();
            let refresh = Rc::downgrade(refresh);
            button.connect_clicked(move |button| {
                if !button.is_sensitive() || input.resume_preedit() {
                    return;
                }
                if let (Some(filter), Some(refresh)) = (filter.upgrade(), refresh.upgrade()) {
                    if let Some(text) = filter.delegate().and_downcast::<gtk4::Text>() {
                        if !text.is_focus() {
                            text.grab_focus_without_selecting();
                        }
                    }
                    refresh(&filter.text(), reason);
                }
            });
        }
    }
}

impl UiState {
    /// The single UI boundary for review-only shell insertion. Every caller
    /// gets the same control-character rejection and visible failure instead
    /// of silently turning a multi-line value into submitted shell input.
    pub(crate) fn insert_review_text(&self, pane: &crate::ui::PaneLeaf, text: &str) -> bool {
        match pane.write_review_input(text) {
            Ok(()) => {
                pane.grab_focus();
                true
            }
            Err(error) => {
                log::warn!("refusing unsafe review-only shell input: {error}");
                let dialog = adw::AlertDialog::new(
                    Some("Command was not inserted"),
                    Some(&format!(
                        "This review-only action cannot insert the command because {error}."
                    )),
                );
                crate::ui::reference_shell::style_workspace_dialog(&dialog);
                dialog.add_response("ok", "OK");
                dialog.set_default_response(Some("ok"));
                dialog.present(Some(&self.window));
                false
            }
        }
    }

    fn palette_snapshot(
        &self,
    ) -> (
        PaletteSnapshot,
        jterm_core::workflows::BackgroundRefresh<PaletteHistoryLoad>,
    ) {
        let live = self
            .current_term_view()
            .map(|view| view.palette_history(MAX_PALETTE_HISTORY))
            .unwrap_or_default();
        let request = {
            let config = self.config.borrow();
            config
                .command_history_enabled
                .then(|| {
                    config.command_history_path.as_ref().map(|path| {
                        (
                            std::path::PathBuf::from(path),
                            (config.command_history_max_entries as usize).min(MAX_PALETTE_HISTORY),
                        )
                    })
                })
                .flatten()
        };
        let history = if let Some((path, limit)) = request {
            start_palette_history_load(live, move || {
                palette_history_result(jterm_core::command_history::read_recent_with_status(
                    &path, limit,
                ))
            })
        } else {
            jterm_core::workflows::BackgroundRefresh::new(PaletteHistoryLoad {
                entries: live,
                tail_truncated: false,
                failed: false,
            })
        };
        (
            PaletteSnapshot {
                opened_at: history_age::now_ms(),
                history: history.snapshot().value,
                workflows: self.workflow_library.snapshot().value.as_ref().clone(),
            },
            history,
        )
    }

    fn gather_palette_entries(&self, query: &Query, snapshot: &PaletteSnapshot) -> Vec<Entry> {
        let mut entries = crate::palette::gather_at(
            query,
            &self.keybinding_map.borrow(),
            &snapshot.history.entries,
            &snapshot.workflows,
            MAX_PALETTE_RESULTS,
            snapshot.opened_at,
        );
        crate::palette::mark_current_wallpaper(&mut entries, self.config.borrow().welcome_theme);
        if std::env::var_os("FORGE_SAFE_MODE").is_some() {
            for entry in &mut entries {
                if matches!(entry.accept, Accept::SetWallpaper(_)) {
                    entry.accept = Accept::Unavailable;
                    entry.sublabel = Some("Wallpaper changes are unavailable in safe mode".into());
                }
            }
            entries.retain(|entry| {
                !matches!(&entry.accept, Accept::Action(action) if !action.available_in_safe_mode())
            });
        }
        entries
    }

    /// Render a workflow and insert it for review.
    ///
    /// The single insertion path for every workflow, zero-argument ones
    /// included. forge used to write `workflow.command` straight to the pane
    /// whenever `args` was empty, so the `{{ }}` literal-brace escape its own
    /// module documents was not applied there — `-d '{{"env":"prod"}}'`
    /// reached the prompt with the braces still doubled — and the template
    /// never crossed validation on that path at all.
    pub(crate) fn insert_workflow(
        &self,
        pane: &crate::ui::PaneLeaf,
        workflow: &crate::workflows::Workflow,
    ) {
        match crate::workflows::render(workflow, &std::collections::HashMap::new()) {
            Ok(command) => {
                self.insert_review_text(pane, &command);
            }
            Err(error) => {
                log::warn!("refusing unsafe workflow render: {error}");
                let alert = adw::AlertDialog::new(Some("Command was not inserted"), Some(&error));
                crate::ui::reference_shell::style_workspace_dialog(&alert);
                alert.add_response("ok", "OK");
                alert.set_default_response(Some("ok"));
                alert.present(Some(&self.window));
            }
        }
    }

    pub(super) fn palette_input_target(
        &self,
        target: &Option<gtk4::glib::WeakRef<gtk4::Widget>>,
    ) -> Option<super::PaneLeaf> {
        let root = target.as_ref()?.upgrade()?;
        let current = self.current_pane_leaf().map(|pane| pane.root_widget());
        if !palette_target_matches(Some(&root), current.as_ref(), root.is_mapped()) {
            return None;
        }
        super::PaneLeaf::from_widget(&root)
    }

    /// Input belongs to the opening's pane; global actions retain their own
    /// dispatch policy. Never retarget a history/workflow/AI choice after exit.
    fn accept_palette_entry(
        &self,
        entry: Entry,
        workflows: &[crate::workflows::Workflow],
        target: &Option<gtk4::glib::WeakRef<gtk4::Widget>>,
    ) {
        match entry.accept {
            Accept::Action(
                action @ (Action::OpenCodexCli
                | Action::OpenAgyCli
                | Action::ResumeCodexCli
                | Action::ResumeAgyCli),
            ) => {
                let Some(pane) = self.palette_input_target(target) else {
                    self.toast_overlay.add_toast(adw::Toast::new(
                        "The original terminal pane is no longer active. Nothing started.",
                    ));
                    return;
                };
                self.open_cli_tab(action, Some(pane));
            }
            Accept::Action(Action::CopyCurrentDirectory) => {
                self.copy_current_directory_for(
                    target.as_ref().and_then(|target| target.upgrade()),
                );
            }
            Accept::Action(action) => self.execute_action(action),
            Accept::SetWallpaper(theme) => self.select_workspace_wallpaper(theme),
            Accept::Unavailable => {}
            accept => {
                let Some(pane) = self.palette_input_target(target) else {
                    self.toast_overlay.add_toast(adw::Toast::new(
                        "Nothing was inserted: the palette's original pane is no longer active.",
                    ));
                    return;
                };
                match accept {
                    Accept::TypeCommand(command) => {
                        self.insert_review_text(&pane, &command);
                    }
                    Accept::AskAi(request) => self.generate_command_for_review(request, pane),
                    Accept::PrepareWorkflow(path) => {
                        let Some(workflow) = workflows.iter().find(|workflow| {
                            workflow.source_path.as_deref() == Some(path.as_path())
                        }) else {
                            log::warn!(
                                "workflow disappeared before activation: {}",
                                jterm_core::review_input::safe_inline_display(
                                    &path.to_string_lossy(),
                                    crate::workflows::MAX_LOGGED_PATH_BYTES,
                                )
                            );
                            return;
                        };
                        if workflow.args.is_empty() {
                            self.insert_workflow(&pane, workflow);
                        } else {
                            self.show_workflow_args_dialog(workflow.clone(), pane);
                        }
                    }
                    Accept::Action(_) | Accept::SetWallpaper(_) | Accept::Unavailable => {
                        unreachable!("only pane-scoped choices reach this branch")
                    }
                }
            }
        }
    }

    fn generate_command_for_review(&self, request: String, pane: super::PaneLeaf) {
        match crate::ai::client_from_config(&self.config.borrow()) {
            Ok(_) => {}
            Err(error) => {
                self.show_ai_error(&error.to_string());
                return;
            }
        }
        let Some(target) = pane.block_view() else {
            self.show_ai_error(
                "This session cannot show inline command suggestions. Create a Block or Chat session and try again.",
            );
            return;
        };
        // The suggestion is delivered as an inline card. A backend with
        // nowhere visible to mount one refuses here rather than running the
        // request and dropping its answer off-screen.
        if !target.supports_inline_notices() {
            self.show_ai_error(
                "This session cannot display an inline suggestion card. Create a Block or Chat session, or use AI Chat in the inspector.",
            );
            return;
        }
        if let Some(previous) = self.command_suggestion.borrow_mut().take() {
            previous.shutdown();
        }

        let compact = self.config.borrow().block_compact;
        let cwd = match target.cwd() {
            cwd if !cwd.is_empty() => cwd,
            _ => ".".to_string(),
        };
        let cwd_display = jterm_core::review_input::safe_inline_display(&cwd, 4 * 1024);
        let shell = self
            .shell_argv
            .borrow()
            .first()
            .cloned()
            .unwrap_or_else(|| "sh".to_string());
        let block_context = target.selected_block_context(80);

        let outer = GBox::new(Orientation::Vertical, 0);
        outer.add_css_class("block-finished");
        outer.add_css_class("block-assistant");
        outer.add_css_class("command-suggestion");
        outer.set_hexpand(true);
        outer.set_vexpand(false);
        if compact {
            outer.add_css_class("block-compact");
            outer.set_margin_top(1);
            outer.set_margin_bottom(1);
            outer.set_margin_start(4);
            outer.set_margin_end(4);
        } else {
            outer.set_margin_top(4);
            outer.set_margin_bottom(4);
            outer.set_margin_start(8);
            outer.set_margin_end(8);
        }

        let header = GBox::new(Orientation::Horizontal, 8);
        header.add_css_class("block-header");
        header.set_margin_start(if compact { 8 } else { 12 });
        header.set_margin_end(if compact { 6 } else { 8 });
        header.set_margin_top(if compact { 3 } else { 6 });
        header.set_margin_bottom(if compact { 1 } else { 2 });
        let icon = Image::from_icon_name("dialog-information-symbolic");
        icon.add_css_class("assistant-card-icon");
        icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        header.append(&icon);
        let title = Label::new(Some("AI command suggestion"));
        title.add_css_class("assistant-card-title");
        title.set_xalign(0.0);
        header.append(&title);
        let binding = Label::new(Some(&format!("{cwd_display} · review only")));
        binding.add_css_class("assistant-card-badge");
        binding.set_hexpand(true);
        binding.set_halign(gtk4::Align::End);
        binding.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        binding.set_tooltip_text(Some(&cwd_display));
        header.append(&binding);
        let close = Button::from_icon_name("window-close-symbolic");
        close.add_css_class("flat");
        close.set_tooltip_text(Some("Stop and dismiss this suggestion (Esc)"));
        close.update_property(&[gtk4::accessible::Property::Label(
            "Dismiss command suggestion",
        )]);
        header.append(&close);
        outer.append(&header);

        let body = GBox::new(Orientation::Vertical, 7);
        body.set_margin_start(if compact { 8 } else { 12 });
        body.set_margin_end(if compact { 8 } else { 12 });
        body.set_margin_top(2);
        body.set_margin_bottom(if compact { 7 } else { 11 });
        let request_label = Label::new(Some(&format!(
            "Request: {}",
            compact_one_line(&request, 180)
        )));
        request_label.add_css_class("command-review-description");
        request_label.set_xalign(0.0);
        request_label.set_wrap(true);
        request_label.set_selectable(true);
        body.append(&request_label);
        if let Some(context) = block_context.as_ref() {
            let context_label = Label::new(Some(&format!(
                "Selected Block context · exit {}{} · {}",
                context.exit_code,
                if context.truncated {
                    " · output truncated"
                } else {
                    ""
                },
                compact_one_line(&context.cmd, 72)
            )));
            context_label.add_css_class("assistant-context-chip");
            context_label.set_xalign(0.0);
            context_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            context_label.set_tooltip_text(Some(
                "Attached as bounded, untrusted command/output context for this request",
            ));
            body.append(&context_label);
        }

        let spinner = Spinner::new();
        let status = Label::new(Some("Preparing command suggestion…"));
        status.add_css_class("assistant-status");
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_hexpand(true);
        status.set_accessible_role(gtk4::AccessibleRole::Status);
        let retry = Button::with_label("Retry");
        retry.set_visible(false);
        let stop = Button::with_label("Stop");
        stop.add_css_class("destructive-action");
        stop.set_visible(false);
        let status_row = GBox::new(Orientation::Horizontal, 7);
        status_row.add_css_class("assistant-status-row");
        status_row.append(&spinner);
        status_row.append(&status);
        status_row.append(&retry);
        status_row.append(&stop);
        body.append(&status_row);
        let review_box = GBox::new(Orientation::Vertical, 0);
        review_box.set_visible(false);
        body.append(&review_box);
        let hint = Label::new(Some(
            "Enter uses the labelled primary action · generated commands never run automatically",
        ));
        hint.add_css_class("agent-input-hint");
        hint.set_xalign(0.0);
        hint.set_wrap(true);
        body.append(&hint);
        outer.append(&body);

        let card: gtk4::Widget = outer.clone().upcast();
        let runtime = Rc::new(CommandSuggestionRuntime {
            target: target.clone(),
            config: self.config.clone(),
            slot: Rc::downgrade(&self.command_suggestion),
            card: card.clone(),
            review_box,
            status,
            spinner,
            stop: stop.clone(),
            retry: retry.clone(),
            request,
            cwd,
            shell,
            block_context,
            cancellation: RefCell::new(None),
            busy: Cell::new(false),
            alive: Cell::new(true),
        });

        {
            let weak = Rc::downgrade(&runtime);
            close.connect_clicked(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    CommandSuggestionRuntime::dismiss(runtime);
                }
            });
        }
        {
            let weak = Rc::downgrade(&runtime);
            stop.connect_clicked(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    runtime.stop_current_request();
                }
            });
        }
        {
            let weak = Rc::downgrade(&runtime);
            retry.connect_clicked(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    CommandSuggestionRuntime::request_model(runtime);
                }
            });
        }
        {
            let weak = Rc::downgrade(&runtime);
            let keys = EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == Key::Escape {
                    if let Some(runtime) = weak.upgrade() {
                        CommandSuggestionRuntime::dismiss(runtime);
                    }
                    gtk4::glib::Propagation::Stop
                } else {
                    gtk4::glib::Propagation::Proceed
                }
            });
            outer.add_controller(keys);
        }
        {
            let weak = Rc::downgrade(&runtime);
            target.connect_exited(move |_| {
                if let Some(runtime) = weak.upgrade() {
                    CommandSuggestionRuntime::dismiss(runtime);
                }
            });
        }

        *self.command_suggestion.borrow_mut() = Some(CommandSuggestionHandle {
            runtime: runtime.clone(),
        });
        target.insert_inline_notice(&card);
        CommandSuggestionRuntime::request_model(runtime);
    }

    pub(crate) fn toggle_unified_command_palette(&self) {
        self.show_unified_command_palette(PaletteMode::All);
    }

    fn show_history_directory_toast(&self, message: &str) {
        let toast = adw::Toast::new("");
        toast.set_use_markup(false);
        toast.set_title(message);
        toast.set_timeout(2);
        self.toast_overlay.add_toast(toast);
    }

    pub(crate) fn show_unified_command_palette(&self, initial_mode: PaletteMode) {
        // `force_close` emits `closed` synchronously; release this borrow first
        // so its callback can clear the slot without a RefCell re-entry panic.
        let dialog_to_close = self.command_palette_dialog.borrow_mut().take();
        if let Some(dialog) = dialog_to_close {
            dialog.force_close();
            return;
        }

        // Capture the current pane immediately; disk history and workflows
        // arrive in the background without delaying dialog presentation.
        let input_target = self
            .current_pane_leaf()
            .map(|pane| pane.root_widget().downgrade());
        let quick_target = self.quick_select_owner().map(|owner| owner.downgrade());
        let greeting_target = self.organism_greeting_target();
        #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
        let vte_presentation_target = self.vte_companion_target();
        let output_review_target = self.current_term_view().map(|view| Rc::downgrade(&view));
        let library = self.workflow_library.snapshot().value;
        // Queue this opening's history before optional workflow discovery.
        let (snapshot, history_load) = self.palette_snapshot();
        let opened_at = snapshot.opened_at;
        self.refresh_workflow_library();
        let snapshot = Rc::new(RefCell::new(snapshot));
        let dialog = unified_palette_dialog(initial_mode);
        fit_palette_width(&dialog, self.window.width());
        let header = adw::HeaderBar::new();
        let filter = SearchEntry::new();
        if let Some(text) = filter
            .delegate()
            .and_then(|delegate| delegate.downcast::<gtk4::Text>().ok())
        {
            // Retain one extra character so a truncated paste is detectable.
            text.set_max_length(MAX_PALETTE_QUERY_CHARS + 1);
            // The dialog has its own key path, separate from the window's
            // terminal shortcuts. Apply the same configured editing actions.
            let keys = EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let text = text.downgrade();
            let bindings = self.keybinding_map.clone();
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                let action = crate::app::chord_from_gdk(key, modifiers)
                    .and_then(|chord| bindings.borrow().lookup(&chord));
                text.upgrade()
                    .zip(action)
                    .is_some_and(|(text, action)| {
                        text.has_focus()
                            && crate::app::text_clipboard_shortcut(&text, action, modifiers)
                    })
                    .into()
            });
            filter.add_controller(keys);
        }
        filter.set_placeholder_text(Some(palette_placeholder(initial_mode)));
        filter.set_tooltip_text(Some(
            concat!(
                "History (@) · status:ok / failed / interrupted / unknown or exit:127\n",
                r#"Use cmd:"cargo test" for command text or cwd:project for part of a directory."#,
                "\nUse dir:/project for that directory alone or tree:/project to include subdirectories.",
                "\nExclude matches with a minus sign, e.g. @tree:/project -tree:/project/tmp cmd:cargo",
                "\nwithin:7d older:24h · Alt+D copies the selected recorded directory",

            ),
        ));
        filter.update_property(&[gtk4::accessible::Property::Label("Search commands")]);
        filter.set_width_chars(6);
        filter.set_hexpand(true);

        let list = ListBox::new();
        list.set_selection_mode(gtk4::SelectionMode::Single);
        list.add_css_class("boxed-list");
        list.set_margin_start(12);
        list.set_margin_end(12);
        list.set_margin_bottom(12);
        let entries = Rc::new(RefCell::new(Vec::<Entry>::new()));

        let scrolled = ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .hexpand(true)
            .vexpand(true)
            .child(&list)
            .build();
        let empty_state = Label::new(Some(
            "No matching results — try > actions, @ history, : workflows, or ? AI",
        ));
        empty_state.set_halign(gtk4::Align::Center);
        empty_state.set_valign(gtk4::Align::Center);
        empty_state.set_vexpand(true);
        empty_state.set_wrap(true);
        empty_state.set_justify(gtk4::Justification::Center);
        empty_state.add_css_class("dim-label");
        empty_state.add_css_class("dialog-empty-state");

        let footer = gtk4::FlowBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .activate_on_single_click(false)
            .min_children_per_line(1)
            .max_children_per_line(3)
            .column_spacing(10)
            .row_spacing(2)
            .build();
        footer.add_css_class("dialog-footer-hints");
        let nav_hint = Label::new(None);
        nav_hint.set_xalign(0.0);
        {
            let nav_hint = nav_hint.downgrade();
            let entries = entries.clone();
            let update_hint = move |row: Option<&gtk4::ListBoxRow>| {
                if let Some(label) = nav_hint.upgrade() {
                    let entries = entries.borrow();
                    let accept = row
                        .and_then(|row| entries.get(row.index() as usize))
                        .map(|entry| &entry.accept);
                    label.set_text(palette_navigation_hint(accept));
                }
            };
            update_hint(list.selected_row().as_ref());
            list.connect_row_selected(move |_, row| update_hint(row));
        }
        let count_label = Label::new(None);
        count_label.set_xalign(1.0);
        count_label.set_valign(gtk4::Align::Center);
        count_label.add_css_class("dialog-count");
        let pager = Rc::new(HistoryPager::new());
        let count_box = GBox::new(Orientation::Horizontal, 2);
        count_box.set_halign(gtk4::Align::End);
        count_box.append(&pager.previous);
        count_box.append(&count_label);
        count_box.append(&pager.next);
        let mode_hint = Label::new(Some("> cmd  @ hist  : flow  ? AI"));
        mode_hint.set_xalign(1.0);
        for label in [&nav_hint, &count_label, &mode_hint] {
            label.set_wrap(true);
            label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        }
        for widget in [
            nav_hint.upcast_ref::<gtk4::Widget>(),
            count_box.upcast_ref(),
            mode_hint.upcast_ref(),
        ] {
            let child = gtk4::FlowBoxChild::builder()
                .focusable(false)
                .child(widget)
                .build();
            footer.insert(&child, -1);
        }

        let sync_palette_chrome = {
            let empty_state = empty_state.downgrade();
            let scrolled = scrolled.downgrade();
            let count_label = count_label.downgrade();
            let mode_hint = mode_hint.downgrade();
            let pager = pager.clone();
            move |entries: &[Entry], history: Option<&HistoryPages>| {
                pager.sync(history);
                if let Some(hint) = mode_hint.upgrade() {
                    hint.set_text(if history.is_some_and(HistoryPages::multiple) {
                        "Alt+PgUp / PgDn  ·  Change page"
                    } else if history.is_some() {
                        "status:failed  ·  cmd:cargo  ·  -cwd:/tmp"
                    } else {
                        "> cmd  @ hist  : flow  ? AI"
                    });
                }
                let empty = entries.is_empty();
                if let Some(label) = empty_state.upgrade() {
                    label.set_visible(empty);
                }
                if let Some(scrolled) = scrolled.upgrade() {
                    scrolled.set_visible(!empty);
                }
                if let Some(label) = count_label.upgrade() {
                    label.set_text(&palette_count(entries, history));
                }
            }
        };

        let body = gtk4::Box::new(Orientation::Vertical, 0);
        filter.set_margin_start(12);
        filter.set_margin_end(12);
        filter.set_margin_top(8);
        filter.set_margin_bottom(8);
        body.append(&filter);
        let history_status = Label::new(Some("Loading command history…"));
        history_status.set_wrap(true);
        history_status.add_css_class("dim-label");
        history_status.set_visible(history_load.snapshot().loading);
        // The background loaders own each label's visibility. Scope their
        // containers independently when a prefix changes the active source.
        let history_notice = GBox::new(Orientation::Vertical, 0);
        history_notice.append(&history_status);
        body.append(&history_notice);
        let load_status = Label::new(Some("Refreshing workflows…"));
        load_status.set_wrap(true);
        load_status.add_css_class("dim-label");
        let workflow_notice = GBox::new(Orientation::Vertical, 0);
        workflow_notice.append(&load_status);
        body.append(&workflow_notice);
        body.append(&empty_state);
        body.append(&scrolled);
        body.append(&footer);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&body));
        dialog.set_child(Some(&toolbar));

        let rendered_query = Rc::new(RefCell::new(None::<String>));
        let refresh: PaletteRefreshHandler = {
            let ui = self.clone();
            let list = list.downgrade();
            let entries = entries.clone();
            let snapshot = snapshot.clone();
            let rendered_query = rendered_query.clone();
            let history_notice = history_notice.downgrade();
            let workflow_notice = workflow_notice.downgrade();
            let pages = RefCell::new(HistoryPages {
                opened_at,
                ..HistoryPages::default()
            });
            Rc::new(move |query: &str, reason: PaletteRefresh| {
                // Navigation and background loads can beat the delayed
                // search-changed signal. Always render new text on page one.
                let reason = if rendered_query.borrow().as_deref() != Some(query) {
                    PaletteRefresh::Query
                } else if reason == PaletteRefresh::Query {
                    return;
                } else {
                    reason
                };
                let Some(list) = list.upgrade() else { return };
                let selected = list
                    .selected_row()
                    .filter(|_| reason == PaletteRefresh::Sources)
                    .map(|row| row.index() as usize);
                let parsed = Query::from_editor(query, initial_mode);
                if let Some(notice) = history_notice.upgrade() {
                    notice.set_visible(parsed.as_ref().is_some_and(|q| {
                        matches!(q.mode, PaletteMode::All | PaletteMode::History)
                    }));
                }
                if let Some(notice) = workflow_notice.upgrade() {
                    notice.set_visible(parsed.as_ref().is_some_and(|q| {
                        matches!(q.mode, PaletteMode::All | PaletteMode::Workflows)
                    }));
                }
                let Some(parsed) = parsed else {
                    let warning = Entry {
                        tier: 2,
                        score: 0,
                        label: "Query too long".into(),
                        sublabel: Some("Shorten the search to see results.".into()),
                        right: None,
                        accept: Accept::Unavailable,
                    };
                    let previous = entries.replace(vec![warning]);
                    render_rows(&list, &previous, &entries.borrow());
                    sync_palette_chrome(&entries.borrow(), None);
                    *rendered_query.borrow_mut() = Some(query.to_string());
                    return;
                };
                let next = if parsed.mode == PaletteMode::History {
                    let snapshot = snapshot.borrow();
                    let history = &snapshot.history.entries;
                    let mut pages = pages.borrow_mut();
                    let entries = entries.borrow();
                    let accept = selected
                        .and_then(|index| entries.get(index))
                        .map(|entry| &entry.accept);
                    if !pages.update(reason, &parsed.text, history, accept) {
                        return;
                    }
                    pages.rows(history)
                } else {
                    if matches!(reason, PaletteRefresh::Next | PaletteRefresh::Previous) {
                        return;
                    }
                    ui.gather_palette_entries(&parsed, &snapshot.borrow())
                };
                let sync = |entries: &[Entry]| {
                    let pages = pages.borrow();
                    sync_palette_chrome(
                        entries,
                        (parsed.mode == PaletteMode::History).then_some(&pages),
                    );
                };
                if reason == PaletteRefresh::Sources && *entries.borrow() == next {
                    // A late load can add pages without changing a visible row.
                    sync(&next);
                    return;
                }
                let selected =
                    selected.and_then(|index| refreshed_selection(&entries.borrow(), index, &next));
                let previous = entries.replace(next);
                let entries = entries.borrow();
                render_rows(&list, &previous, &entries);
                sync(&entries);
                if let Some(row) = selected.and_then(|index| list.row_at_index(index as i32)) {
                    select_palette_row(&list, &row);
                }
                if let Some(row) = list.selected_row() {
                    reveal_dialog_selection(&list, &row);
                }
                if reason == PaletteRefresh::Query {
                    *rendered_query.borrow_mut() = Some(query.to_string());
                }
            })
        };
        refresh("", PaletteRefresh::Query);
        let refresh_query = {
            let refresh = refresh.clone();
            Rc::new(move |query: &str| refresh(query, PaletteRefresh::Query))
        };
        {
            let refresh_query = refresh_query.clone();
            filter.connect_search_changed(move |entry| refresh_query(&entry.text()));
        }

        let directory_target = input_target.clone();
        let activate = {
            let ui = self.clone();
            let entries = entries.clone();
            let dialog = dialog.downgrade();
            let snapshot = snapshot.clone();
            Rc::new(move |index: usize| {
                let Some(entry) = entries
                    .borrow()
                    .get(index)
                    .filter(|entry| entry.accept.is_available())
                    .cloned()
                else {
                    return;
                };
                let Some(dialog) = dialog.upgrade() else {
                    return;
                };
                dialog.force_close();
                if matches!(
                    &entry.accept,
                    Accept::Action(crate::keybindings::Action::QuickSelect)
                ) {
                    ui.open_quick_select(quick_target.as_ref().and_then(|weak| weak.upgrade()));
                } else if let Accept::Action(
                    action @ (crate::keybindings::Action::CompareSelectedOutputs
                    | crate::keybindings::Action::ExportSelectedMarkdown
                    | crate::keybindings::Action::ExportSelectedJson),
                ) = &entry.accept
                {
                    ui.review_command_output_for(&output_review_target, *action);
                } else if matches!(
                    &entry.accept,
                    Accept::Action(crate::keybindings::Action::GreetAsciiOrganism)
                ) {
                    ui.greet_ascii_organism_for(&greeting_target);
                } else if matches!(
                    &entry.accept,
                    Accept::Action(crate::keybindings::Action::InspectAsciiOrganism)
                ) {
                    ui.inspect_ascii_organism_for(&greeting_target);
                } else if let Accept::Action(
                    action @ (crate::keybindings::Action::ExpandVteCompanion
                    | crate::keybindings::Action::CollapseVteCompanion),
                ) = &entry.accept
                {
                    #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
                    ui.set_vte_companion_for(
                        &vte_presentation_target,
                        *action == crate::keybindings::Action::ExpandVteCompanion,
                    );
                    #[cfg(all(forge_shared_terminal, target_os = "linux", not(test)))]
                    let _ = action;
                } else {
                    ui.accept_palette_entry(entry, &snapshot.borrow().workflows, &input_target);
                }
            })
        };
        {
            let activate = activate.clone();
            let refresh_query = refresh_query.clone();
            let filter = filter.downgrade();
            list.connect_row_activated(move |list, row| {
                if let Some(filter) = filter.upgrade() {
                    let query = filter.text();
                    if rendered_query.borrow().as_deref() != Some(query.as_str()) {
                        // A click dispatched before search-changed belongs to
                        // the old query even if its row survives the refresh.
                        refresh_query(&query);
                        return;
                    }
                }
                let index = row.index();
                if index >= 0 && list.row_at_index(index).as_ref() == Some(row) {
                    activate(index as usize);
                }
            });
        }

        let directory_ui = self.clone();
        let directory_dialog = dialog.downgrade();
        let directory_filter = filter.downgrade();
        let directory_entries = entries.clone();
        let directory_snapshot = snapshot.clone();
        let directory_list = list.downgrade();
        let directory_refresh = refresh.clone();
        let directory_copy: Rc<dyn Fn()> = Rc::new(move || {
            let (Some(filter), Some(list), Some(dialog)) = (
                directory_filter.upgrade(),
                directory_list.upgrade(),
                directory_dialog.upgrade(),
            ) else {
                return;
            };
            if !dialog.is_mapped() {
                return;
            }
            let query = filter.text();
            if Query::parse(&query, initial_mode).mode != PaletteMode::History {
                return;
            }
            directory_refresh(&query, PaletteRefresh::Query);
            let current = directory_ui
                .current_pane_leaf()
                .map(|leaf| leaf.root_widget());
            if super::reference_shell::private_session(&directory_ui)
                || !current.as_ref().is_some_and(|widget| widget.is_mapped())
                || directory_target.as_ref().and_then(|weak| weak.upgrade()) != current
            {
                directory_ui.show_history_directory_toast(
                    "The recorded directory is unavailable or private.",
                );
                return;
            }
            let Some(row) = list.selected_row() else {
                return;
            };
            let entries = directory_entries.borrow();
            let Some(entry) = entries.get(row.index() as usize) else {
                return;
            };
            let snapshot = directory_snapshot.borrow();
            let Some(directory) =
                HistoryEntry::directory_for_copy(&snapshot.history.entries, &entry.accept)
            else {
                directory_ui.show_history_directory_toast(
                    "This command has no available recorded directory.",
                );
                return;
            };
            directory_ui.window.clipboard().set_text(directory);
            directory_ui.show_history_directory_toast("Recorded directory copied.");
        });
        let bindings = self.keybinding_map.clone();
        let (keys, input) = palette_controller(
            move |key, state| palette_toggle_key(initial_mode, key, state, &bindings.borrow()),
            &list,
            &dialog,
            self.command_palette_dialog.clone(),
            (&filter, initial_mode),
            refresh.clone(),
            activate,
        );
        let directory_input = input.clone();
        let directory_bindings = self.keybinding_map.clone();
        keys.connect_key_pressed(move |_, key, code, state| {
            let mods = state & gtk4::accelerator_get_default_mod_mask();
            if !matches!(key, Key::d | Key::D)
                || mods != ModifierType::ALT_MASK
                || directory_input.resume_preedit()
            {
                return false.into();
            }
            if crate::app::chord_from_gdk(key, state)
                .is_some_and(|chord| directory_bindings.borrow().lookup(&chord).is_some())
            {
                return false.into();
            }
            crate::enter_ownership::claim_shortcut(code);
            directory_copy();
            true.into()
        });
        pager.connect(&filter, &input, &refresh);
        dialog.add_controller(keys);

        let refresh_rows = {
            let filter = filter.downgrade();
            move || {
                if let Some(filter) = filter.upgrade() {
                    refresh(&filter.text(), PaletteRefresh::Sources);
                }
            }
        };
        {
            let snapshot = snapshot.clone();
            let refresh_rows = refresh_rows.clone();
            self.watch_workflow_library(&dialog, &load_status, library, move |workflows| {
                snapshot.borrow_mut().workflows = workflows.to_vec();
                refresh_rows();
            });
        }
        {
            let dialog = dialog.downgrade();
            let status = history_status.downgrade();
            let snapshot = snapshot.clone();
            gtk4::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                let (Some(dialog), Some(status)) = (dialog.upgrade(), status.upgrade()) else {
                    return gtk4::glib::ControlFlow::Break;
                };
                // Each opening owns its load handle and widgets. Retiring it
                // cannot update a reopened palette or another pane's snapshot.
                if dialog.parent().is_none() {
                    return gtk4::glib::ControlFlow::Break;
                }
                let state = history_load.snapshot();
                if state.loading {
                    return gtk4::glib::ControlFlow::Continue;
                }
                let failed = state.error.is_some() || state.value.failed;
                status.set_label(if failed {
                    "Command history could not load. Current pane commands remain available."
                } else if state.value.tail_truncated {
                    "Only the last 4 MiB of saved command history were searched."
                } else {
                    ""
                });
                status.set_visible(failed || state.value.tail_truncated);
                if !Arc::ptr_eq(&snapshot.borrow().history, &state.value)
                    && snapshot.borrow().history.entries != state.value.entries
                {
                    snapshot.borrow_mut().history = state.value;
                    refresh_rows();
                }
                gtk4::glib::ControlFlow::Break
            });
        }
        let slot = self.command_palette_dialog.clone();
        dialog.connect_closed(move |_| *slot.borrow_mut() = None);
        *self.command_palette_dialog.borrow_mut() = Some(dialog.clone());
        present_palette(&dialog, &self.window, &filter);
    }
}

fn present_palette(dialog: &adw::Dialog, window: &adw::ApplicationWindow, filter: &SearchEntry) {
    dialog.present(Some(window));
    if filter.grab_focus() {
        // The sheet's later focus grab should use SearchEntry's
        // non-selecting implementation, not the internal GtkText.
        dialog.set_focus(Some(filter));
    }
}

// The dialog can receive keys before the sheet maps its children. GTK
// skips unmapped targets. Deliver the original event through the focused
// editor's own controllers until normal propagation takes over.
pub(crate) fn forward_opening_key(
    controller: &EventControllerKey,
    filter: &impl IsA<gtk4::Widget>,
) -> bool {
    let Some(focus) = filter.root().and_then(|root| root.focus()) else {
        return false;
    };
    if focus.is_mapped() || !focus.is_ancestor(filter) {
        return false;
    }
    use gtk4::gdk::{EventType, KeyEvent};
    let Some(event) = controller.current_event() else {
        return false;
    };
    // Let the editor and its IM context consume the original key first.
    // Unmapped shortcut controllers can decline editing bindings even
    // when plain text has already reached this same focused GtkText.
    if controller.forward(&focus) {
        return true;
    }
    if event.event_type() != EventType::KeyPress {
        return false;
    }
    let (Some(key), Some(text)) = (
        event.downcast_ref::<KeyEvent>(),
        focus.downcast_ref::<gtk4::Text>(),
    ) else {
        return false;
    };
    let modifiers = event.modifier_state() & gtk4::accelerator_get_default_mod_mask();
    apply_opening_edit(text, key.keyval(), modifiers)
}

// Only called after the focused, unmapped search editor declined the event.
// Use native actions so GTK owns the selection, clipboard, and word boundaries.
fn apply_opening_edit(
    text: &gtk4::Text,
    key: gtk4::gdk::Key,
    modifiers: gtk4::gdk::ModifierType,
) -> bool {
    use gtk4::gdk::{Key, ModifierType};
    use gtk4::{DeleteType, MovementStep};
    let ctrl = ModifierType::CONTROL_MASK;
    let shift = ModifierType::SHIFT_MASK;
    let extend = modifiers.contains(shift);
    // Keypad navigation uses separate GDK keyvals when Num Lock is off.
    // Leave keypad digits and all composition to the editor's IM context.
    let key = match key {
        Key::KP_Left => Key::Left,
        Key::KP_Right => Key::Right,
        Key::KP_Home => Key::Home,
        Key::KP_End => Key::End,
        Key::KP_Delete => Key::Delete,
        Key::KP_Insert => Key::Insert,
        key => key,
    };
    match key {
        Key::a | Key::A if modifiers == ctrl => text.select_region(0, -1),
        Key::c | Key::C | Key::Insert if modifiers == ctrl => text.emit_copy_clipboard(),
        Key::x | Key::X if modifiers == ctrl => text.emit_cut_clipboard(),
        Key::v | Key::V if modifiers == ctrl => text.emit_paste_clipboard(),
        Key::Insert if modifiers == shift => text.emit_paste_clipboard(),
        Key::Delete if modifiers == shift => text.emit_cut_clipboard(),
        Key::z | Key::Z if modifiers == ctrl || modifiers == (ctrl | shift) => {
            let action = if extend { "text.redo" } else { "text.undo" };
            return text.activate_action(action, None).is_ok();
        }
        Key::BackSpace if modifiers.is_empty() || modifiers == shift => text.emit_backspace(),
        Key::Delete if modifiers.is_empty() => text.emit_delete_from_cursor(DeleteType::Chars, 1),
        Key::BackSpace | Key::Delete if modifiers == ctrl => {
            let direction = if key == Key::BackSpace { -1 } else { 1 };
            text.emit_delete_from_cursor(DeleteType::WordEnds, direction);
        }
        Key::Left | Key::Right if (ctrl | shift).contains(modifiers) => {
            let step = if modifiers.contains(ctrl) {
                MovementStep::Words
            } else {
                MovementStep::VisualPositions
            };
            let direction = if key == Key::Left { -1 } else { 1 };
            text.emit_move_cursor(step, direction, extend);
        }
        // Ctrl+Home/End alone navigate results in the dialog controller.
        Key::Home | Key::End if modifiers == (ctrl | shift) => {
            let direction = if key == Key::Home { -1 } else { 1 };
            text.emit_move_cursor(MovementStep::BufferEnds, direction, true);
        }
        Key::Home | Key::End if shift.contains(modifiers) => {
            let direction = if key == Key::Home { -1 } else { 1 };
            text.emit_move_cursor(MovementStep::DisplayLineEnds, direction, extend);
        }
        _ => return false,
    }
    true
}

/// Keyboard and pointer navigation share one preedit observer for this editor.
pub(super) fn palette_controller(
    is_toggle: impl Fn(Key, ModifierType) -> bool + 'static,
    list: &ListBox,
    dialog: &adw::Dialog,
    dialog_slot: Rc<RefCell<Option<adw::Dialog>>>,
    (filter, initial_mode): (&SearchEntry, PaletteMode),
    refresh: PaletteRefreshHandler,
    activate: Rc<dyn Fn(usize)>,
) -> (EventControllerKey, FindInput) {
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    // A modal sheet may receive the press before the window's controller.
    // Track it here too, so the next focus owner can suppress its repeats.
    crate::enter_ownership::install_controller(&keys);
    // A compact sheet can select all text and move focus to a result
    // during its first allocation. Finish that handoff before GTK
    // dispatches the next key. Waiting for another tick can lose text
    // or take focus back after an explicit Tab.
    let opening_selection = Rc::new(Cell::new(None));
    filter.connect_map({
        let pending = Cell::new(Some(list.downgrade()));
        let selection = opening_selection.clone();
        move |filter| {
            let Some(list) = pending.take() else { return };
            let filter = filter.downgrade();
            let selection = selection.get();
            gtk4::glib::idle_add_local_full(gtk4::glib::Priority::HIGH, move || {
                let (Some(filter), Some(list)) = (filter.upgrade(), list.upgrade()) else {
                    return gtk4::glib::ControlFlow::Break;
                };
                let focus = filter.root().and_then(|root| root.focus());
                // Unavailable rows leave focus on their scroller. An empty
                // list leaves it in the editor with the opening text selected.
                if filter.is_mapped()
                    && focus.is_none_or(|widget| {
                        widget.is_ancestor(&list)
                            || (widget.is::<ScrolledWindow>() && list.is_ancestor(&widget))
                            || widget.is_ancestor(&filter)
                    })
                    && filter.grab_focus()
                {
                    if let Some((anchor, cursor)) = selection {
                        filter.select_region(anchor, cursor);
                    } else {
                        filter.set_position(-1);
                    }
                }
                gtk4::glib::ControlFlow::Break
            });
        }
    });
    let list = list.clone();
    let dialog = dialog.downgrade();
    let release_filter = filter.downgrade();
    keys.connect_key_released(move |controller, _, _, _| {
        if let Some(filter) = release_filter.upgrade() {
            forward_opening_key(controller, &filter);
        }
    });
    let input = FindInput::default();
    input.bind(filter);
    let keyboard_input = input.clone();
    let filter = filter.clone();
    keys.connect_key_pressed(move |controller, key, code, state| {
        // The dialog owns this controller; callbacks must not own it back.
        let Some(dialog) = dialog.upgrade() else {
            return false.into();
        };
        if keyboard_input.composing() {
            return false.into();
        }
        if key == Key::Escape || is_toggle(key, state) {
            crate::enter_ownership::claim_shortcut(code);
            dialog_slot.borrow_mut().take();
            dialog.force_close();
            return true.into();
        }
        if matches!(key, Key::Return | Key::KP_Enter) {
            // Recall inserts text for review. Never let a held confirmation
            // submit it after the sheet closes. A programmatic activation
            // without a physical key has no matching release to wait for.
            if code != 0 || controller.current_event().is_some() {
                crate::enter_ownership::claim_pressed();
            }
            // search-changed is delayed; accept against the text that is
            // visible now, while retaining selection if it has not changed.
            refresh(&filter.text(), PaletteRefresh::Query);
            if let Some(row) = list.selected_row() {
                activate(row.index() as usize);
            }
            return true.into();
        }
        if matches!(key, Key::space | Key::KP_Space) && focused_palette_result(&list).is_some() {
            // GTK activates the focused result itself. Leave spaces typed
            // in the search editor alone, including normal key repeat.
            crate::enter_ownership::claim_shortcut(code);
        }
        if state & gtk4::accelerator_get_default_mod_mask() == ModifierType::ALT_MASK {
            let page = match key {
                Key::Page_Down | Key::KP_Page_Down => Some(PaletteRefresh::Next),
                Key::Page_Up | Key::KP_Page_Up => Some(PaletteRefresh::Previous),
                _ => None,
            };
            if let Some(reason) = page {
                // A prefix can switch into or out of History before the
                // delayed search signal. Other modes navigate the rendered page.
                let query = filter.text();
                if Query::parse(&query, initial_mode).mode == PaletteMode::History {
                    refresh(&query, reason);
                    return true.into();
                }
            }
        }
        let ctrl_only = state.contains(ModifierType::CONTROL_MASK)
            && !state.intersects(
                ModifierType::SHIFT_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK,
            );
        let step_delta = match key {
            Key::Down | Key::KP_Down => Some(ListMove::Down),
            Key::Up | Key::KP_Up => Some(ListMove::Up),
            Key::Page_Down | Key::KP_Page_Down => Some(ListMove::PageDown),
            Key::Page_Up | Key::KP_Page_Up => Some(ListMove::PageUp),
            Key::n | Key::N if ctrl_only => Some(ListMove::Down),
            Key::p | Key::P if ctrl_only => Some(ListMove::Up),
            Key::Home | Key::KP_Home if ctrl_only => Some(ListMove::First),
            Key::End | Key::KP_End if ctrl_only => Some(ListMove::Last),
            _ => None,
        };
        if let Some(delta) = step_delta {
            // Match the displayed text before moving. The delayed signal
            // skips this same query, so it cannot reset the new selection.
            refresh(&filter.text(), PaletteRefresh::Query);
            let Some(last) = list.last_child().and_downcast::<gtk4::ListBoxRow>() else {
                return true.into();
            };
            let current = list.selected_row().map(|row| row.index()).unwrap_or(0);
            let next = delta.target(
                (last.index() + 1) as usize,
                current as usize,
                || {
                    list.ancestor(ScrolledWindow::static_type())
                        .and_downcast::<ScrolledWindow>()
                        .map_or(0., |scroll| scroll.vadjustment().page_size())
                },
                |i| {
                    let r = list.row_at_index(i as i32)?.compute_bounds(&list)?;
                    Some((f64::from(r.y()), f64::from(r.height())))
                },
            );
            if let Some(row) = list.row_at_index(next as i32) {
                select_palette_row(&list, &row);
                reveal_dialog_selection(&list, &row);
            }
            return true.into();
        }
        let forwarded = forward_opening_key(controller, &filter);
        if forwarded {
            // SearchEntry's delegate retains the selection direction.
            if let Some(text) = filter.delegate().and_downcast::<gtk4::Text>() {
                opening_selection.set(Some((text.selection_bound(), text.position())));
            }
        }
        forwarded.into()
    });
    (keys, input)
}

#[cfg(test)]
mod tests {
    use super::{compact_one_line, merge_palette_history, palette_toggle_key, HistoryEntry};

    fn unreported(command: &str) -> HistoryEntry {
        HistoryEntry::new(command, None, None).unwrap()
    }

    #[test]
    #[ignore = "requires an isolated X11 display and xdotool"]
    fn compact_palette_opening_preserves_edits_and_explicit_focus() {
        use super::*;
        use std::process::Command;
        use std::time::{Duration, Instant};

        fn input(args: &[&str]) -> String {
            let output = Command::new("xdotool").args(args).output().unwrap();
            assert!(output.status.success(), "xdotool {args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        }
        #[track_caller]
        fn wait_for(description: &str, done: impl Fn() -> bool) {
            let context = gtk4::glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < deadline, "{description}");
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }

        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("org.example.ForgePaletteOpening")
            .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk4::gio::Cancellable>).unwrap();
        let window = adw::ApplicationWindow::builder()
            .application(&app)
            .default_width(390)
            .default_height(690)
            .build();
        let owner = gtk4::Entry::new();
        window.set_content(Some(&owner));
        window.present();
        wait_for("mapped owner", || owner.is_mapped() && owner.width() > 0);
        owner.display().sync();
        let pid = std::process::id().to_string();
        let ids = input(&["search", "--onlyvisible", "--pid", &pid]);
        input(&["windowfocus", "--sync", ids.lines().next().unwrap()]);
        wait_for("active window", || window.is_active());

        let entry = |name: &str, accept| Entry {
            label: name.to_owned(),
            sublabel: None,
            right: None,
            score: 0,
            tier: 0,
            accept,
        };
        let commands = || {
            ["first", "second"]
                .map(|name| entry(name, Accept::TypeCommand(name.into())))
                .to_vec()
        };
        let unavailable = vec![entry("Unavailable", Accept::Unavailable)];
        for (edit, selection, replacement, entries) in [
            ("Left", Some((2, 2)), "abzc", commands()),
            // With no focusable results, GTK can leave focus in the editor
            // while temporarily selecting all of its opening text.
            ("Left", Some((2, 2)), "abzc", Vec::new()),
            ("ctrl+a", Some((0, 3)), "z", commands()),
            ("shift+Left", Some((3, 2)), "abz", commands()),
            ("End", None, "abcz", commands()),
            ("End", None, "abcz", unavailable),
            ("End", None, "abcz", Vec::new()),
        ] {
            let dialog = unified_palette_dialog(PaletteMode::All);
            fit_palette_width(&dialog, window.width());
            let filter = SearchEntry::new();
            let text = filter.delegate().and_downcast::<gtk4::Text>().unwrap();
            let list = ListBox::new();
            render_rows(&list, &[], &entries);
            let original = list.row_at_index(0);
            let scroll = ScrolledWindow::builder().child(&list).vexpand(true).build();
            scroll.set_visible(!entries.is_empty());
            let navigable = entries.iter().any(|entry| entry.accept.is_available());
            let body = GBox::new(Orientation::Vertical, 0);
            body.append(&filter);
            body.append(&scroll);
            let toolbar = adw::ToolbarView::new();
            toolbar.add_top_bar(&adw::HeaderBar::new());
            toolbar.set_content(Some(&body));
            dialog.set_child(Some(&toolbar));
            let refresh = list.clone();
            let navigated = Rc::new(Cell::new(false));
            let observed = navigated.clone();
            let (keys, _) = palette_controller(
                |_, _| false,
                &list,
                &dialog,
                Rc::new(RefCell::new(None)),
                (&filter, PaletteMode::All),
                Rc::new(move |_, _| {
                    render_rows(&refresh, &[], &entries);
                    observed.set(true);
                }),
                Rc::new(|_| {}),
            );
            dialog.add_controller(keys);
            present_palette(&dialog, &window, &filter);
            // Queue the first edits before the main loop maps the sheet.
            // Down rebuilds the rows and navigates without moving the caret.
            input(&["key", "--delay", "0", "a", "b", "c", edit, "Down"]);
            wait_for("mapped editor", || filter.is_mapped());
            if let Some(expected) = selection {
                // map and focus can both precede the controller's HIGH
                // priority selection repair. Observe the next dispatch at
                // normal input priority without waiting for another frame.
                let handoff = Rc::new(Cell::new(false));
                let observed = handoff.clone();
                gtk4::glib::idle_add_local_full(gtk4::glib::Priority::DEFAULT, move || {
                    observed.set(true);
                    gtk4::glib::ControlFlow::Break
                });
                wait_for("opening edit after navigation", || {
                    handoff.get()
                        && navigated.get()
                        && text.has_focus()
                        && (!navigable || list.selected_row().is_some_and(|row| row.index() == 1))
                });
                assert_eq!(text.text(), "abc");
                assert_eq!((text.selection_bound(), text.position()), expected);
            }
            // For End, dispatch a real key as soon as the editor maps,
            // without waiting for the sheet's next frame.
            input(&["key", "z"]);
            wait_for(replacement, || {
                text.has_focus() && text.text() == replacement
            });
            assert!(original.is_none_or(|row| row.parent().is_none()));
            if !navigable {
                dialog.force_close();
                wait_for("closed palette", || window.visible_dialog().is_none());
                continue;
            }
            input(&["key", "Tab"]);
            let result_focused = || {
                gtk4::prelude::RootExt::focus(&window)
                    .is_some_and(|widget| widget.is_ancestor(&list))
            };
            wait_for("Tab moves focus into the results", result_focused);
            // Mapping the entry again must not replay the opening correction.
            filter.set_visible(false);
            filter.set_visible(true);
            let frame = Rc::new(Cell::new(false));
            let observed = frame.clone();
            filter.add_tick_callback(move |_, _| {
                observed.set(true);
                gtk4::glib::ControlFlow::Break
            });
            wait_for("frame after explicit navigation", || frame.get());
            assert!(result_focused());
            // A page switch replaces all rows. A following key may already
            // be queued, before GTK repairs focus at the next layout.
            render_rows(&list, &[], &commands());
            assert!(list.selected_row().unwrap().has_focus());
            assert!(filter.grab_focus());
            render_rows(&list, &[], &commands());
            assert!(text.has_focus());
            dialog.force_close();
            wait_for("closed palette", || window.visible_dialog().is_none());
        }
        check_palette_row_reuse(&window);
        check_history_page_keys(&window);
        check_history_confirmation_keys(&window);
        window.close();
    }

    fn check_palette_row_reuse(window: &libadwaita::ApplicationWindow) {
        use super::*;

        let list = ListBox::new();
        window.set_content(Some(&list));
        let mut entries = ["first", "second", "third"].map(|command| Entry {
            tier: 2,
            score: 5,
            label: "same preview".into(),
            sublabel: None,
            right: None,
            accept: Accept::TypeCommand(command.into()),
        });
        render_rows(&list, &[], &entries);
        let rows = [0, 1, 2].map(|i| list.row_at_index(i).unwrap());
        assert!(rows[1].grab_focus());
        list.select_row(Some(&rows[1]));
        let before = entries.clone();
        entries[0].score += 1;
        entries[1].accept = Accept::TypeCommand("different".into());
        entries[2].sublabel = Some("changed".into());
        render_rows(&list, &before, &entries);
        assert_eq!(list.selected_row().as_ref(), Some(&rows[0]));
        assert!(rows[0].has_focus());
        assert!(rows[1].parent().is_none());
        assert!(rows[2].parent().is_none());
        let second = list.row_at_index(1).unwrap();
        assert!(second.grab_focus());
        render_rows(&list, &entries, &entries[..2]);
        assert_eq!(list.row_at_index(1).as_ref(), Some(&second));
        assert!(rows[0].has_focus());
        assert!(list.row_at_index(2).is_none());
        render_rows(&list, &entries[..2], &[]);
        assert!(list.first_child().is_none());
    }

    fn check_history_confirmation_keys(window: &libadwaita::ApplicationWindow) {
        use super::*;

        let dialog = unified_palette_dialog(PaletteMode::History);
        let filter = SearchEntry::new();
        let list = ListBox::new();
        let row = gtk4::ListBoxRow::new();
        let second = gtk4::ListBoxRow::new();
        list.append(&row);
        list.append(&second);
        list.select_row(Some(&row));
        let body = GBox::new(Orientation::Vertical, 0);
        body.append(&filter);
        body.append(&list);
        window.set_content(Some(&body));
        let recalled = Rc::new(Cell::new(0));
        let observed = recalled.clone();
        let (keys, _) = palette_controller(
            |_, _| false,
            &list,
            &dialog,
            Rc::new(RefCell::new(None)),
            (&filter, PaletteMode::History),
            Rc::new(|_, _| {}),
            Rc::new(move |_| observed.set(observed.get() + 1)),
        );
        // A repeat is dispatched to a different controller after dismissal.
        let terminal = EventControllerKey::new();
        crate::enter_ownership::install_controller(&terminal);
        let press = |controller: &EventControllerKey, key: Key, code: u32| {
            controller.emit_by_name::<bool>("key-pressed", &[&key, &code, &ModifierType::empty()])
        };
        crate::enter_ownership::reset_for_test();
        assert!(filter.grab_focus());
        assert!(press(&keys, Key::Down, 116));
        assert_eq!(list.selected_row().as_ref(), Some(&second));
        assert!(filter.delegate().unwrap().has_focus());
        assert!(!press(&keys, Key::space, 65));
        assert!(!press(&terminal, Key::space, 65));
        assert!(second.grab_focus());
        assert!(press(&keys, Key::Up, 111));
        assert_eq!(list.selected_row().as_ref(), Some(&row));
        assert!(row.has_focus());
        assert!(press(&keys, Key::Down, 116));
        assert_eq!(list.selected_row().as_ref(), Some(&second));
        assert!(second.has_focus());
        assert!(!press(&keys, Key::space, 65)); // GTK handles activation.
        assert!(press(&terminal, Key::space, 65));
        for (key, code) in [(Key::Return, 36), (Key::KP_Enter, 104)] {
            assert!(press(&keys, key, code));
            assert!(press(&terminal, key, code));
            assert!(press(&keys, key, code));
            assert!(!press(&terminal, Key::x, 53));
        }
        assert_eq!(recalled.get(), 2);
        crate::enter_ownership::reset_for_test();
    }

    fn check_history_page_keys(window: &libadwaita::ApplicationWindow) {
        use super::*;

        for (mode, history_query, other_query) in [
            (PaletteMode::All, "  @cargo", "cargo"),
            (PaletteMode::History, "cargo", ">open"),
            (PaletteMode::Workflows, "@cargo", ":build"),
        ] {
            let dialog = unified_palette_dialog(mode);
            let filter = SearchEntry::new();
            window.set_content(Some(&filter));
            let list = ListBox::new();
            for index in 0..12 {
                list.append(&Label::new(Some(&index.to_string())));
            }
            list.select_row(list.row_at_index(0).as_ref());
            let last = Rc::new(Cell::new(PaletteRefresh::Query));
            let observed = last.clone();
            let refresh: PaletteRefreshHandler = Rc::new(move |_, reason| observed.set(reason));
            let pager = HistoryPager::new();
            let (keys, input) = palette_controller(
                |_, _| false,
                &list,
                &dialog,
                Rc::new(RefCell::new(None)),
                (&filter, mode),
                refresh.clone(),
                Rc::new(|_| panic!("page navigation must not activate a row")),
            );
            pager.connect(&filter, &input, &refresh);
            let press = |key: Key, mods: ModifierType| {
                assert!(keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods]));
                list.selected_row().unwrap().index()
            };
            let alt = ModifierType::ALT_MASK;
            filter.set_text(history_query);
            assert_eq!(press(Key::Page_Down, ModifierType::empty()), 8);
            assert_eq!(press(Key::Page_Up, ModifierType::empty()), 0);
            assert_eq!(press(Key::Page_Down, alt), 0);
            assert!(last.get() == PaletteRefresh::Next);
            assert_eq!(press(Key::KP_Page_Up, alt), 0);
            assert!(last.get() == PaletteRefresh::Previous);

            let history = (0..101)
                .map(|id| HistoryEntry::new(&format!("cargo {id}"), None, None).unwrap())
                .collect::<Vec<_>>();
            let mut pages = HistoryPages::default();
            pages.update(PaletteRefresh::Query, "cargo", &history[..100], None);
            pager.sync(Some(&pages));
            assert!(!pager.previous.is_visible() && !pager.next.is_visible());
            pages.update(PaletteRefresh::Sources, "cargo", &history, None);
            pager.sync(Some(&pages));
            assert!(pager.previous.is_visible() && pager.next.is_visible());
            assert!(!pager.previous.is_sensitive() && pager.next.is_sensitive());
            let text = filter.delegate().and_downcast::<gtk4::Text>().unwrap();
            text.emit_by_name::<()>("preedit-changed", &[&"候选"]);
            pager.next.emit_clicked();
            assert!(!keys.emit_by_name::<bool>("key-pressed", &[&Key::Page_Down, &0u32, &alt]));
            assert!(last.get() == PaletteRefresh::Previous);
            text.emit_by_name::<()>("preedit-changed", &[&""]);
            text.set_position(2);
            pager.next.emit_clicked();
            assert!(last.get() == PaletteRefresh::Next);
            assert!(text.is_focus());
            assert_eq!(text.position(), 2);
            assert!(pages.update(last.get(), "cargo", &history, None));
            pager.sync(Some(&pages));
            assert!(pager.previous.is_sensitive() && !pager.next.is_sensitive());
            pager.previous.emit_clicked();
            assert!(last.get() == PaletteRefresh::Previous);

            // No main-loop iteration between editing and pressing the key.
            filter.set_text(other_query);
            assert_eq!(press(Key::KP_Page_Down, alt), 8);
            assert!(last.get() == PaletteRefresh::Query);
            assert_eq!(press(Key::Page_Up, alt), 0);
            pager.sync(None);
            assert!(!pager.previous.is_visible() && !pager.next.is_visible());
        }
    }

    #[test]
    #[ignore = "requires DISPLAY; run on its own GTK main thread"]
    fn opening_editor_selects_to_bounds_and_routes_clipboard_once() {
        use gtk::gdk::{Key, ModifierType};
        use gtk::prelude::*;
        use gtk4 as gtk;

        gtk::init().unwrap();
        let entry = gtk::Text::new();
        let ctrl = ModifierType::CONTROL_MASK;
        let shift = ModifierType::SHIFT_MASK;
        let edit = |key, state| super::apply_opening_edit(&entry, key, state);
        entry.set_text("中 codex");
        for (key, bounds) in [(Key::Home, (0, 2)), (Key::End, (2, 7))] {
            entry.set_position(2);
            assert!(edit(key, ctrl | shift));
            assert_eq!(entry.selection_bounds(), Some(bounds));
            assert!(!edit(key, ctrl));
        }
        let plain = ModifierType::empty();
        entry.set_text("中 codex");
        entry.set_position(-1);
        assert!(edit(Key::KP_Left, plain));
        assert_eq!(entry.position(), 6);
        assert!(edit(Key::KP_Right, plain));
        assert_eq!(entry.position(), 7);
        assert!(edit(Key::KP_Left, ctrl | shift));
        assert_eq!(entry.selection_bounds(), Some((2, 7)));
        assert!(edit(Key::KP_Home, plain));
        assert_eq!(entry.position(), 0);
        assert!(edit(Key::KP_Delete, plain));
        assert_eq!(entry.text().as_str(), " codex");
        assert!(edit(Key::KP_End, plain));
        assert_eq!(entry.position(), 6);
        assert!(!edit(Key::KP_4, plain));
        assert!(!edit(Key::KP_Left, ModifierType::ALT_MASK));
        assert!(!edit(Key::KP_Home, ctrl));
        assert!(!edit(Key::KP_Insert, plain));
        assert!(!edit(Key::z, plain));
        assert!(edit(Key::z, ctrl));
        assert_eq!(entry.text().as_str(), "中 codex");
        assert!(edit(Key::Z, ctrl | shift));
        assert_eq!(entry.text().as_str(), " codex");
        // Observe the native actions without reading or writing the clipboard.
        for (key, signal) in [
            (Key::c, "copy-clipboard"),
            (Key::x, "cut-clipboard"),
            (Key::v, "paste-clipboard"),
        ] {
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = calls.clone();
            entry.connect_local(signal, false, move |args| {
                count.set(count.get() + 1);
                args[0]
                    .get::<gtk::Text>()
                    .unwrap()
                    .stop_signal_emission_by_name(signal);
                None
            });
            assert!(!edit(key, ctrl | shift));
            assert!(!edit(key, ModifierType::ALT_MASK));
            assert!(edit(key, ctrl));
            assert_eq!(calls.get(), 1);
            let (modifier, keys) = match key {
                Key::c => (ctrl, [Key::Insert, Key::KP_Insert]),
                Key::x => (shift, [Key::Delete, Key::KP_Delete]),
                _ => (shift, [Key::Insert, Key::KP_Insert]),
            };
            for shortcut in keys {
                assert!(edit(shortcut, modifier));
            }
            assert_eq!(calls.get(), 3);
        }
    }

    #[test]
    #[ignore = "requires DISPLAY; run on its own GTK main thread"]
    fn native_unified_palette_retains_workspace_theme_scope() {
        use libadwaita::prelude::*;
        libadwaita::init().expect("GTK/Adwaita display");
        for mode in [
            PaletteMode::All,
            PaletteMode::History,
            PaletteMode::Workflows,
        ] {
            let dialog = super::unified_palette_dialog(mode);
            assert!(dialog.has_css_class("forge-workspace-dialog"));
            assert!(!dialog.has_css_class("forge-font-chrome"));
        }
    }

    use crate::keybindings::KeybindingMap;
    use crate::palette::PaletteMode;
    use gtk4::gdk::{Key, ModifierType};

    #[test]
    fn explicit_hello_keeps_the_palette_opening_owner_and_closes_before_request() {
        let source = include_str!("command_palette.rs");
        let open = source
            .split_once(concat!(
                "    pub(crate) fn show_unified_",
                "command_palette("
            ))
            .unwrap()
            .1
            .split_once("#[cfg(test)]")
            .unwrap()
            .0;
        assert!(open.contains("let greeting_target = self.organism_greeting_target();"));
        let activate = open
            .split_once("let activate = {")
            .unwrap()
            .1
            .split_once("palette_controller(")
            .unwrap()
            .0;
        assert!(
            activate.find("dialog.force_close()").unwrap()
                < activate.find("greet_ascii_organism_for").unwrap()
        );
        assert!(activate.contains("ui.greet_ascii_organism_for(&greeting_target)"));
        assert!(!activate.contains("organism_greeting_target()"));
        assert!(!activate.contains("current_term_view"));
    }

    #[test]
    fn palette_previews_neutralise_untrusted_formatting() {
        let preview = compact_one_line("show\n\u{202e}\u{fff0}\u{e0080}files", 80);

        assert_eq!(preview, "show����files");
        assert!(!preview.contains('\n'));
        assert!(!preview.contains('\u{202e}'));
        assert!(!preview.contains('\u{fff0}'));
        assert!(!preview.contains('\u{e0080}'));
    }

    #[test]
    fn palette_rows_disable_markup_for_literal_shell_text() {
        // A source-wiring check keeps this regression independent of a display
        // server. ActionRow interprets titles and subtitles as markup by
        // default, while safe_inline_display deliberately preserves shell
        // punctuation. The row must explicitly opt out of that interpretation.
        let source = include_str!("command_palette.rs");
        let render_rows = source
            .split_once("fn render_rows(")
            .unwrap()
            .1
            .split_once("\nstruct PaletteSnapshot")
            .unwrap()
            .0;
        assert!(render_rows.contains(".use_markup(false)"));

        for command in [
            "printf '<b>hello</b>'",
            "echo a && echo b",
            "cat < input.txt",
        ] {
            assert_eq!(
                jterm_core::review_input::safe_inline_display(command, 16 * 1024),
                command
            );
        }
        let (_, parsed, _) = gtk4::pango::parse_markup("printf '<b>hello</b>'", '\0').unwrap();
        assert_eq!(parsed.as_str(), "printf 'hello'");
        assert!(gtk4::pango::parse_markup("echo a && echo b", '\0').is_err());
        assert!(gtk4::pango::parse_markup("cat < input.txt", '\0').is_err());
    }

    #[test]
    fn keyboard_refreshes_the_current_query_before_moving_or_accepting() {
        // Source-wiring regression, independent of a display server. Native
        // GTK signal ordering still requires an integration test.
        let source = include_str!("command_palette.rs");
        let enter = source
            .split_once("if matches!(key, Key::Return | Key::KP_Enter) {")
            .unwrap()
            .1
            .split_once("return true.into();")
            .unwrap()
            .0;
        let refresh = enter
            .find("refresh(&filter.text(), PaletteRefresh::Query);")
            .unwrap();
        let selection = enter.find("list.selected_row()").unwrap();
        let activation = enter.find("activate(row.index() as usize)").unwrap();
        assert!(refresh < selection && selection < activation);

        // The empty-list guard also returns early. Inspect the complete
        // movement branch so the checks include the nonempty path.
        let movement = source
            .split_once("if let Some(delta) = step_delta {")
            .unwrap()
            .1
            .split_once("let forwarded = forward_opening_key(")
            .unwrap()
            .0;
        let refresh = movement
            .find("refresh(&filter.text(), PaletteRefresh::Query);")
            .unwrap();
        let last = movement.find("list.last_child()").unwrap();
        let selection = movement.find("list.selected_row()").unwrap();
        let reveal = movement
            .find("reveal_dialog_selection(&list, &row)")
            .unwrap();
        assert!(refresh < last && last < selection && selection < reveal);
    }

    #[test]
    fn background_refresh_tracks_full_commands_and_workflow_paths_across_reordering() {
        use crate::palette::{Accept, Entry};

        let row = |accept| Entry {
            label: "same preview".into(),
            sublabel: None,
            right: None,
            score: 0,
            tier: 0,
            accept,
        };
        let before = [
            row(Accept::PrepareWorkflow("/a/deploy.toml".into())),
            row(Accept::PrepareWorkflow("/b/deploy.toml".into())),
            row(Accept::TypeCommand("echo one".into())),
            row(Accept::TypeCommand("echo two".into())),
        ];
        let after = [before[3].clone(), before[1].clone(), before[0].clone()];
        assert_eq!(super::refreshed_selection(&before, 0, &after), Some(2));
        assert_eq!(super::refreshed_selection(&before, 3, &after), Some(0));
        assert_eq!(super::refreshed_selection(&before, 2, &after), None);
        assert_eq!(super::refreshed_selection(&before, 1, &[]), None);
        assert_eq!(super::refreshed_selection(&before, 4, &after), None);
    }

    #[test]
    fn history_pages_cover_the_snapshot_and_stop_at_both_ends() {
        use super::{palette_count, Accept, HistoryPages, PaletteRefresh::*, MAX_PALETTE_RESULTS};
        let history = (0..2_000)
            .map(|id| unreported(&format!("echo 日志 {id}")))
            .collect::<Vec<_>>();
        let mut pages = HistoryPages::default();
        assert!(pages.update(Query, "", &history, None));
        assert!(!pages.update(Previous, "", &history, None));
        for page in 0..20 {
            let rows = pages.rows(&history);
            assert_eq!(rows.len(), MAX_PALETTE_RESULTS);
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(
                    row.accept,
                    Accept::TypeCommand(history[page * MAX_PALETTE_RESULTS + i].command().clone())
                );
            }
            assert_eq!(pages.update(Next, "", &history, None), page < 19);
        }
        assert_eq!(
            palette_count(&pages.rows(&history), Some(&pages)),
            "1901–2000 / 2000"
        );
        assert!(pages.update(Previous, "", &history, None));
        assert_eq!(pages.start, 1800);
        for (filter, count) in [
            ("cmd:日志", "1–100 / 2000"),
            ("cmd:1999", "1 result"),
            ("cmd:", "0 results"),
            ("missing", "0 results"),
        ] {
            assert!(pages.update(Query, filter, &history, None));
            assert_eq!(pages.start, 0);
            assert_eq!(palette_count(&pages.rows(&history), Some(&pages)), count);
        }
        assert!(!pages.update(Next, "missing", &history, None));
    }

    #[test]
    fn history_pages_follow_full_command_over_a_new_rank_boundary() {
        use super::{palette_count, refreshed_selection, HistoryPages, PaletteRefresh::*};
        let prefix = "界".repeat(520);
        let mut history = (0..100)
            .map(|id| unreported(&format!("{prefix} echo-{id}")))
            .collect::<Vec<_>>();
        let mut pages = HistoryPages::default();
        pages.update(Query, "echo", &history, None);
        let before = pages.rows(&history);
        assert_eq!(palette_count(&before, Some(&pages)), "100 results");
        assert_eq!(before[0].label, before[99].label);
        // A better fuzzy match arriving from disk pushes the selected
        // command across the page boundary despite identical previews.
        history.push(unreported("echo"));
        pages.update(Sources, "echo", &history, Some(&before[99].accept));
        let after = pages.rows(&history);
        assert_eq!(palette_count(&after, Some(&pages)), "101–101 / 101");
        assert_eq!(refreshed_selection(&before, 99, &after), Some(0));
        assert!(!pages.update(Next, "echo", &history, None));
        assert!(pages.update(Previous, "echo", &history, None));
        assert_eq!(
            palette_count(&pages.rows(&history), Some(&pages)),
            "1–100 / 101"
        );
        pages.update(Query, "echo", &history, Some(&before[99].accept));
        assert_eq!(pages.start, 0);
    }

    #[test]
    fn palette_history_snapshot_is_recent_first_and_deduplicated_across_sources() {
        let persisted = vec![
            jterm_core::command_history::CommandHistoryRecord {
                command: "cargo test".into(),
                cwd: Some("/repo".into()),
                exit_code: 0,
                end_time_ms: Some(20),
            },
            jterm_core::command_history::CommandHistoryRecord {
                command: "git status".into(),
                cwd: Some("/repo".into()),
                exit_code: 1,
                end_time_ms: Some(10),
            },
        ];
        let merged = merge_palette_history(
            vec![
                unreported("cargo fmt"),
                HistoryEntry::new("cargo test", Some("/newer"), Some(101)).unwrap(),
            ],
            persisted,
            100,
        );

        assert_eq!(
            merged
                .iter()
                .map(|entry| entry.command().as_ref())
                .collect::<Vec<_>>(),
            ["cargo fmt", "cargo test", "git status"]
        );
        assert_eq!(
            merged[1],
            {
                let mut live = HistoryEntry::new("cargo test", Some("/newer"), Some(101)).unwrap();
                live.attach_recorded(jterm_core::command_history::CommandHistoryRecord {
                    command: "cargo test".into(),
                    cwd: Some("/repo".into()),
                    exit_code: 0,
                    end_time_ms: Some(20),
                });
                live
            },
            "live history wins duplicates"
        );
        let old =
            super::HistoryMatches::search_at("within:1m exit:0 dir:/repo", &merged, Some(60_020))
                .page(&merged, 0, 100);
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].label, "cargo test");
        assert_eq!(
            HistoryEntry::directory_for_copy(&merged, &old[0].accept),
            Some("/repo")
        );
        assert_eq!(
            merged[2],
            HistoryEntry::from_record(jterm_core::command_history::CommandHistoryRecord {
                command: "git status".into(),
                cwd: Some("/repo".into()),
                exit_code: 1,
                end_time_ms: Some(10)
            })
            .unwrap()
        );
    }

    #[test]
    fn initial_palette_modes_keep_their_own_toggle_shortcut() {
        let mut bindings = KeybindingMap::from_defaults();
        let ctrl_shift = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        assert!(palette_toggle_key(
            PaletteMode::All,
            Key::p,
            ctrl_shift,
            &bindings
        ));
        assert!(palette_toggle_key(
            PaletteMode::History,
            Key::h,
            ctrl_shift,
            &bindings
        ));
        assert!(palette_toggle_key(
            PaletteMode::Workflows,
            Key::m,
            ctrl_shift,
            &bindings,
        ));
        assert!(!palette_toggle_key(
            PaletteMode::History,
            Key::p,
            ctrl_shift,
            &bindings
        ));

        let remap = "open_palette = 'F9'\nopen_history_palette = false"
            .parse::<toml::Table>()
            .unwrap();
        bindings.apply_user_overrides(&remap).unwrap();
        assert!(palette_toggle_key(
            PaletteMode::All,
            Key::F9,
            ModifierType::empty(),
            &bindings
        ));
        assert!(!palette_toggle_key(
            PaletteMode::All,
            Key::p,
            ctrl_shift,
            &bindings
        ));
        assert!(!palette_toggle_key(
            PaletteMode::History,
            Key::h,
            ctrl_shift,
            &bindings
        ));
    }
    fn wait_history(state: &jterm_core::workflows::BackgroundRefresh<super::PaletteHistoryLoad>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while state.snapshot().loading {
            assert!(
                std::time::Instant::now() < deadline,
                "history worker did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn only_missing_palette_history_is_treated_as_empty() {
        use std::io::ErrorKind;
        let load = |kind: ErrorKind| super::palette_history_result(Err(kind.into()));
        assert!(load(ErrorKind::NotFound).unwrap().records.is_empty());
        assert!(load(ErrorKind::PermissionDenied).is_err());
        assert!(load(ErrorKind::InvalidData).is_err());
    }

    #[test]
    fn palette_history_live_commands_are_available_while_disk_load_is_blocked() {
        let (release, wait) = std::sync::mpsc::channel();
        let state = super::start_palette_history_load(vec![unreported("cargo test")], move || {
            wait.recv().unwrap();
            Ok(super::RecentHistory {
                records: vec![jterm_core::command_history::CommandHistoryRecord {
                    command: "git status".into(),
                    cwd: None,
                    exit_code: 0,
                    end_time_ms: None,
                }],
                tail_truncated: true,
            })
        });
        let initial = state.snapshot();
        assert!(initial.loading);
        assert_eq!(initial.value.entries[0].command().as_ref(), "cargo test");
        assert_eq!(initial.value.entries.len(), 1);
        release.send(()).unwrap();
        wait_history(&state);
        let completed = state.snapshot();
        assert_eq!(
            completed
                .value
                .entries
                .iter()
                .map(|entry| entry.command().as_ref())
                .collect::<Vec<_>>(),
            ["cargo test", "git status"]
        );
        assert!(!completed.value.failed);
        assert!(completed.value.tail_truncated);
    }

    #[test]
    fn palette_history_reopen_has_separate_results_and_failure_keeps_live_commands() {
        let (release, wait) = std::sync::mpsc::channel();
        let (started, running) = std::sync::mpsc::channel();
        let old = super::start_palette_history_load(vec![unreported("old pane")], move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            Ok(super::RecentHistory {
                records: Vec::new(),
                tail_truncated: false,
            })
        });
        running
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let reopened = super::start_palette_history_load(vec![unreported("new pane")], || Err(()));
        drop(old);
        release.send(()).unwrap();
        wait_history(&reopened);
        let completed = reopened.snapshot();
        assert!(completed.value.failed);
        assert_eq!(completed.value.entries.len(), 1);
        assert_eq!(completed.value.entries[0].command().as_ref(), "new pane");
    }
    #[test]
    fn palette_input_rejects_closed_switched_or_missing_opening_targets() {
        assert!(super::palette_target_matches(Some(&1), Some(&1), true));
        assert!(!super::palette_target_matches(Some(&1), Some(&2), true));
        assert!(!super::palette_target_matches(Some(&1), None, true));
        assert!(!super::palette_target_matches(Some(&1), Some(&1), false));
        assert!(!super::palette_target_matches(None::<&u64>, Some(&1), true));
    }

    #[test]
    fn palette_input_and_ai_dispatch_use_the_captured_pane() {
        let source = include_str!("command_palette.rs");
        let accept = source
            .split("    fn accept_palette_entry(")
            .nth(1)
            .unwrap()
            .split("    fn generate_command_for_review(")
            .next()
            .unwrap();
        assert!(accept.contains("self.palette_input_target(target)"));
        assert!(accept.contains("self.open_cli_tab(action, Some(pane))"));
        assert!(!accept.contains("current_pane_leaf()"));
        assert!(accept.contains("self.insert_review_text(&pane, &command)"));
        assert!(accept.contains("self.generate_command_for_review(request, pane)"));
        assert!(accept.contains("self.show_workflow_args_dialog(workflow.clone(), pane)"));
        let ai = source
            .split("    fn generate_command_for_review(")
            .nth(1)
            .unwrap()
            .split("    pub(crate) fn toggle_unified_command_palette(")
            .next()
            .unwrap();
        assert!(ai.contains("pane.block_view()"));
        assert!(!ai.contains("current_term_view()"));
    }
}
