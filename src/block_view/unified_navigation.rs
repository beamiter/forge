//! Explicit navigation for the continuous terminal. The mounted renderer
//! supplies scroll coordinates for retained command zones.
use super::UnifiedZoneStore;
use gtk4::{glib, prelude::*};
use std::{cell::Cell, rc::Rc};

const NAVIGATION_EPSILON: f64 = 0.01;
const FOLLOW_SLACK_ROWS: f64 = 1.0;
const MAX_COPY_COMMAND_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandStep {
    Record(u64),
    Live,
    Empty,
    Oldest,
    Retired,
    Unavailable,
}

/// The cursor is an explicit record choice, not an inference from a scroll
/// value: several command heads can clamp to the same last-screen position.
pub(super) fn command_step(
    ids: &[u64],
    current: Option<u64>,
    reading: bool,
    forward: bool,
    value: f64,
    mut proven_value: impl FnMut(u64) -> Option<f64>,
) -> CommandStep {
    if let Some(current) = current {
        let Some(index) = ids.iter().position(|id| *id == current) else {
            return CommandStep::Retired;
        };
        return if forward {
            ids.get(index + 1)
                .copied()
                .map_or(CommandStep::Live, CommandStep::Record)
        } else {
            index
                .checked_sub(1)
                .map_or(CommandStep::Oldest, |index| CommandStep::Record(ids[index]))
        };
    }
    if !reading {
        return if forward {
            CommandStep::Live
        } else {
            ids.last()
                .copied()
                .map_or(CommandStep::Empty, CommandStep::Record)
        };
    }
    if ids.is_empty() {
        return CommandStep::Empty;
    }
    if !value.is_finite() {
        return CommandStep::Unavailable;
    }
    let mut candidate: Option<(u64, f64)> = None;
    let mut latest_proven_value = None;
    for &id in ids {
        let Some(target) = proven_value(id).filter(|target| target.is_finite()) else {
            continue;
        };
        if Some(&id) == ids.last() {
            latest_proven_value = Some(target);
        }
        let on_side = if forward {
            target > value + NAVIGATION_EPSILON
        } else {
            target < value - NAVIGATION_EPSILON
        };
        if !on_side {
            continue;
        }
        let nearer = candidate.is_none_or(|(_, previous)| {
            if forward {
                // Keep the oldest record in a clamped same-value group.
                target < previous
            } else {
                // Previous chooses the newest record in an equal-value group.
                target >= previous
            }
        });
        if nearer {
            candidate = Some((id, target));
        }
    }
    match candidate {
        Some((id, _)) => CommandStep::Record(id),
        None if forward
            && latest_proven_value.is_some_and(|target| target <= value + NAVIGATION_EPSILON) =>
        {
            CommandStep::Live
        }
        None => CommandStep::Unavailable,
    }
}

pub(super) fn is_reading(lower: f64, upper: f64, page: f64, value: f64) -> Option<bool> {
    if ![lower, upper, page, value].iter().all(|n| n.is_finite()) || upper < lower || page <= 0.0 {
        return None;
    }
    Some(value < (upper - page).max(lower) - FOLLOW_SLACK_ROWS)
}

fn sync_reading(
    adjustment: &gtk4::Adjustment,
    reading: &Cell<bool>,
    unread: &Cell<u32>,
) -> Option<bool> {
    let away = is_reading(
        adjustment.lower(),
        adjustment.upper(),
        adjustment.page_size(),
        adjustment.value(),
    )?;
    reading.set(away);
    if !away {
        unread.set(0);
    }
    Some(away)
}

pub(super) fn copyable_command(command: &str) -> bool {
    !command.trim().is_empty()
        && command.len() <= MAX_COPY_COMMAND_BYTES
        && jterm_core::review_input::safe_multiline_display(command, MAX_COPY_COMMAND_BYTES)
            == command
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LiveButtonState {
    AtLive,
    Away,
    Unread(u32),
}

pub(super) fn live_button_state(
    ready: bool,
    reading: bool,
    has_cursor: bool,
    unread: u32,
) -> LiveButtonState {
    if !ready {
        return LiveButtonState::AtLive;
    }
    if unread > 0 {
        LiveButtonState::Unread(unread)
    } else if reading || has_cursor {
        LiveButtonState::Away
    } else {
        LiveButtonState::AtLive
    }
}

pub(super) fn live_button_label(state: &LiveButtonState) -> Option<String> {
    match state {
        LiveButtonState::AtLive => None,
        LiveButtonState::Away => Some("Live".to_owned()),
        LiveButtonState::Unread(count) => Some(format!("Live · {count} new")),
    }
}

pub(super) fn format_record_summary(
    record: &super::CompletedCommandRecord,
    position: Option<(usize, usize)>,
) -> String {
    let mut parts = Vec::with_capacity(4);
    if let Some((index, total)) = position {
        if total > 0 {
            parts.push(format!("{index}/{total}"));
        }
    }
    let outcome = if record.is_background {
        "bg".to_owned()
    } else {
        match record.exit_code {
            Some(0) => "✓".to_owned(),
            Some(code) => format!("exit {code}"),
            None => "exit ?".to_owned(),
        }
    };
    parts.push(outcome);
    if let Some(duration_ms) = record.duration_ms {
        parts.push(super::blocks::format_block_duration(duration_ms));
    }
    let preview = jterm_core::review_input::safe_inline_display(&record.cmd, 180);
    if !preview.trim().is_empty() {
        parts.push(preview);
    }
    parts.join(" · ")
}

pub(super) fn format_navigation_status(
    ready: bool,
    reading: bool,
    unread: u32,
    count: usize,
    has_cursor: bool,
    summary: Option<&str>,
) -> String {
    let mut label = if !ready {
        "Preparing terminal".to_string()
    } else if reading {
        "Reading history".to_string()
    } else {
        "Live".to_string()
    };
    if unread > 0 {
        label.push_str(&format!(" · {unread} unread"));
    }
    if let Some(summary) = summary {
        label.push_str(" · ");
        label.push_str(summary);
    } else if has_cursor {
        label.push_str(" · command no longer retained");
    } else {
        label.push_str(&format!(
            " · {count} command{}",
            if count == 1 { "" } else { "s" }
        ));
    }
    label
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BookmarkButtonState {
    pub(super) sensitive: bool,
    pub(super) bookmarked: bool,
    pub(super) label: &'static str,
    pub(super) tooltip: String,
    pub(super) accessible_label: &'static str,
}

pub(super) fn bookmark_button_state(
    has_record: bool,
    bookmarked: bool,
    command_preview: Option<&str>,
) -> BookmarkButtonState {
    if !has_record {
        return BookmarkButtonState {
            sensitive: false,
            bookmarked: false,
            label: "☆",
            tooltip: "Navigate to a retained command before bookmarking it".to_owned(),
            accessible_label: "Bookmark current command",
        };
    }
    let preview = command_preview
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if bookmarked {
        BookmarkButtonState {
            sensitive: true,
            bookmarked: true,
            label: "★",
            tooltip: preview.map_or_else(
                || "Remove bookmark from current command".to_owned(),
                |command| format!("Remove bookmark from current command: {command}"),
            ),
            accessible_label: "Remove bookmark from current command",
        }
    } else {
        BookmarkButtonState {
            sensitive: true,
            bookmarked: false,
            label: "☆",
            tooltip: preview.map_or_else(
                || "Bookmark current command".to_owned(),
                |command| format!("Bookmark current command: {command}"),
            ),
            accessible_label: "Bookmark current command",
        }
    }
}

/// Hit-test a pointer click strictly inside the left semantic rail gutter
/// (`0 <= x < content_x`) so native text selection and terminal mouse reporting
/// over the cell grid (`x >= content_x`) are never intercepted.
#[cfg_attr(not(any(test, forge_shared_terminal)), allow(dead_code))]
pub(super) fn hit_test_left_rail_zone(
    x: f64,
    y: f64,
    content_x: f64,
    content_y: f64,
    cell_height: f64,
    rows: &[(usize, u64, bool)],
) -> Option<u64> {
    if !x.is_finite()
        || !y.is_finite()
        || !content_x.is_finite()
        || !content_y.is_finite()
        || !cell_height.is_finite()
        || content_x <= 0.0
        || cell_height <= 0.0
    {
        return None;
    }
    if x < 0.0 || x >= content_x || y < content_y {
        return None;
    }
    let row_index = ((y - content_y) / cell_height).floor();
    if !row_index.is_finite() || row_index < 0.0 {
        return None;
    }
    let target_row = row_index as usize;
    rows.iter()
        .find(|(row, _, completed)| *row == target_row && *completed)
        .map(|(_, id, _)| *id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnifiedStatusDotTone {
    Live,
    Selected,
    Reading,
    Unread,
}

impl UnifiedStatusDotTone {
    pub(super) fn css_class(self) -> &'static str {
        match self {
            Self::Live => "dot-live",
            Self::Selected => "dot-selected",
            Self::Reading => "dot-reading",
            Self::Unread => "dot-unread",
        }
    }
}

pub(super) fn status_dot_tone(
    ready: bool,
    reading: bool,
    has_cursor: bool,
    unread: u32,
) -> UnifiedStatusDotTone {
    if !ready {
        UnifiedStatusDotTone::Live
    } else if reading && unread > 0 {
        UnifiedStatusDotTone::Unread
    } else if has_cursor {
        UnifiedStatusDotTone::Selected
    } else if reading {
        UnifiedStatusDotTone::Reading
    } else {
        UnifiedStatusDotTone::Live
    }
}

/// Find the newest earlier completed non-background run of the same command
/// where both records retain output snapshots suitable for comparison.
pub(super) fn previous_comparable_unified_run(
    zones: &UnifiedZoneStore,
    record_id: u64,
) -> Option<u64> {
    let target_index = zones
        .records
        .iter()
        .position(|record| record.id == record_id)?;
    let target = &zones.records[target_index];
    if target.is_background || zones.snapshot(target.id).is_none() {
        return None;
    }
    let needle = target.cmd.trim();
    if needle.is_empty() {
        return None;
    }
    zones
        .records
        .iter()
        .take(target_index)
        .rev()
        .find(|candidate| {
            !candidate.is_background
                && zones.snapshot(candidate.id).is_some()
                && candidate.cmd.trim() == needle
        })
        .map(|candidate| candidate.id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct UnifiedZoneContextSummary {
    pub(super) copyable: bool,
    pub(super) bookmarked: bool,
    pub(super) comparable_previous_id: Option<u64>,
    pub(super) reinputtable: bool,
}

pub(super) fn unified_zone_context_summary(
    zones: &UnifiedZoneStore,
    record_id: u64,
    bookmarked: bool,
    bracketed_paste: bool,
) -> Option<UnifiedZoneContextSummary> {
    let record = zones
        .records
        .iter()
        .find(|record| record.id == record_id && !record.is_background)?;
    let copyable = record.command_source != super::CommandTextSource::ScreenAfterTruncation
        && copyable_command(&record.cmd);
    let comparable_previous_id = previous_comparable_unified_run(zones, record_id);
    let reinputtable =
        copyable && super::selected_command_recall_is_lossless(&record.cmd, bracketed_paste);
    Some(UnifiedZoneContextSummary {
        copyable,
        bookmarked,
        comparable_previous_id,
        reinputtable,
    })
}

/// Rc data contains no strong VTE, backend or TermView reference. Native
/// signals schedule one idle refresh through a Weak navigation strip.
pub(super) struct NavigationBindings {
    pub(super) terminal: gtk4::Widget,
    pub(super) chrome_surface: gtk4::DrawingArea,
    pub(super) adjustment: Option<gtk4::Adjustment>,
    pub(super) fullscreen: Rc<Cell<bool>>,
    pub(super) reading: Rc<Cell<bool>>,
    pub(super) unread: Rc<Cell<u32>>,
    pub(super) cursor: Rc<Cell<Option<u64>>>,
    pub(super) programmatic: Rc<Cell<bool>>,
    pub(super) records: Rc<std::cell::RefCell<UnifiedZoneStore>>,
    pub(super) bookmarks: super::SharedBookmarks,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MetadataKey {
    len: usize,
    first_id: Option<u64>,
    last_id: Option<u64>,
    current_id: Option<u64>,
    bookmark_revision: u64,
}

pub(super) struct NavigationBar {
    pub(super) root: gtk4::Box,
    pub(super) previous: gtk4::Button,
    pub(super) next: gtk4::Button,
    pub(super) bookmark: gtk4::Button,
    pub(super) copy: gtk4::Button,
    pub(super) find: gtk4::Button,
    pub(super) browse: gtk4::Button,
    pub(super) review: gtk4::Button,
    pub(super) live: gtk4::Button,
    live_label: gtk4::Label,
    status_dot: gtk4::Box,
    pub(super) status: gtk4::Label,
    refresh_pending: Cell<bool>,
    suspended: Cell<bool>,
    refresh: std::cell::RefCell<Option<Rc<dyn Fn()>>>,
    metadata_key: Cell<Option<MetadataKey>>,
    command_count: Cell<usize>,
    current_summary: std::cell::RefCell<Option<String>>,
}

fn control(icon: &str, tooltip: &str, accessible: &str) -> gtk4::Button {
    let button = gtk4::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.set_focus_on_click(false);
    button.set_focusable(true);
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk4::accessible::Property::Label(accessible)]);
    button
}

impl NavigationBar {
    pub(super) fn new() -> Rc<Self> {
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        root.add_css_class("unified-navigation");
        root.set_hexpand(true);
        root.set_focusable(false);
        root.update_property(&[gtk4::accessible::Property::Label(
            "Unified command navigation",
        )]);
        let previous = control(
            "go-up-symbolic",
            "Previous command (step backward in history)",
            "Previous command",
        );
        let next = control(
            "go-down-symbolic",
            "Next command; return to live after the newest command",
            "Next command",
        );
        let bookmark = gtk4::Button::with_label("☆");
        bookmark.add_css_class("flat");
        bookmark.add_css_class("unified-bookmark-button");
        bookmark.set_focus_on_click(false);
        bookmark.set_focusable(true);
        bookmark.set_tooltip_text(Some("Navigate to a retained command before bookmarking it"));
        bookmark.update_property(&[gtk4::accessible::Property::Label(
            "Bookmark current command",
        )]);
        let copy = control(
            "edit-copy-symbolic",
            "Copy current command",
            "Copy current command",
        );
        let find = control(
            "edit-find-symbolic",
            "Find in this terminal (Ctrl+Shift+F)",
            "Find in this terminal",
        );
        let browse = control(
            "view-list-symbolic",
            "Browse completed commands in this pane (Ctrl+Shift+G)",
            "Browse completed commands in this pane",
        );
        let review = control(
            "document-open-recent-symbolic",
            "Review, compare, or export selected command output",
            "Review, compare, or export selected command output",
        );
        let live = gtk4::Button::new();
        live.add_css_class("flat");
        live.add_css_class("unified-live-button");
        live.set_focus_on_click(false);
        live.set_focusable(true);
        live.set_tooltip_text(Some("Return to live output and focus the terminal"));
        live.update_property(&[gtk4::accessible::Property::Label(
            "Return to live output and focus the terminal",
        )]);
        let live_content = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let live_icon = gtk4::Image::from_icon_name("go-bottom-symbolic");
        let live_label = gtk4::Label::new(None);
        live_label.add_css_class("unified-live-label");
        // Keep the icon and let the caption shrink before an unread count
        // can raise the minimum width of the entire terminal pane.
        live_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        live_label.set_width_chars(0);
        live_label.set_visible(false);
        live_content.append(&live_icon);
        live_content.append(&live_label);
        live.set_child(Some(&live_content));

        let status_dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        status_dot.add_css_class("unified-navigation-dot");
        status_dot.add_css_class("dot-live");
        status_dot.set_valign(gtk4::Align::Center);
        status_dot.set_can_target(false);
        status_dot.set_focusable(false);

        let status = gtk4::Label::new(Some("Live"));
        status.add_css_class("unified-navigation-status");
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        status.set_width_chars(1);
        status.set_margin_start(4);
        status.set_margin_end(6);
        previous.set_sensitive(false);
        next.set_sensitive(false);
        bookmark.set_sensitive(false);
        copy.set_sensitive(false);
        live.set_sensitive(false);
        root.append(&previous);
        root.append(&next);
        root.append(&status_dot);
        root.append(&status);
        for button in [&bookmark, &copy, &find, &browse, &review, &live] {
            root.append(button);
        }
        Rc::new(Self {
            root,
            previous,
            next,
            bookmark,
            copy,
            find,
            browse,
            review,
            live,
            live_label,
            status_dot,
            status,
            refresh_pending: Cell::new(false),
            suspended: Cell::new(false),
            refresh: std::cell::RefCell::new(None),
            metadata_key: Cell::new(None),
            command_count: Cell::new(0),
            current_summary: std::cell::RefCell::new(None),
        })
    }

    pub(super) fn schedule_refresh(self: &Rc<Self>) {
        if self.refresh_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(bar) = weak.upgrade() else { return };
            bar.refresh_pending.set(false);
            let refresh = bar.refresh.borrow().clone();
            if let Some(refresh) = refresh {
                refresh();
            }
        });
    }

    pub(super) fn is_suspended(&self) -> bool {
        self.suspended.get()
    }

    pub(super) fn set_suspended(self: &Rc<Self>, suspended: bool) {
        self.suspended.set(suspended);
        self.root.set_visible(!suspended);
        self.schedule_refresh();
    }

    pub(super) fn observe(self: &Rc<Self>, bindings: NavigationBindings) {
        let NavigationBindings {
            terminal,
            chrome_surface,
            adjustment,
            fullscreen,
            reading,
            unread,
            cursor,
            programmatic,
            records,
            bookmarks,
        } = bindings;
        let weak = Rc::downgrade(self);
        let weak_adjustment = adjustment.as_ref().map(|adj| adj.downgrade());
        let fullscreen_for_refresh = fullscreen.clone();
        let reading_for_refresh = reading.clone();
        let unread_for_refresh = unread.clone();
        let cursor_for_refresh = cursor.clone();
        *self.refresh.borrow_mut() = Some(Rc::new(move || {
            let Some(bar) = weak.upgrade() else {
                return;
            };
            let fullscreen = fullscreen_for_refresh.get() || bar.suspended.get();
            bar.root.set_visible(!fullscreen);
            if fullscreen {
                return;
            }
            let ready = weak_adjustment
                .as_ref()
                .and_then(|adjustment| adjustment.upgrade())
                .and_then(|adjustment| {
                    sync_reading(&adjustment, &reading_for_refresh, &unread_for_refresh)
                })
                .is_some();
            let records = records.borrow();
            let bookmarks = bookmarks.borrow();
            let current = cursor_for_refresh.get();
            let key = MetadataKey {
                len: records.records.len(),
                first_id: records.records.front().map(|record| record.id),
                last_id: records.records.back().map(|record| record.id),
                current_id: current,
                bookmark_revision: bookmarks.revision(),
            };
            // Output and adjustment ticks only update scalar state. Inspect
            // the bounded metadata table when its identity, cursor, or
            // bookmark membership changes.
            if bar.metadata_key.replace(Some(key)) != Some(key) {
                let count = records
                    .records
                    .iter()
                    .filter(|record| !record.is_background)
                    .count();
                bar.command_count.set(count);
                let current_record =
                    current.and_then(|id| records.records.iter().find(|record| record.id == id));
                let position = current_record.and_then(|record| {
                    if record.is_background {
                        let total = records.records.len();
                        records
                            .records
                            .iter()
                            .position(|item| item.id == record.id)
                            .map(|idx| (idx + 1, total))
                    } else {
                        records
                            .records
                            .iter()
                            .filter(|item| !item.is_background)
                            .position(|item| item.id == record.id)
                            .map(|idx| (idx + 1, count))
                    }
                });
                let command_preview = current_record
                    .map(|record| jterm_core::review_input::safe_inline_display(&record.cmd, 180));
                let summary = current_record.map(|record| format_record_summary(record, position));
                let current_bookmarked =
                    current_record.is_some_and(|record| bookmarks.contains(record.id));
                let bookmark_state = bookmark_button_state(
                    current_record.is_some(),
                    current_bookmarked,
                    command_preview.as_deref(),
                );
                bar.bookmark.set_sensitive(bookmark_state.sensitive);
                if bar.bookmark.label().as_deref() != Some(bookmark_state.label) {
                    bar.bookmark.set_label(bookmark_state.label);
                }
                if bookmark_state.bookmarked {
                    bar.bookmark.add_css_class("bookmarked");
                } else {
                    bar.bookmark.remove_css_class("bookmarked");
                }
                bar.bookmark.set_tooltip_text(Some(&bookmark_state.tooltip));
                bar.bookmark
                    .update_property(&[gtk4::accessible::Property::Label(
                        bookmark_state.accessible_label,
                    )]);
                bar.copy.set_sensitive(current_record.is_some_and(|record| {
                    !record.is_background
                        && record.command_source != super::CommandTextSource::ScreenAfterTruncation
                        && copyable_command(&record.cmd)
                }));
                bar.copy
                    .set_tooltip_text(Some(&command_preview.as_ref().map_or_else(
                        || "Navigate to a retained command before copying it".to_string(),
                        |command| format!("Copy current command: {command}"),
                    )));
                *bar.current_summary.borrow_mut() = summary;
            }
            drop(bookmarks);
            let reading = reading_for_refresh.get();
            let unread = unread_for_refresh.get();
            let count = bar.command_count.get();
            let label = format_navigation_status(
                ready,
                reading,
                unread,
                count,
                current.is_some(),
                bar.current_summary.borrow().as_deref(),
            );
            if bar.status.text().as_str() != label {
                bar.status.set_text(&label);
                bar.status.set_tooltip_text(Some(&label));
                bar.status
                    .update_property(&[gtk4::accessible::Property::Label(&label)]);
            }
            let dot_tone = status_dot_tone(ready, reading, current.is_some(), unread);
            for class in ["dot-live", "dot-selected", "dot-reading", "dot-unread"] {
                if class == dot_tone.css_class() {
                    bar.status_dot.add_css_class(class);
                } else {
                    bar.status_dot.remove_css_class(class);
                }
            }
            bar.previous
                .set_sensitive(ready && (count > 0 || current.is_some()));
            bar.next
                .set_sensitive(ready && (reading || current.is_some()));
            let live_state = live_button_state(ready, reading, current.is_some(), unread);
            bar.live
                .set_sensitive(live_state != LiveButtonState::AtLive);
            match live_button_label(&live_state) {
                Some(text) => {
                    if bar.live_label.text().as_str() != text {
                        bar.live_label.set_text(&text);
                    }
                    bar.live_label.set_visible(true);
                }
                None => {
                    bar.live_label.set_visible(false);
                }
            }
            match live_state {
                LiveButtonState::AtLive => {
                    bar.root.remove_css_class("reading");
                    bar.live.remove_css_class("unified-live-away");
                    bar.live.remove_css_class("unified-live-unread");
                    bar.live
                        .set_tooltip_text(Some("Return to live output and focus the terminal"));
                    bar.live
                        .update_property(&[gtk4::accessible::Property::Label(
                            "Return to live output and focus the terminal",
                        )]);
                }
                LiveButtonState::Away => {
                    bar.root.add_css_class("reading");
                    bar.live.add_css_class("unified-live-away");
                    bar.live.remove_css_class("unified-live-unread");
                    bar.live
                        .set_tooltip_text(Some("Return to live output and focus the terminal"));
                    bar.live
                        .update_property(&[gtk4::accessible::Property::Label(
                            "Return to live output and focus the terminal",
                        )]);
                }
                LiveButtonState::Unread(count) => {
                    bar.root.add_css_class("reading");
                    bar.live.remove_css_class("unified-live-away");
                    bar.live.add_css_class("unified-live-unread");
                    let tip = format!("Return to live output ({count} new) and focus the terminal");
                    bar.live.set_tooltip_text(Some(&tip));
                    bar.live
                        .update_property(&[gtk4::accessible::Property::Label(&format!(
                            "Return to live output ({count} new)"
                        ))]);
                }
            }
        }));
        {
            let keys = gtk4::EventControllerKey::new();
            let terminal_for_esc = terminal.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gtk4::gdk::Key::Escape {
                    if let Some(terminal) = terminal_for_esc.upgrade() {
                        terminal.grab_focus();
                    }
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            self.root.add_controller(keys);
        }
        if let Some(adjustment) = adjustment {
            let fullscreen_for_range = fullscreen.clone();
            let reading_for_range = reading.clone();
            let unread_for_range = unread.clone();
            let last_value = Cell::new(adjustment.value());
            let weak = Rc::downgrade(self);
            let weak_chrome = chrome_surface.downgrade();
            adjustment.connect_value_changed(move |adjustment| {
                let Some(bar) = weak.upgrade() else { return };
                let value = adjustment.value();
                let previous = last_value.replace(value);
                if !fullscreen.get() && !bar.suspended.get() {
                    if value.is_finite()
                        && (value - previous).abs() > NAVIGATION_EPSILON
                        && !programmatic.get()
                        && cursor.replace(None).is_some()
                    {
                        if let Some(surface) = weak_chrome.upgrade() {
                            surface.queue_draw();
                        }
                    }
                    sync_reading(adjustment, &reading, &unread);
                }
                bar.schedule_refresh();
            });
            let weak = Rc::downgrade(self);
            adjustment.connect_changed(move |adjustment| {
                if let Some(bar) = weak.upgrade() {
                    // Range can grow without moving the native viewport. A
                    // completion in this same event must see the new state;
                    // only label/metadata work waits for the coalesced idle.
                    if !fullscreen_for_range.get() && !bar.suspended.get() {
                        sync_reading(adjustment, &reading_for_range, &unread_for_range);
                    }
                    bar.schedule_refresh();
                }
            });
        }
        let weak = Rc::downgrade(self);
        terminal.connect_map(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.schedule_refresh();
            }
        });
        self.schedule_refresh();
    }
}

impl super::TermView {
    pub(super) fn release_unified_navigation_cursor(&self) {
        if let Some(bar) = &self.unified_navigation {
            if self.navigated_record_id.replace(None).is_some() {
                self.active.borrow().unified_chrome_surface.queue_draw();
            }
            bar.schedule_refresh();
        }
    }

    pub(crate) fn return_focus_from_unified_navigation_bar(&self) {
        let Some(bar) = &self.unified_navigation else {
            return;
        };
        let Some(root) = bar.root.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        let Some(focused) = gtk4::prelude::GtkWindowExt::focus(&root) else {
            return;
        };
        if focused == bar.root || focused.is_ancestor(&bar.root) {
            self.active.borrow().grab_focus();
        }
    }

    pub(crate) fn unified_navigation_available(&self) -> bool {
        self.unified_navigation.is_some()
            && !self.fullscreen.get()
            && self.bstate.get() != super::BlockState::AltScreen
    }

    /// The caller binds each operation to this pane's weak identity. Buttons
    /// never dispatch an application action by guessing from keyboard focus.
    pub(crate) fn connect_unified_navigation(
        &self,
        callback: impl Fn(crate::keybindings::Action) + 'static,
    ) {
        use crate::keybindings::Action;
        let Some(bar) = &self.unified_navigation else {
            return;
        };
        let callback = Rc::new(callback);
        for (button, action) in [
            (&bar.previous, Action::PreviousCommand),
            (&bar.next, Action::NextCommand),
            (&bar.bookmark, Action::ToggleCurrentCommandBookmark),
            (&bar.copy, Action::CopyCurrentCommand),
            (&bar.find, Action::ToggleSearch),
            (&bar.browse, Action::CrossBlockSearch),
            (&bar.review, Action::CompareSelectedOutputs),
            (&bar.live, Action::ReturnToLive),
        ] {
            let callback = callback.clone();
            button.connect_clicked(move |_| callback(action));
        }
    }

    pub(crate) fn toggle_current_command_bookmark(&self) -> Result<bool, &'static str> {
        if self.unified_navigation.is_none()
            || self.fullscreen.get()
            || self.bstate.get() == super::BlockState::AltScreen
        {
            return Err("Navigate to a command in Unified mode before bookmarking it.");
        }
        let id = self
            .navigated_record_id
            .get()
            .ok_or("Navigate to a command before bookmarking it.")?;
        let now_bookmarked = (self.toggle_bookmark)(id)
            .ok_or("This command is no longer retained; bookmark was not changed.")?;
        self.active.borrow().unified_chrome_surface.queue_draw();
        if let Some(bar) = &self.unified_navigation {
            bar.schedule_refresh();
        }
        Ok(now_bookmarked)
    }

    pub(crate) fn navigate_command(
        &self,
        forward: bool,
    ) -> Result<super::RecordNavigationResult, &'static str> {
        let Some(bar) = &self.unified_navigation else {
            return Err("Command navigation is available in Unified mode.");
        };
        if self.fullscreen.get() || self.bstate.get() == super::BlockState::AltScreen {
            return Err("Exit the full-screen app before navigating command history.");
        }
        let ids: Vec<_> = self
            .render_backend
            .records()
            .iter()
            .filter(|record| !record.is_background())
            .map(|record| record.id())
            .collect();
        let value = self
            .active
            .borrow()
            .surface_adjustment()
            .map_or(f64::NAN, |adjustment| adjustment.value());
        let plan = command_step(
            &ids,
            self.navigated_record_id.get(),
            self.user_scrolled_up.get(),
            forward,
            value,
            |id| self.render_backend.record_scroll_value(id),
        );
        let result = match plan {
            CommandStep::Record(id) => Ok(self.navigate_to_record_id(id, false)),
            CommandStep::Live => {
                self.return_to_live();
                Ok(super::RecordNavigationResult::Navigated)
            }
            CommandStep::Empty => Err("No completed commands yet. Browse becomes available as commands finish."),
            CommandStep::Oldest => Err("This is the oldest retained command."),
            CommandStep::Retired => {
                self.navigated_record_id.set(None);
                self.active.borrow().unified_chrome_surface.queue_draw();
                Err("The current command is no longer retained. Browse the remaining commands.")
            }
            CommandStep::Unavailable => Err("No exact command location in that direction. Use Browse to inspect retained commands."),
        };
        bar.schedule_refresh();
        result
    }

    /// A presentation-only jump: no input bytes, selection edits, command
    /// replay, or shell redraw. VTE resumes its own native bottom following.
    pub(crate) fn return_to_live(&self) -> bool {
        if !self.reveal_unified_live_input() {
            return false;
        }
        if self.root.is_mapped() {
            self.grab_focus();
        }
        true
    }

    /// Tab activation reveals the native input without taking focus away
    /// from a global Find entry. Only an explicit Return to live focuses it.
    pub(super) fn reveal_unified_live_input(&self) -> bool {
        if self.fullscreen.get() || self.bstate.get() == super::BlockState::AltScreen {
            return false;
        }
        self.navigated_record_id.set(None);
        self.user_scrolled_up.set(false);
        self.unread_count.set(0);
        self.jump_fab.set_visible(false);
        let previous = self.programmatic_scroll.replace(true);
        if let Some(adjustment) = self.active.borrow().surface_adjustment() {
            adjustment
                .set_value((adjustment.upper() - adjustment.page_size()).max(adjustment.lower()));
        }
        self.programmatic_scroll.set(previous);
        self.active.borrow().unified_chrome_surface.queue_draw();
        if let Some(bar) = &self.unified_navigation {
            bar.schedule_refresh();
        } else {
            super::reveal_live_input_now(
                &self.scroll_debouncer,
                &self.unread_count,
                &self.jump_fab,
                &self.block_list,
                &self.block_scroll,
            );
        }
        true
    }

    pub(crate) fn copy_unified_record_command(&self, record_id: u64) -> Result<(), &'static str> {
        if self.unified_navigation.is_none()
            || self.fullscreen.get()
            || self.bstate.get() == super::BlockState::AltScreen
        {
            return Err("Navigate to a command in Unified mode before copying it.");
        }
        let command = {
            let records = self.render_backend.records();
            let record = records
                .iter()
                .find(|record| record.id() == record_id)
                .ok_or("This command is no longer retained; nothing was copied.")?;
            let command = record.command();
            if matches!(record, super::BackendRecordRef::Metadata { record, .. }
                if record.command_source == super::CommandTextSource::ScreenAfterTruncation)
            {
                return Err("Only a truncated command was retained; nothing was copied.");
            }
            if record.is_background() || !copyable_command(command) {
                return Err("This command is empty, too large, or contains hidden controls; nothing was copied.");
            }
            command.to_owned()
        };
        self.root.clipboard().set_text(&command);
        Ok(())
    }

    pub(crate) fn copy_current_command(&self) -> Result<(), &'static str> {
        if self.unified_navigation.is_none()
            || self.fullscreen.get()
            || self.bstate.get() == super::BlockState::AltScreen
        {
            return Err("Navigate to a command in Unified mode before copying it.");
        }
        let id = self
            .navigated_record_id
            .get()
            .ok_or("Navigate to a command before copying it.")?;
        self.copy_unified_record_command(id)
    }

    pub(crate) fn reinput_unified_record(&self, record_id: u64) -> Result<(), &'static str> {
        if self.unified_navigation.is_none()
            || self.fullscreen.get()
            || self.bstate.get() == super::BlockState::AltScreen
        {
            return Err("Cannot reinput a command while a full-screen app is active.");
        }
        let bracketed_paste = self.bracketed_paste.get();
        let command = {
            let records = self.render_backend.records();
            let record = records
                .iter()
                .find(|record| record.id() == record_id)
                .ok_or("This command is no longer retained.")?;
            if record.is_background() {
                return Err("Background output has no command to reinput.");
            }
            if matches!(record, super::BackendRecordRef::Metadata { record, .. }
                if record.command_source == super::CommandTextSource::ScreenAfterTruncation)
            {
                return Err("Only a truncated command was retained; nothing was reinserted.");
            }
            let command = record.command();
            if !copyable_command(command)
                || !super::selected_command_recall_is_lossless(command, bracketed_paste)
            {
                return Err("This command cannot be losslessly reinserted at the prompt.");
            }
            command.to_owned()
        };
        let suggestion = super::click_cursor::suggestion_rgb(&self.config.borrow().palette);
        if self
            .verified_submission
            .try_recall_command(&command, bracketed_paste, suggestion)
        {
            self.active.borrow().grab_focus();
            Ok(())
        } else {
            Err("Wait for an idle shell prompt before reinserting a command.")
        }
    }

    /// Install zone-aware right-click context actions on Unified surfaces
    /// without interfering with native selection, links, AltScreen, or app
    /// mouse reporting. Right-clicking outside a completed command zone leaves
    /// the event unclaimed so native menus pass through unchanged.
    pub(crate) fn install_unified_context_menu(self: &Rc<Self>) {
        if self.unified_navigation.is_none() {
            return;
        }
        let target = self.active.borrow().focus_widget();
        let right_click = gtk4::GestureClick::new();
        right_click.set_button(gtk4::gdk::BUTTON_SECONDARY);
        right_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let weak_view = Rc::downgrade(self);
        let open_popover = Rc::new(std::cell::RefCell::new(
            glib::WeakRef::<gtk4::Popover>::new(),
        ));
        right_click.connect_pressed(move |gesture, n_press, x, y| {
            if n_press != 1 {
                return;
            }
            let Some(view) = weak_view.upgrade() else {
                return;
            };
            if view.fullscreen.get()
                || view.bstate.get() == super::BlockState::AltScreen
                || view.mouse_reporting_mode.get().is_reporting()
            {
                return;
            }
            let widget = view.active.borrow().focus_widget();
            let Some(record_id) = view
                .render_backend
                .unified_zone_at_point(&widget, x, y, false)
            else {
                return;
            };
            let summary = {
                let records = view.render_backend.records();
                let bookmarked = view.bookmarks.borrow().contains(record_id);
                let bracketed = view.bracketed_paste.get();
                match &records {
                    super::BackendRecords::Metadata(zones) => {
                        unified_zone_context_summary(zones, record_id, bookmarked, bracketed)
                    }
                    super::BackendRecords::Blocks(_) => None,
                }
            };
            let Some(summary) = summary else {
                return;
            };
            if let Some(existing) = open_popover.borrow().upgrade() {
                existing.popdown();
            }

            gesture.set_state(gtk4::EventSequenceState::Claimed);

            let popover = gtk4::Popover::new();
            popover.add_css_class("forge-popup");
            popover.add_css_class("terminal-context-menu");
            popover.set_parent(&widget);
            popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.set_has_arrow(false);
            *open_popover.borrow_mut() = popover.downgrade();
            let guard_focus =
                crate::ui::reference_shell::guard_history_popup_focus(&widget, &popover);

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

            // Preserve native text selection copy and clipboard paste first.
            if view.cross_selection.has_text_selection() {
                let item = make_item("Copy");
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        v.copy_to_clipboard();
                    }
                });
                vbox.append(&item);
            }
            {
                let item = make_item("Paste");
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        v.paste_from_clipboard();
                    }
                });
                vbox.append(&item);
            }

            vbox.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

            {
                let item = make_item("Copy Command");
                item.set_sensitive(summary.copyable);
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        let _ = v.copy_unified_record_command(record_id);
                    }
                });
                vbox.append(&item);
            }
            {
                let item = make_item(if summary.bookmarked {
                    "Remove Bookmark"
                } else {
                    "Bookmark Command"
                });
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        let _ = v.toggle_record_bookmark(record_id);
                    }
                });
                vbox.append(&item);
            }
            {
                let item = make_item("Compare with Previous Run");
                item.set_sensitive(summary.comparable_previous_id.is_some());
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        let _ = v.compare_unified_record_with_previous(record_id);
                    }
                });
                vbox.append(&item);
            }
            {
                let item = make_item("Reinput Command");
                item.set_sensitive(summary.reinputtable);
                let pop = popover.downgrade();
                let v = Rc::downgrade(&view);
                item.connect_clicked(move |_| {
                    if let Some(pop) = pop.upgrade() {
                        pop.popdown();
                    }
                    if let Some(v) = v.upgrade() {
                        let _ = v.reinput_unified_record(record_id);
                    }
                });
                vbox.append(&item);
            }

            popover.set_child(Some(&vbox));
            let pop_unparent = popover.downgrade();
            let focus_back = widget.downgrade();
            popover.connect_closed(move |_| {
                if let Some(pop) = pop_unparent.upgrade() {
                    pop.unparent();
                }
                if let Some(w) = focus_back.upgrade() {
                    if w.is_mapped() {
                        w.grab_focus();
                    }
                }
            });
            guard_focus();
            popover.popup();
        });
        target.add_controller(right_click);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_is_ordered_and_preserves_same_value_record_identity() {
        let ids = [2, 7, 11];
        assert_eq!(
            command_step(&ids, None, false, false, 90.0, |_| None),
            CommandStep::Record(11)
        );
        assert_eq!(
            command_step(&ids, Some(2), false, true, 90.0, |_| Some(90.0)),
            CommandStep::Record(7)
        );
        assert_eq!(
            command_step(&ids, Some(7), false, true, 90.0, |_| Some(90.0)),
            CommandStep::Record(11)
        );
        assert_eq!(
            command_step(&ids, Some(11), false, true, 90.0, |_| None),
            CommandStep::Live
        );
        assert_eq!(
            command_step(&ids, Some(2), true, false, 0.0, |_| None),
            CommandStep::Oldest
        );
        assert_eq!(
            command_step(&ids, Some(3), true, false, 0.0, |_| None),
            CommandStep::Retired
        );
    }

    #[test]
    fn reading_navigation_uses_only_proven_directional_heads_and_stable_ties() {
        let ids = [1, 2, 3, 4, 5];
        let proof = |id| match id {
            1 => Some(10.0),
            2 | 3 => Some(40.0),
            4 | 5 => Some(90.0),
            _ => None,
        };
        assert_eq!(
            command_step(&ids, None, true, true, 70.0, proof),
            CommandStep::Record(4)
        );
        assert_eq!(
            command_step(&ids, None, true, false, 70.0, proof),
            CommandStep::Record(3)
        );
        assert_eq!(
            command_step(&ids, None, true, false, 40.0, proof),
            CommandStep::Record(1)
        );
        assert_eq!(
            command_step(&ids, None, true, true, 40.0, proof),
            CommandStep::Record(4)
        );
        assert_eq!(
            command_step(&ids, None, true, true, 70.0, |_| None),
            CommandStep::Unavailable
        );
        assert_eq!(
            command_step(&ids, None, true, false, f64::NAN, proof),
            CommandStep::Unavailable
        );
        assert_eq!(
            command_step(&ids, None, true, true, 95.0, proof),
            CommandStep::Live,
            "the latest command's proven head is already before the viewport"
        );
        assert_eq!(
            command_step(&ids, None, true, true, 95.0, |id| {
                if id == 5 {
                    None
                } else {
                    proof(id)
                }
            }),
            CommandStep::Unavailable,
            "an older proof cannot prove that the viewport passed the latest command"
        );
    }

    #[test]
    fn reading_observes_range_changes_and_rejects_invalid_geometry() {
        assert_eq!(is_reading(0.0, 100.0, 20.0, 80.0), Some(false));
        assert_eq!(is_reading(0.0, 140.0, 20.0, 80.0), Some(true));
        assert_eq!(is_reading(0.0, 100.0, 20.0, 79.6), Some(false));
        assert_eq!(is_reading(10.0, 5.0, 2.0, 10.0), None);
        assert_eq!(is_reading(0.0, 100.0, 0.0, 20.0), None);
        assert_eq!(is_reading(0.0, f64::INFINITY, 20.0, 0.0), None);
    }

    #[test]
    fn command_copy_keeps_exact_multiline_text_and_rejects_hidden_controls() {
        assert!(copyable_command("printf one\nprintf 二"));
        assert!(!copyable_command(" "));
        assert!(!copyable_command("echo\u{202e}hidden"));
        assert!(!copyable_command("echo\x1b[31mred"));
        assert!(!copyable_command(&"x".repeat(MAX_COPY_COMMAND_BYTES + 1)));
    }

    #[test]
    fn bookmark_button_state_tracks_selection_and_membership() {
        let idle = bookmark_button_state(false, false, None);
        assert!(!idle.sensitive);
        assert!(!idle.bookmarked);
        assert_eq!(idle.label, "☆");
        assert_eq!(idle.accessible_label, "Bookmark current command");
        assert!(idle.tooltip.contains("Navigate to a retained command"));

        let unbookmarked = bookmark_button_state(true, false, Some("cargo test"));
        assert!(unbookmarked.sensitive);
        assert!(!unbookmarked.bookmarked);
        assert_eq!(unbookmarked.label, "☆");
        assert_eq!(unbookmarked.accessible_label, "Bookmark current command");
        assert_eq!(unbookmarked.tooltip, "Bookmark current command: cargo test");

        let bookmarked = bookmark_button_state(true, true, Some("cargo test"));
        assert!(bookmarked.sensitive);
        assert!(bookmarked.bookmarked);
        assert_eq!(bookmarked.label, "★");
        assert_eq!(
            bookmarked.accessible_label,
            "Remove bookmark from current command"
        );
        assert_eq!(
            bookmarked.tooltip,
            "Remove bookmark from current command: cargo test"
        );

        let empty_preview = bookmark_button_state(true, true, Some("   "));
        assert_eq!(
            empty_preview.tooltip,
            "Remove bookmark from current command"
        );
    }

    #[test]
    fn left_rail_hit_test_strictly_excludes_text_grid_and_pending_zones() {
        let rows = [
            (0, 10, true),
            (1, 10, true),
            (2, 11, true),
            (3, 12, false), // pending prompt must not be selectable
        ];
        // Strictly inside left gutter (0 <= x < content_x = 8.0) selects completed zone.
        assert_eq!(
            hit_test_left_rail_zone(0.0, 8.0, 8.0, 8.0, 18.0, &rows),
            Some(10)
        );
        assert_eq!(
            hit_test_left_rail_zone(4.5, 30.0, 8.0, 8.0, 18.0, &rows),
            Some(10)
        );
        assert_eq!(
            hit_test_left_rail_zone(7.99, 44.0, 8.0, 8.0, 18.0, &rows),
            Some(11)
        );

        // Text grid boundary (x >= content_x) NEVER matches so native selection is untouched.
        assert_eq!(
            hit_test_left_rail_zone(8.0, 44.0, 8.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(40.0, 44.0, 8.0, 8.0, 18.0, &rows),
            None
        );

        // Pending zone, negative coords, out-of-bounds rows, and invalid metrics fail closed.
        assert_eq!(
            hit_test_left_rail_zone(3.0, 62.0, 8.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(-1.0, 10.0, 8.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(3.0, 2.0, 8.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(3.0, 120.0, 8.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(3.0, 10.0, 0.0, 8.0, 18.0, &rows),
            None
        );
        assert_eq!(
            hit_test_left_rail_zone(f64::NAN, 10.0, 8.0, 8.0, 18.0, &rows),
            None
        );
    }

    #[test]
    fn status_dot_tone_tracks_live_selected_reading_and_unread() {
        assert_eq!(
            status_dot_tone(false, false, false, 0),
            UnifiedStatusDotTone::Live
        );
        assert_eq!(
            status_dot_tone(true, false, false, 0),
            UnifiedStatusDotTone::Live
        );
        assert_eq!(
            status_dot_tone(true, false, true, 0),
            UnifiedStatusDotTone::Selected
        );
        assert_eq!(
            status_dot_tone(true, true, false, 0),
            UnifiedStatusDotTone::Reading
        );
        assert_eq!(
            status_dot_tone(true, true, true, 0),
            UnifiedStatusDotTone::Selected
        );
        assert_eq!(
            status_dot_tone(true, true, false, 3),
            UnifiedStatusDotTone::Unread
        );
        assert_eq!(
            status_dot_tone(true, true, true, 2),
            UnifiedStatusDotTone::Unread
        );
        assert_eq!(UnifiedStatusDotTone::Live.css_class(), "dot-live");
        assert_eq!(UnifiedStatusDotTone::Selected.css_class(), "dot-selected");
        assert_eq!(UnifiedStatusDotTone::Reading.css_class(), "dot-reading");
        assert_eq!(UnifiedStatusDotTone::Unread.css_class(), "dot-unread");
    }

    #[test]
    fn unified_zone_context_summary_resolves_previous_run_and_action_flags() {
        let mut zones = UnifiedZoneStore::new();
        let push = |zones: &mut UnifiedZoneStore,
                    id: u64,
                    cmd: &str,
                    out: Option<&str>,
                    bg: bool,
                    truncated: bool| {
            zones
                .records
                .push_back(super::super::CompletedCommandRecord {
                    id,
                    cmd: cmd.to_owned(),
                    exit_code: Some(0),
                    start_time_ms: Some(1_000),
                    end_time_ms: Some(1_025),
                    duration_ms: Some(25),
                    cwd: Some("/tmp".to_owned()),
                    is_background: bg,
                    completion_provenance: super::super::CompletionProvenance::ShellReported,
                    command_source: if truncated {
                        super::super::CommandTextSource::ScreenAfterTruncation
                    } else {
                        super::super::CommandTextSource::ShellReported
                    },
                    start_mark_seen: true,
                });
            if let Some(plain) = out {
                zones.snapshots.insert(
                    id,
                    super::super::ZoneOutputSnapshot {
                        plain: plain.to_owned(),
                        truncated: false,
                    },
                );
            }
        };
        push(&mut zones, 1, "cargo test", Some("old ok\n"), false, false);
        push(&mut zones, 2, "ls -la", Some("files\n"), false, false);
        push(&mut zones, 3, "cargo test", None, false, false);
        push(
            &mut zones,
            4,
            "  cargo test  ",
            Some("new ok\n"),
            false,
            false,
        );
        push(&mut zones, 5, "", Some("bg\n"), true, false);
        push(&mut zones, 6, "echo hi", Some("hi\n"), false, true);

        // Record 4 matches earlier record 1 (skips record 3 which has no retained output).
        let summary4 = unified_zone_context_summary(&zones, 4, true, true).unwrap();
        assert!(summary4.copyable);
        assert!(summary4.bookmarked);
        assert_eq!(summary4.comparable_previous_id, Some(1));
        assert!(summary4.reinputtable);

        // Record 2 has no earlier matching run.
        let summary2 = unified_zone_context_summary(&zones, 2, false, true).unwrap();
        assert!(summary2.copyable);
        assert!(!summary2.bookmarked);
        assert_eq!(summary2.comparable_previous_id, None);
        assert!(summary2.reinputtable);

        // Record 5 (background) has no command zone actions.
        assert_eq!(unified_zone_context_summary(&zones, 5, false, true), None);

        // Record 6 (truncated command) cannot be copied or reinserted.
        let summary6 = unified_zone_context_summary(&zones, 6, false, true).unwrap();
        assert!(!summary6.copyable);
        assert!(!summary6.reinputtable);
    }
}
