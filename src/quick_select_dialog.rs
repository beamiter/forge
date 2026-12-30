use crate::quick_select::{QuickSelect, RowMask, MAX_QUERY_CHARS};
use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk4 as gtk;
use libadwaita as adw;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[path = "quick_select_filters.rs"]
mod filters;

use crate::list_paging::ListMove;

#[path = "quick_select_shortcuts.rs"]
mod shortcuts;

#[cfg(forge_shared_terminal)]
impl QuickSelect {
    /// Use the same cell provenance and concealment rules for both GTK hosts.
    pub(crate) fn scan_cell_frame(
        &mut self,
        frame: &jterm_engine::frame::CellFrame,
        clipped: bool,
    ) {
        let rows = frame.rows();
        self.scan_grid(
            rows.len(),
            |row| rows[row].wrapped,
            |row, line| {
                use jterm_engine::WrapMargin;
                let margin = frame.wrap_margin(row);
                if (row == 0 && clipped) || margin == WrapMargin::Resized {
                    return None;
                }
                let cells = &rows[row].cells;
                let width = if rows[row].wrapped {
                    let gap = usize::from(margin == WrapMargin::SyntheticGap);
                    frame
                        .synthetic_copy_suffix_start(row)
                        .unwrap_or_else(|| cells.len().saturating_sub(gap))
                } else {
                    cells
                        .iter()
                        .rposition(|cell| !cell.is_reflow_trimmable_blank())
                        .map_or(0, |col| col + 1)
                };
                for (column, cell) in cells.get(..width)?.iter().enumerate() {
                    if cell.flags.wide_continuation() {
                        continue;
                    }
                    if cell.flags.concealed() {
                        return None;
                    }
                    let mut scalar = [0; 4];
                    line.push(
                        frame
                            .cluster_text(row, column)
                            .unwrap_or_else(|| cell.character.encode_utf8(&mut scalar)),
                    )?;
                }
                Some(())
            },
        );
    }
}

/// Pin refreshes to the opening pane without extending its lifetime.
pub(crate) struct Source {
    initial: Snapshot,
    reload: Box<dyn Fn() -> Option<Snapshot>>,
}

pub(crate) fn block(view: &Rc<crate::block_view::TermView>) -> Source {
    let initial = view.quick_select().into();
    let view = Rc::downgrade(view);
    Source {
        initial,
        reload: Box::new(move || Some(view.upgrade()?.quick_select().into())),
    }
}

#[cfg(all(forge_shared_terminal, target_os = "linux"))]
pub(crate) fn screen(
    pane: &Rc<jterm_gtk_view::TerminalPane<crate::pty::OwnedPty>>,
) -> Option<Source> {
    let initial = capture_screen(pane)?;
    let pane = Rc::downgrade(pane);
    Some(Source {
        initial,
        reload: Box::new(move || capture_screen(pane.upgrade()?.as_ref())),
    })
}

struct Snapshot {
    ready: QuickSelect,
    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    alternate: Option<Alternate>,
}

impl From<QuickSelect> for Snapshot {
    fn from(ready: QuickSelect) -> Self {
        Self {
            ready,
            #[cfg(all(forge_shared_terminal, target_os = "linux"))]
            alternate: None,
        }
    }
}

#[cfg(all(forge_shared_terminal, target_os = "linux"))]
pub(crate) struct Alternate {
    observer: jterm_gtk_view::RuntimeObserver,
    painted: gtk::glib::GString,
}

#[cfg(all(forge_shared_terminal, target_os = "linux"))]
impl Alternate {
    /// A read-only observer supplies wrap metadata that a TextView lacks.
    /// Never mix newer PTY content, primary history or a different geometry
    /// into the snapshot. The painted buffer includes right padding.
    pub(crate) fn matches(frame: &jterm_engine::frame::CellFrame, mut painted: &str) -> bool {
        if frame.stamp().screen != jterm_engine::frame::Screen::Alternate {
            return false;
        }
        for (row, data) in frame.rows().iter().enumerate() {
            if row > 0 {
                let Some(rest) = painted.strip_prefix('\n') else {
                    return false;
                };
                painted = rest;
            }
            for (column, cell) in data.cells.iter().enumerate() {
                if cell.flags.wide_continuation() {
                    continue;
                }
                let mut scalar = [0; 4];
                let text = frame
                    .cluster_text(row, column)
                    .unwrap_or_else(|| cell.character.encode_utf8(&mut scalar));
                let Some(rest) = painted.strip_prefix(text) else {
                    return false;
                };
                painted = rest;
            }
        }
        painted.is_empty()
    }

    fn snapshot(&self) -> Option<QuickSelect> {
        let publication = self.observer.latest()?;
        if !Self::matches(&publication.frame, &self.painted) {
            return None;
        }
        let mut picker = QuickSelect::new();
        picker.scan_cell_frame(&publication.frame, false);
        Some(picker)
    }
}

impl Snapshot {
    fn resolve(self, display: impl FnOnce(QuickSelect) + 'static) {
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if let Some(alternate) = self.alternate {
            if let Some(picker) = alternate.snapshot() {
                display(picker);
            } else {
                // Publication is asynchronous (16 ms cadence). Own focus
                // immediately, keep typing responsive and never poll the PTY.
                gtk::glib::timeout_add_local_once(
                    std::time::Duration::from_millis(24),
                    move || {
                        display(alternate.snapshot().unwrap_or(self.ready));
                    },
                );
            }
            return;
        }
        display(self.ready);
    }
}

/// GtkTextView paragraphs are physical rows. Use the pane's painted
/// reference context to recover the *one logical line* at each row, not
/// the surrounding lines, OSC 8 URI or an unrelated live grid. Never move
/// the cursor or change the selection to retrieve text.
#[cfg(all(forge_shared_terminal, target_os = "linux"))]
fn capture_screen(pane: &jterm_gtk_view::TerminalPane<crate::pty::OwnedPty>) -> Option<Snapshot> {
    use unicode_width::UnicodeWidthStr;
    let view = pane.screen();
    if !view.is_mapped() || view.is_editable() || !pane.view_is_attached() {
        return None;
    }
    let buffer = view.buffer();
    let mut snapshot = QuickSelect::new();
    let (cols, rows) = pane.grid_size();
    let cols = usize::from(cols);
    // The history canvas renders an extra paragraph below the terminal
    // grid for smooth scrolling. It can belong to the preceding logical
    // line, so limiting the loop alone would still copy offscreen text.
    let rows = i32::from(rows).min(buffer.line_count());
    let overscan = rows < buffer.line_count();
    // A standalone pane exposes a physical-row scrollbar next to its
    // overlay, but not the offscreen wrap flag. At the live edge we cannot
    // certify the first logical line if earlier history exists. A scrolled
    // presentation can instead certify it via the reference context.
    let rail = view
        .ancestor(gtk::Overlay::static_type())
        .and_then(|overlay| overlay.next_sibling())
        .and_then(|sibling| sibling.downcast::<gtk::Scrollbar>().ok())
        .filter(|bar| bar.orientation() == gtk::Orientation::Vertical)
        .map(|bar| bar.adjustment());
    let preceding = rail.as_ref().is_none_or(|a| a.value() > a.lower());
    let following = rail
        .as_ref()
        .is_some_and(|a| a.value() + a.page_size() < a.upper());
    let mut budget = crate::quick_select::MAX_BYTES;
    let mut lines = Vec::new();
    let mut skip_next = false;
    let mut group_start = 0;
    let mut missing_wraps = false;
    let mut may_observe = !overscan && !following && !preceding;
    for row in 0..rows {
        let start = buffer.iter_at_line(row)?;
        if start.ends_line() {
            if skip_next {
                lines.truncate(group_start);
                snapshot.mark_limited();
            }
            skip_next = false;
            continue;
        }
        let mut end = start;
        end.forward_to_line_end();
        let raw = buffer.text(&start, &end, false);
        let raw = raw.trim_end_matches(' ');
        let full = raw.width().saturating_add(1) >= cols;
        let rect = view.iter_location(&start);
        let (x, y) = view.buffer_to_window_coords(
            gtk::TextWindowType::Widget,
            rect.x() + rect.width() / 4,
            rect.y() + rect.height() / 2,
        );
        let context = pane.local_reference_text_at(x.into(), y.into());
        // A terminal pads short physical rows to the viewport width.
        // Prefer the actual logical line boundaries whenever available.
        let (value, continuation, wraps) = if let Some((context, offset)) = &context {
            let tail = context[*offset..].split('\n').next()?;
            (
                tail,
                *offset > 0 && !context[..*offset].ends_with('\n'),
                tail.trim_end_matches(' ').len() > raw.len(),
            )
        } else {
            (raw, skip_next, full)
        };
        skip_next = wraps;
        if !continuation {
            group_start = lines.len();
        }
        // SGR 8 uses an ink mask, not GtkTextTag::invisible. A covered
        // fragment invalidates the logical line, including an earlier head.
        let mut style = start;
        let concealed = loop {
            if style.tags().iter().any(|tag| {
                tag.name()
                    .is_some_and(|name| name.starts_with("jterm-concealed-"))
            }) {
                break true;
            }
            if !style.forward_to_tag_toggle(None::<&gtk::TextTag>) || style.offset() >= end.offset()
            {
                break false;
            }
        };
        // The head may already contain the offscreen tail. If the bottom
        // row has no context, its trimmed width cannot prove a hard break.
        let uncertain_end = overscan && (wraps || context.is_none());
        let uncertain_edge = (row == 0 && preceding && !following)
            || (row + 1 == rows && (uncertain_end || (following && full)));
        may_observe &= !concealed;
        if concealed || uncertain_edge {
            lines.truncate(group_start);
            snapshot.mark_limited();
            continue;
        }
        if continuation {
            // The previous physical row already supplied this value.
            continue;
        }
        // Mouse-reporting applications and explicit links may not
        // expose reference context. Never guess at an uncertain wrap.
        if context.is_none() && (full || (row == 0 && preceding)) {
            missing_wraps = true;
            snapshot.mark_limited();
            continue;
        }
        let Some(left) = budget.checked_sub(value.len()) else {
            may_observe = false;
            snapshot.mark_limited();
            break;
        };
        budget = left;
        lines.push(value.to_owned());
    }
    for line in lines.iter().rev() {
        snapshot.scan(line);
    }
    let mut result = Snapshot::from(snapshot);
    if missing_wraps
        && may_observe
        && buffer.char_count() as usize <= crate::quick_select::MAX_BYTES
    {
        if let Some(observer) = pane.runtime().and_then(|owner| owner.observe().ok()) {
            let (start, end) = buffer.bounds();
            let painted = buffer.text(&start, &end, false);
            if painted.len() <= crate::quick_select::MAX_BYTES {
                result.alternate = Some(Alternate { observer, painted });
            }
        }
    }
    Some(result)
}

pub(crate) fn owns_keyboard(window: &adw::ApplicationWindow) -> bool {
    window
        .visible_dialog()
        .is_some_and(|dialog| dialog.has_css_class("quick-select"))
}

fn owner_is_current(owner: &gtk::Widget, child: &impl IsA<gtk::Widget>) -> bool {
    owner.is_mapped()
        && owner.root() == child.root()
        && owner
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|window| window.is_active())
}

fn close_picker(dialog: &adw::Dialog, closing: &Cell<bool>) {
    if closing.replace(true) {
        return;
    }
    // libadwaita 1.5 maps the dialog before opening its sheet. Until the
    // content maps, force_close() would leave the sheet scheduled to open.
    let Some(content) = dialog.child().filter(|child| !child.is_mapped()) else {
        dialog.force_close();
        return;
    };
    let dialog = dialog.downgrade();
    content.add_tick_callback(move |_, _| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.force_close();
        }
        gtk::glib::ControlFlow::Break
    });
}

struct ResultRow {
    row: gtk::ListBoxRow,
    mark: gtk::CheckButton,
    hint: gtk::Label,
    last_slot: Cell<Option<usize>>,
}

const LIMITED_HELP: &str =
    "Quick Select skips hidden or potentially clipped lines and stops at its scan limit.";

struct Results {
    snapshot: Rc<RefCell<QuickSelect>>,
    input: crate::find_input::FindInput,
    query: gtk::glib::WeakRef<gtk::Entry>,
    rows: RefCell<Vec<ResultRow>>,
    generation: Cell<u64>,
    loading: Cell<bool>,
    reveal_ticks: Cell<u8>,
    footer: gtk::Box,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    status: gtk::Label,
    copy: gtk::Button,
    all: gtk::Button,
    json: gtk::Button,
    args: gtk::Button,
    clear: gtk::Button,
    mark_matches: gtk::Button,
    mark_menu: gtk::MenuButton,
    // The entry retains the original filter and caret during review.
    return_row: Cell<Option<i32>>,
}

impl Results {
    fn load(self: &Rc<Self>, query: &gtk::Entry, source: Option<Snapshot>) {
        // A delayed alternate-screen observation may complete after a new
        // refresh. Invalidate its rows and copy targets before awaiting it.
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.loading.set(true);
        self.return_row.set(None);
        self.mark_menu.set_sensitive(false);
        *self.snapshot.borrow_mut() = QuickSelect::new();
        for result in self.rows.take() {
            self.list.remove(&result.row);
        }
        self.copy.set_sensitive(false);
        self.all.set_sensitive(false);
        self.json.set_sensitive(false);
        self.args.set_sensitive(false);
        self.clear.set_visible(false);
        self.update_batch_label();
        self.status.set_text("");
        self.status.set_tooltip_text(None);
        self.status
            .update_property(&[gtk::accessible::Property::Description("")]);
        let Some(source) = source else {
            self.populate(QuickSelect::unavailable(), query);
            return;
        };
        self.empty.set_text("Reading terminal…");
        let results = Rc::downgrade(self);
        let query = query.downgrade();
        source.resolve(move |picker| {
            let (Some(results), Some(query)) = (results.upgrade(), query.upgrade()) else {
                return;
            };
            if results.generation.get() == generation {
                results.populate(picker, &query);
            }
        });
    }

    fn reveal_selected(&self) {
        let Some(row) = self.list.selected_row().filter(|row| row.is_visible()) else {
            return;
        };
        if let Some(bounds) = row.compute_bounds(&self.list) {
            self.scroll
                .vadjustment()
                .clamp_page(bounds.y() as f64, (bounds.y() + bounds.height()) as f64);
        }
    }

    // Filtering and refreshing can leave rows at their previous coordinates
    // until the next layout, even when both result sets have the same size.
    // Follow the latest selection once. Manual scrolling stays independent.
    fn reveal_after_layout(self: &Rc<Self>) {
        // GTK ticks run before allocation. Always wait for a fresh layout
        // between two ticks, including edits made late in the current frame.
        // Another edit restarts the wait without adding a second callback.
        if self.reveal_ticks.replace(2) != 0 {
            return;
        }
        let results = Rc::downgrade(self);
        self.list.add_tick_callback(move |_, _| {
            let Some(results) = results.upgrade() else {
                return gtk::glib::ControlFlow::Break;
            };
            if results.reveal_ticks.get() == 2 {
                results.reveal_ticks.set(1);
                return gtk::glib::ControlFlow::Continue;
            }
            results.reveal_ticks.set(0);
            results.reveal_selected();
            gtk::glib::ControlFlow::Break
        });
    }

    fn populate(self: &Rc<Self>, mut picker: QuickSelect, query: &gtk::Entry) {
        if picker.is_limited() {
            self.status.set_tooltip_text(Some(LIMITED_HELP));
            self.status
                .update_property(&[gtk::accessible::Property::Description(LIMITED_HELP)]);
        }
        // Allocate each row once. Its immutable index identifies the original
        // value even across a query edit between pointer press and release.
        let mut rows = Vec::new();
        for (index, item) in picker.results() {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            // The compact footer and each row share the same breakpoint.
            // Binding also covers rows created by F5 while already narrow.
            self.footer
                .bind_property("orientation", &line, "orientation")
                .sync_create()
                .build();
            self.footer
                .bind_property("spacing", &line, "spacing")
                .sync_create()
                .build();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            content.set_margin_start(10);
            content.set_margin_end(10);
            content.set_margin_top(8);
            content.set_margin_bottom(8);
            let mark = gtk::CheckButton::builder()
                .focusable(false)
                .focus_on_click(false)
                .valign(gtk::Align::Center)
                .tooltip_text("Mark for batch copy (Insert)\nMove to another row and press Shift+F3 to mark the range")
                .build();
            mark.update_property(&[gtk::accessible::Property::Label(&format!(
                "Mark {}",
                item.value
            ))]);
            mark.connect_toggled({
                let results = Rc::downgrade(self);
                let generation = self.generation.get();
                move |button| {
                    if let Some(results) = results.upgrade() {
                        if results.generation.get() == generation {
                            results.mark_changed(index, button);
                        }
                    }
                }
            });
            content.append(&mark);
            content.append(&line);
            let value = gtk::Label::builder()
                .label(&*item.value)
                .xalign(0.0)
                .ellipsize(if item.kind == "Path" {
                    // Keep the diagnostic's trailing line and column visible.
                    gtk::pango::EllipsizeMode::Start
                } else {
                    gtk::pango::EllipsizeMode::Middle
                })
                .hexpand(true)
                .build();
            value.add_css_class("monospace");
            value.set_tooltip_text(Some(&item.value));
            let hint = gtk::Label::new(Some(&item.hint(index)));
            hint.set_xalign(0.0);
            hint.add_css_class("dim-label");
            hint.add_css_class("caption");
            line.append(&value);
            line.append(&hint);
            let row = gtk::ListBoxRow::builder()
                .child(&content)
                .focusable(false)
                .build();
            self.list.append(&row);
            rows.push(ResultRow {
                row,
                mark,
                hint,
                last_slot: Cell::new((index < 9).then_some(index)),
            });
        }
        *self.rows.borrow_mut() = rows;
        // A new snapshot must initialize the UI even if the filter shows
        // every row or the snapshot is unavailable.
        picker.filter(&query.text());
        *self.snapshot.borrow_mut() = picker;
        self.loading.set(false);
        self.display_at(0);
    }

    fn filter(self: &Rc<Self>, text: &str) {
        if self.loading.get() {
            return;
        }
        let left_review = self.return_row.take().is_some();
        let changed = self.snapshot.borrow_mut().filter(text);
        if changed || left_review {
            self.display_at(0);
            return;
        }
        // Marks and rows are unchanged. An edit still resets navigation,
        // but needs no new labels, button updates or deferred layout pass.
        let first = self.snapshot.borrow().results().next().map(|(id, _)| id);
        let rows = self.rows.borrow();
        self.list.select_row(first.map(|id| &rows[id].row));
        self.scroll.vadjustment().set_value(0.0);
    }

    fn toggle_review(self: &Rc<Self>) {
        if self.loading.get() || self.input.resume_preedit() {
            return;
        }
        let Some(query) = self.query.upgrade() else {
            return;
        };
        if let Some(row) = self.return_row.take() {
            self.snapshot.borrow_mut().filter(&query.text());
            self.display_at(row);
        } else {
            let snapshot = self.snapshot.borrow();
            if snapshot.marked_len() == 0 || snapshot.filter_error().is_some() {
                return;
            }
            let row = self.list.selected_row().map_or(0, |row| row.index());
            self.return_row.set(Some(row));
            let start = if snapshot.is_marked(row as usize) {
                row
            } else {
                0
            };
            drop(snapshot);
            self.snapshot.borrow_mut().filter_marked();
            self.display_at(start);
        }
        query.grab_focus_without_selecting();
    }

    fn display_at(self: &Rc<Self>, preferred: i32) {
        let rows = self.rows.borrow();
        let snapshot = self.snapshot.borrow();
        let mut selected = None;
        let mut visible = snapshot.results().enumerate().peekable();
        for (id, result) in rows.iter().enumerate() {
            let ResultRow {
                row,
                hint,
                last_slot,
                ..
            } = result;
            let show = visible.peek().is_some_and(|(_, (index, _))| *index == id);
            row.set_visible(show);
            if let Some((pos, (_, item))) = show.then(|| visible.next()).flatten() {
                // Only the first nine positions have numbered hints.
                // Hidden rows keep their last label until shown again.
                let slot = (pos < 9).then_some(pos);
                if last_slot.replace(slot) != slot {
                    hint.set_text(&item.hint(pos));
                }
                // After unmarking a row in review, prefer the next one.
                if selected.is_none_or(|index| index < preferred) {
                    selected = Some(id as i32);
                }
            }
        }
        self.list
            .select_row(selected.map(|index| &rows[index as usize].row));
        self.empty
            .set_text(if self.return_row.get().is_some() {
                "No marks left. Press F3 to return to your filter."
            } else if let Some(hint) = snapshot.filter_hint() {
                hint
            } else if rows.is_empty() && snapshot.is_limited() {
                "No copyable values. Hidden or incomplete lines are skipped. Try bringing the full line below the top row and reopening Quick Select."
            } else if rows.is_empty() {
                "No copyable values in this terminal snapshot"
            } else {
                "No matches. Try a shorter filter."
            });
        self.update_actions();
        if preferred == 0 {
            self.scroll.vadjustment().set_value(0.0);
        }
        self.reveal_after_layout();
    }

    fn update_batch_label(&self) {
        let compact = self.footer.orientation() == gtk::Orientation::Vertical;
        let marked = self.return_row.get().is_some() || self.snapshot.borrow().marked_len() != 0;
        let label = match (compact, marked) {
            (true, true) => "Marked",
            (true, false) => "All",
            (false, true) => "Copy marked",
            (false, false) => "Copy matches",
        };
        if self.all.label().as_deref() != Some(label) {
            self.all.set_label(label);
        }
    }

    fn update_actions(&self) {
        let snapshot = self.snapshot.borrow();
        let reviewing = self.return_row.get().is_some();
        if reviewing {
            let limited = if snapshot.is_limited() {
                " · Limited snapshot"
            } else {
                ""
            };
            self.status.set_text(&format!(
                "Showing {} marked · F3 to return{limited}",
                snapshot.len()
            ));
        } else {
            self.status.set_text(&snapshot.status());
        }
        let can_copy = snapshot.batch_len() != 0;
        let can_copy_args = snapshot.distinct_paths().next().is_some();
        let marked = snapshot.marked_len() != 0;
        if (!marked && self.clear.is_focus())
            || (!can_copy && (self.all.is_focus() || self.json.is_focus()))
            || (!can_copy_args && self.args.is_focus())
            || (snapshot.len() == 0 && (self.copy.is_focus() || self.mark_matches.is_focus()))
        {
            // A mark change can hide Clear or disable the focused action.
            // Keep a held confirmation from activating the entry.
            crate::enter_ownership::claim_pressed();
            if let Some(query) = self.query.upgrade() {
                query.grab_focus_without_selecting();
            }
        }
        self.copy.set_sensitive(snapshot.len() != 0);
        self.mark_menu.set_sensitive(
            reviewing
                || snapshot.len() != 0
                || (marked && snapshot.filter_error().is_none())
                || snapshot.can_undo_marks()
                || snapshot.can_redo_marks(),
        );
        self.all.set_sensitive(can_copy);
        self.json.set_sensitive(can_copy);
        self.args.set_sensitive(can_copy_args);
        self.clear.set_visible(marked);
        self.update_batch_label();
    }

    fn mark_changed(self: &Rc<Self>, index: usize, button: &gtk::CheckButton) {
        let marked = button.is_active();
        // Clearing or reverting a mark also emits toggled.
        if self.snapshot.borrow().is_marked(index) == marked {
            return;
        }
        if !self.input.resume_preedit() {
            self.snapshot.borrow_mut().set_marked(index, marked);
        }
        if self.snapshot.borrow().is_marked(index) != marked {
            button.set_active(!marked);
            return;
        }
        if self.return_row.get().is_some() {
            self.snapshot.borrow_mut().filter_marked();
            self.display_at(index as i32);
            return;
        }
        // The count can wrap and resize the viewport. Keep the clicked
        // row in view even if the old selection was scrolled off screen.
        self.list
            .select_row(self.list.row_at_index(index as i32).as_ref());
        self.update_actions();
        // A checkbox can select a different row without changing the
        // viewport size. Follow it even when the adjustment never emits
        // "changed" (for example after marking a range with Page Down).
        self.reveal_after_layout();
    }

    fn toggle_selected(&self) {
        if let Some(row) = self.list.selected_row().filter(|row| row.is_visible()) {
            if let Some(result) = self.rows.borrow().get(row.index() as usize) {
                result.mark.set_active(!result.mark.is_active());
            }
        }
    }

    fn range_target(&self) -> Option<usize> {
        self.list
            .selected_row()
            .filter(|row| row.is_visible())
            .map(|row| row.index() as usize)
    }

    fn mark_range(self: &Rc<Self>) {
        if let Some(target) = self.range_target() {
            self.update_marks(|snapshot| snapshot.mark_range(target));
        }
    }

    fn update_marks(self: &Rc<Self>, update: impl FnOnce(&mut QuickSelect) -> RowMask) {
        if self.input.resume_preedit() {
            return;
        }
        let changed = update(&mut self.snapshot.borrow_mut());
        if changed.len() == 0 {
            return;
        }
        // Update the model first. The toggled handlers can then ignore
        // programmatic changes. Undo may also affect hidden rows.
        {
            let snapshot = self.snapshot.borrow();
            let rows = self.rows.borrow();
            for index in changed {
                rows[index].mark.set_active(snapshot.is_marked(index));
            }
        }
        if self.return_row.get().is_some() {
            let row = self.list.selected_row().map_or(0, |row| row.index());
            self.snapshot.borrow_mut().filter_marked();
            self.display_at(row);
        } else {
            self.update_actions();
        }
    }
}

type MarkAction = fn(&Rc<Results>);

fn mark_action(key: Key, mods: ModifierType) -> Option<MarkAction> {
    let ctrl = ModifierType::CONTROL_MASK;
    let shift = ModifierType::SHIFT_MASK;
    Some(match key {
        Key::Insert if mods.is_empty() => |r| r.toggle_selected(),
        Key::F2 if mods.is_empty() => |r| r.update_marks(QuickSelect::mark_matches),
        Key::F2 if mods == ctrl => |r| r.update_marks(QuickSelect::unmark_matches),
        Key::F2 if mods == shift => |r| r.update_marks(QuickSelect::clear_marks),
        Key::F2 if mods == (ctrl | shift) => |r| r.update_marks(QuickSelect::invert_matches),
        Key::F3 if mods.is_empty() => Results::toggle_review,
        Key::F3 if mods == ctrl => |r| r.update_marks(QuickSelect::keep_visible_marks),
        Key::F3 if mods == shift => Results::mark_range,
        Key::F4 if mods.is_empty() => |r| r.update_marks(QuickSelect::undo_marks),
        Key::F4 if mods == shift => |r| r.update_marks(QuickSelect::redo_marks),
        _ => return None,
    })
}

#[derive(Clone, Copy, Default)]
enum MarkPress {
    #[default]
    Up,
    Held,
    Interrupted,
    OnRelease(MarkAction),
}

#[derive(Default)]
struct MarkKeys {
    keys: [Cell<MarkPress>; 5],
}

impl MarkKeys {
    fn key(&self, key: Key) -> Option<&Cell<MarkPress>> {
        let index = match key {
            Key::F2 => 0,
            Key::F3 => 1,
            Key::F4 => 2,
            Key::F5 => 3,
            Key::Insert => 4,
            _ => return None,
        };
        Some(&self.keys[index])
    }

    fn press(&self, key: Key) -> MarkPress {
        // Any repeat or intervening key cancels a tentative tap.
        for state in &self.keys {
            if matches!(state.get(), MarkPress::OnRelease(_)) {
                state.set(MarkPress::Held);
            }
        }
        self.key(key)
            .map_or(MarkPress::Up, |state| state.replace(MarkPress::Held))
    }

    fn activate(&self, key: Key, previous: MarkPress, action: MarkAction) -> Option<MarkAction> {
        // A release may have gone to a different window. Accept a clean
        // tap on release, but never replay a stream of repeats.
        match previous {
            MarkPress::Up => return Some(action),
            MarkPress::Interrupted => self.key(key)?.set(MarkPress::OnRelease(action)),
            _ => {}
        }
        None
    }

    fn blur(&self) {
        for state in &self.keys {
            if !matches!(state.get(), MarkPress::Up) {
                state.set(MarkPress::Interrupted);
            }
        }
    }

    fn release(&self, key: Key) -> Option<MarkAction> {
        match self.key(key)?.replace(MarkPress::Up) {
            MarkPress::OnRelease(action) => Some(action),
            _ => None,
        }
    }
}

// When the buttons reflow inside a floating sheet, Adwaita can briefly
// unmap the editor and leave focus on the sheet itself. Restore only that
// transfer, never a focus change to another control or a covering dialog.
fn preserve_query_focus(query: &gtk::Entry, dialog: &adw::Dialog) {
    let Some(editor) = query.delegate().and_downcast::<gtk::Text>() else {
        return;
    };
    let focused = Rc::new(Cell::new(false));
    editor.connect_unmap({
        let focused = focused.clone();
        move |text| focused.set(text.is_focus())
    });
    let dialog = dialog.downgrade();
    editor.connect_map(move |text| {
        if !focused.replace(false) || text.is_focus() {
            return;
        }
        let (Some(root), Some(dialog)) = (text.root(), dialog.upgrade()) else {
            return;
        };
        let current = root
            .downcast_ref::<adw::ApplicationWindow>()
            .and_then(|window| window.visible_dialog());
        if current.as_ref() == Some(&dialog)
            && root.focus().is_some_and(|focus| text.is_ancestor(&focus))
        {
            text.grab_focus_without_selecting();
        }
    });
}

pub(crate) fn present(
    window: &adw::ApplicationWindow,
    owner: &gtk::Widget,
    source: Source,
    bindings: Rc<RefCell<crate::keybindings::KeybindingMap>>,
) {
    if !owner.is_mapped() || owns_keyboard(window) {
        return;
    }
    let dialog = adw::Dialog::builder()
        .title("Quick Select")
        .width_request(250)
        .height_request(300)
        .content_width(640)
        .content_height(480)
        .build();
    crate::ui::reference_shell::style_workspace_dialog(&dialog);
    dialog.add_css_class("quick-select");
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_start(14);
    body.set_margin_end(14);
    body.set_margin_bottom(12);
    let query = gtk::Entry::builder()
        .placeholder_text("Filter, e.g. ext:rs line:7-20")
        // Keep one extra character so a clipped paste cannot be parsed
        // as a shorter, valid query.
        .max_length((MAX_QUERY_CHARS + 1) as i32)
        .build();
    query.update_property(&[gtk::accessible::Property::Label(
        "Filter Quick Select results",
    )]);
    query.set_icon_from_icon_name(
        gtk::EntryIconPosition::Primary,
        Some("system-search-symbolic"),
    );
    query.set_icon_tooltip_text(
        gtk::EntryIconPosition::Primary,
        Some("Combine filters, for example:\nsource:history type:path -dir:target\ndir:src/ui name:*.rs line:7-20 col:3\nparent:src for direct files, tree:src to include subdirectories\n-\"generated\" excludes values containing that text"),
    );
    query.set_icon_from_icon_name(
        gtk::EntryIconPosition::Secondary,
        Some("view-refresh-symbolic"),
    );
    query.set_icon_tooltip_text(
        gtk::EntryIconPosition::Secondary,
        Some("Refresh terminal snapshot (F5)"),
    );
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let empty = gtk::Label::builder()
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .margin_start(12)
        .margin_end(12)
        .margin_top(24)
        .margin_bottom(24)
        .build();
    empty.add_css_class("dim-label");
    list.set_placeholder(Some(&empty));
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let status = gtk::Label::builder()
        .hexpand(true)
        .xalign(0.0)
        .wrap(true)
        .build();
    status.add_css_class("dim-label");
    let json = gtk::Button::with_label("Copy JSON");
    json.set_tooltip_text(Some(
        "Copy visible marks, or all matches if unmarked, as JSON (Shift+Enter)",
    ));
    let all = gtk::Button::with_label("Copy matches");
    all.set_tooltip_text(Some(
        "Copy visible marks, or all matches if unmarked, one per line (Ctrl+Enter)",
    ));
    let args = gtk::Button::with_label("Copy args");
    let args_chord = jterm_core::keybindings::parse("Alt+A").expect("static chord");
    let args_shortcut = bindings.borrow().lookup(&args_chord).is_none();
    let shortcut_hint = if args_shortcut { " (Alt+A)" } else { "" };
    args.set_tooltip_text(Some(&format!(
        "Copy unique paths from visible marks, or all matches if unmarked, as POSIX shell arguments{shortcut_hint}. No command or -- is added."
    )));
    args.update_property(&[gtk::accessible::Property::Label("Copy shell arguments")]);
    let copy = gtk::Button::with_label("Copy");
    copy.add_css_class("suggested-action");
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    actions.set_hexpand(true);
    // Keep the same buttons and tab order when the compact layout stacks
    // the two pairs. Even the short labels can overflow a single row.
    let batch = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    batch.append(&json);
    batch.append(&all);
    let paths_and_copy = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    paths_and_copy.append(&args);
    paths_and_copy.append(&copy);
    actions.append(&batch);
    actions.append(&paths_and_copy);
    for (button, shortcut) in [
        (&json, "Shift+Enter"),
        (&all, "Control+Enter"),
        (&args, if args_shortcut { "Alt+A" } else { "" }),
        (&copy, "Enter"),
    ] {
        button.set_hexpand(true);
        button.set_valign(gtk::Align::Center);
        button.update_property(&[gtk::accessible::Property::KeyShortcuts(shortcut)]);
    }
    footer.append(&actions);
    let compact = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        540.0,
        adw::LengthUnit::Sp,
    ));
    compact.add_setter(
        &footer,
        "orientation",
        Some(&gtk::Orientation::Vertical.to_value()),
    );
    compact.add_setter(&footer, "spacing", Some(&3i32.to_value()));
    compact.add_setter(&json, "label", Some(&"JSON".to_value()));
    compact.add_setter(&args, "label", Some(&"Args".to_value()));
    let compact_title = gtk::Label::new(Some("Quick\nSelect"));
    compact_title.add_css_class("heading");
    compact_title.set_justify(gtk::Justification::Center);
    compact.add_setter(&header, "title-widget", Some(&compact_title.to_value()));
    compact.add_setter(
        &actions,
        "orientation",
        Some(&gtk::Orientation::Vertical.to_value()),
    );
    compact.add_setter(&actions, "spacing", Some(&3i32.to_value()));
    for pair in [&batch, &paths_and_copy] {
        compact.add_setter(pair, "homogeneous", Some(&true.to_value()));
    }
    for margin in ["margin-start", "margin-end"] {
        compact.add_setter(&body, margin, Some(&6i32.to_value()));
    }
    compact.add_setter(&body, "spacing", Some(&5i32.to_value()));
    compact.add_setter(&body, "margin-bottom", Some(&6i32.to_value()));
    let (status_row, keyboard) = shortcuts::status_row(
        &status,
        &query,
        &compact,
        &[
            ("↑ / ↓", "Navigate"),
            ("Page ↑ / ↓", "Move by visible page"),
            ("Ctrl+P / N", "Previous / next row"),
            ("Ctrl+Home / End", "First / last row"),
            ("Ctrl+F", "Edit filter"),
            ("Enter", "Copy selected"),
            ("Alt+1–9", "Copy by number"),
            ("Ctrl+Enter", "Copy marks or matches"),
            ("Shift+Enter", "Copy as JSON"),
            ("Ctrl+Shift+Enter", "Copy paths"),
            (
                if args_shortcut {
                    "Alt+A"
                } else {
                    "Args button"
                },
                "Copy shell arguments",
            ),
            ("Alt+N", "Copy file names"),
            ("Alt+D", "Copy directories"),
            ("F1", "Filter examples"),
            ("Insert", "Toggle mark"),
            ("F2", "Mark matches"),
            ("Ctrl+F2", "Unmark matches"),
            ("Shift+F2", "Clear all marks"),
            ("Ctrl+Shift+F2", "Invert visible marks"),
            ("F3", "Review marks or return"),
            ("Ctrl+F3", "Keep visible marks"),
            ("Shift+F3", "Mark range"),
            ("F4 / Shift+F4", "Undo or redo marks"),
            ("F5", "Refresh snapshot"),
            ("Ctrl+F1", "Keyboard shortcuts"),
            ("Esc", "Close"),
        ],
    );
    dialog.add_breakpoint(compact);
    body.append(&query);
    body.append(&status_row);
    body.append(&scroll);
    body.append(&footer);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    // Candidate selection belongs to the IME. In particular, arrows and
    // Escape must reach GtkText before the dialog navigates or dismisses.
    let find_input = crate::find_input::FindInput::default();
    find_input.bind(&query);
    let restore_query = crate::find_input::preserve_query_selection(&query);
    preserve_query_focus(&query, &dialog);
    let filters = filters::menu(&query, &find_input);
    header.pack_start(&filters);
    let mark_matches = gtk::Button::builder()
        .icon_name("edit-select-all-symbolic")
        .tooltip_text("Mark all matches (F2)\nInvert marks for current matches (Ctrl+Shift+F2)")
        .focus_on_click(false)
        .build();
    mark_matches.update_property(&[gtk::accessible::Property::Label("Mark all matches")]);
    let clear = gtk::Button::builder()
        .icon_name("edit-clear-symbolic")
        .tooltip_text(
            "Clear all marks, including hidden results (Shift+F2)\nUnmark only current matches (Ctrl+F2)\nKeep only visible marks (Ctrl+F3)",
        )
        .focus_on_click(false)
        .build();
    clear.update_property(&[gtk::accessible::Property::Label("Clear all marks")]);
    header.pack_start(&clear);
    let snapshot = Rc::new(RefCell::new(QuickSelect::new()));
    let mark_menu = gtk::MenuButton::new();
    let results = Rc::new(Results {
        snapshot: snapshot.clone(),
        input: find_input.clone(),
        query: query.downgrade(),
        rows: RefCell::default(),
        generation: Cell::new(0),
        loading: Cell::new(false),
        reveal_ticks: Cell::new(0),
        footer,
        list: list.clone(),
        scroll: scroll.clone(),
        empty,
        status,
        copy: copy.clone(),
        all: all.clone(),
        json: json.clone(),
        args: args.clone(),
        clear: clear.clone(),
        mark_matches: mark_matches.clone(),
        mark_menu: mark_menu.clone(),
        return_row: Cell::new(None),
    });
    let mark_group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    mark_group.add_css_class("linked");
    mark_group.append(&mark_matches);
    mark_group.append(&mark_menu);
    copy.bind_property("sensitive", &mark_matches, "sensitive")
        .sync_create()
        .build();
    header.pack_end(&mark_group);
    mark_matches.connect_clicked({
        let results = Rc::downgrade(&results);
        move |_| {
            if let Some(results) = results.upgrade() {
                results.update_marks(QuickSelect::mark_matches);
            }
        }
    });
    clear.connect_clicked({
        let results = Rc::downgrade(&results);
        move |_| {
            if let Some(results) = results.upgrade() {
                results.update_marks(QuickSelect::clear_marks);
            }
        }
    });
    results.footer.connect_orientation_notify({
        let results = Rc::downgrade(&results);
        move |_| {
            if let Some(results) = results.upgrade() {
                results.update_batch_label();
            }
        }
    });
    scroll.vadjustment().connect_changed({
        let results = Rc::downgrade(&results);
        move |_| {
            if let Some(results) = results.upgrade() {
                results.reveal_after_layout();
            }
        }
    });
    let Source { initial, reload } = source;
    results.load(&query, Some(initial));
    // Replacing an entry can emit "changed" for the deletion and then for
    // the insertion. Text notification delivers the final value synchronously
    // without briefly restoring every row and hidden copy target.
    query.connect_text_notify({
        let results = results.clone();
        move |entry| results.filter(&entry.text())
    });

    let closing = Rc::new(Cell::new(false));
    let finish = {
        let closing = closing.clone();
        let find_input = find_input.clone();
        let dialog = dialog.downgrade();
        let owner = owner.downgrade();
        Rc::new(move |text: Option<String>| {
            let (Some(dialog), Some(owner), Some(text)) = (dialog.upgrade(), owner.upgrade(), text)
            else {
                return;
            };
            if !closing.get()
                && dialog.is_mapped()
                && owner_is_current(&owner, &dialog)
                && !find_input.resume_preedit()
            {
                owner.clipboard().set_text(&text);
                crate::enter_ownership::claim_pressed();
                close_picker(&dialog, &closing);
            }
        })
    };
    let copy_files = |project: fn(&QuickSelect) -> Option<String>| {
        let input = find_input.clone();
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        move || {
            if !input.resume_preedit() {
                let text = project(&snapshot.borrow());
                finish(text);
            }
        }
    };
    let copy_paths = copy_files(QuickSelect::copy_paths);
    let copy_args = copy_files(QuickSelect::copy_args);
    let copy_names = copy_files(QuickSelect::copy_file_names);
    let copy_directories = copy_files(QuickSelect::copy_directories);
    filters::install_mark_menu(
        &query,
        &results,
        copy_paths.clone(),
        copy_directories.clone(),
        copy_names.clone(),
    );
    list.connect_row_activated({
        let snapshot = snapshot.clone();
        let finish = finish.clone();
        move |list, row| {
            let index = row.index();
            if index >= 0 && list.row_at_index(index).as_ref() == Some(row) {
                let text = snapshot.borrow().copy_row(index as usize);
                finish(text);
            }
        }
    });
    let selected = {
        let list = list.clone();
        move || {
            if let Some(row) = list.selected_row() {
                row.emit_activate();
            }
        }
    };
    let refresh = {
        let results = results.clone();
        let find_input = find_input.clone();
        let owner = owner.downgrade();
        Rc::new(move |entry: &gtk::Entry| {
            if owner
                .upgrade()
                .is_some_and(|owner| owner_is_current(&owner, entry))
                && !find_input.resume_preedit()
            {
                results.load(entry, reload());
                entry.grab_focus_without_selecting();
            }
        })
    };
    query.connect_icon_release({
        let refresh = refresh.clone();
        move |entry, icon| {
            if icon == gtk::EntryIconPosition::Secondary {
                refresh(entry);
            }
        }
    });
    query.connect_activate({
        let selected = selected.clone();
        let find_input = find_input.clone();
        move |_| {
            if !find_input.composing() {
                selected();
            }
        }
    });
    copy.connect_clicked(move |_| selected());
    json.connect_clicked({
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        move |_| {
            let text = snapshot.borrow().copy_json();
            finish(text);
        }
    });
    all.connect_clicked({
        let finish = finish.clone();
        let snapshot = snapshot.clone();
        move |_| {
            let text = snapshot.borrow().copy_all();
            finish(text);
        }
    });
    let args_click = copy_args.clone();
    args.connect_clicked(move |_| args_click());
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    // Modal key events can bypass the application window's capture path.
    // Track the physical press here too, across both focus transitions:
    // either menu to entry and Quick Select back to the originating PTY.
    crate::enter_ownership::install_controller(&keys);
    let weak_dialog = dialog.downgrade();
    let weak_query = query.downgrade();
    let weak_filters = filters.downgrade();
    let weak_mark_menu = mark_menu.downgrade();
    // Releasing a modifier while holding a shortcut must not change the action.
    let held = Rc::new(MarkKeys::default());
    let on_blur = window.connect_is_active_notify({
        let held = held.clone();
        move |window| {
            if !window.is_active() {
                held.blur();
            }
        }
    });
    keys.connect_key_released({
        let held = held.clone();
        let results = Rc::downgrade(&results);
        let owner = owner.downgrade();
        let closing = closing.clone();
        move |controller, key, _, _| {
            let Some(action) = held.release(key) else {
                return;
            };
            if closing.get()
                || controller
                    .current_event()
                    .is_none_or(|event| event.event_type() != gtk::gdk::EventType::KeyRelease)
            {
                return;
            }
            if let (Some(results), Some(owner)) = (results.upgrade(), owner.upgrade()) {
                if !results.input.composing() && owner_is_current(&owner, &results.list) {
                    action(&results);
                }
            }
        }
    });
    // A menu can take focus between a shortcut's press and release.
    // Observe both sides without handling the popover's keys here.
    for popup in [&filters, &mark_menu, &keyboard]
        .into_iter()
        .filter_map(|menu| menu.popover())
    {
        let menu_keys = gtk::EventControllerKey::new();
        menu_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        menu_keys.connect_key_released({
            let held = held.clone();
            move |_, key, _, _| {
                held.release(key);
            }
        });
        let held = held.clone();
        menu_keys.connect_key_pressed(move |_, key, _, _| {
            held.press(key);
            false.into()
        });
        popup.add_controller(menu_keys);
    }
    let weak_keyboard = keyboard.downgrade();
    let key_closing = closing.clone();
    keys.connect_key_pressed(move |controller, key, code, state| {
        if let Some(restore) = &restore_query {
            restore(controller);
        }
        if key_closing.get() {
            return true.into();
        }
        let previous = held.press(key);
        if find_input.composing() {
            return false.into();
        }
        let Some(dialog) = weak_dialog.upgrade() else {
            return false.into();
        };
        let mods = state & gtk::accelerator_get_default_mod_mask();
        // Bindings can be reloaded while the dialog is open.
        if mods == ModifierType::ALT_MASK
            && matches!(key, Key::a | Key::A)
            && !bindings
                .try_borrow()
                .is_ok_and(|map| map.lookup(&args_chord).is_none())
        {
            return false.into();
        }

        for menu in [
            weak_filters.upgrade(),
            weak_mark_menu.upgrade(),
            weak_keyboard.upgrade(),
        ]
        .into_iter()
        .flatten()
        {
            if menu.is_active() {
                // Let the popover handle navigation and activation locally.
                if key == Key::Escape {
                    menu.popdown();
                    return true.into();
                }
                return false.into();
            }
        }
        if key == Key::F1 && mods == ModifierType::CONTROL_MASK {
            if let Some(menu) = weak_keyboard.upgrade() {
                if !find_input.resume_preedit() {
                    menu.popup();
                }
                return true.into();
            }
        }
        if key == Key::F1 && mods.is_empty() {
            if let Some(menu) = weak_filters.upgrade() {
                if !find_input.resume_preedit() {
                    menu.popup();
                }
                return true.into();
            }
        }
        if matches!(key, Key::f | Key::F) && mods == ModifierType::CONTROL_MASK {
            if let Some(entry) = weak_query.upgrade() {
                if !find_input.resume_preedit() && entry.grab_focus_without_selecting() {
                    entry.select_region(0, -1);
                }
            }
            return true.into();
        }
        if let Some(action) = mark_action(key, mods) {
            if let Some(run) = held.activate(key, previous, action) {
                run(&results);
            }
        } else if key == Key::F5 && mods.is_empty() {
            // Refresh discards all marks. Require an observed release before
            // rearming it, even when focus moved away during the press.
            if matches!(previous, MarkPress::Up) {
                if let Some(query) = weak_query.upgrade() {
                    refresh(&query);
                }
            }
        } else if key == Key::Escape {
            close_picker(&dialog, &key_closing);
        } else if mods == ModifierType::ALT_MASK && matches!(key, Key::a | Key::A) {
            crate::enter_ownership::claim_shortcut(code);
            copy_args();
        } else if mods == ModifierType::ALT_MASK && matches!(key, Key::d | Key::D) {
            crate::enter_ownership::claim_shortcut(code);
            copy_directories();
        } else if mods == ModifierType::ALT_MASK && matches!(key, Key::n | Key::N) {
            crate::enter_ownership::claim_shortcut(code);
            copy_names();
        } else if mods == ModifierType::ALT_MASK {
            let Some(number) = key
                .to_unicode()
                .and_then(|c| c.to_digit(10))
                .filter(|n| *n != 0)
            else {
                return false.into();
            };
            crate::enter_ownership::claim_shortcut(code);
            let text = snapshot.borrow().copy_at(number as usize - 1);
            finish(text);
        } else if matches!(key, Key::Return | Key::KP_Enter)
            && !mods.is_empty()
            && (ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK).contains(mods)
        {
            // Even a blocked batch owns the press. With all marks hidden,
            // a repeat after lifting Ctrl or Shift could copy an unrelated row.
            crate::enter_ownership::claim_pressed();
            if mods == ModifierType::CONTROL_MASK {
                let text = snapshot.borrow().copy_all();
                finish(text);
            } else if mods == ModifierType::SHIFT_MASK {
                let text = snapshot.borrow().copy_json();
                finish(text);
            } else {
                copy_paths();
            }
        } else {
            let navigation = match key {
                Key::Down | Key::KP_Down if mods.is_empty() => ListMove::Down,
                Key::Up | Key::KP_Up if mods.is_empty() => ListMove::Up,
                Key::n | Key::N if mods == ModifierType::CONTROL_MASK => ListMove::Down,
                Key::p | Key::P if mods == ModifierType::CONTROL_MASK => ListMove::Up,
                Key::Page_Down | Key::KP_Page_Down if mods.is_empty() => ListMove::PageDown,
                Key::Page_Up | Key::KP_Page_Up if mods.is_empty() => ListMove::PageUp,
                Key::Home | Key::KP_Home if mods == ModifierType::CONTROL_MASK => ListMove::First,
                Key::End | Key::KP_End if mods == ModifierType::CONTROL_MASK => ListMove::Last,
                _ => return false.into(),
            };
            let snapshot = snapshot.borrow();
            let current = list.selected_row().map(|row| row.index() as usize);
            let pos = snapshot
                .results()
                .position(|(id, _)| Some(id) == current)
                .unwrap_or(0);
            let next = navigation.target(
                snapshot.len(),
                pos,
                || {
                    if results.reveal_ticks.get() == 0 {
                        results.scroll.vadjustment().page_size()
                    } else {
                        0.
                    }
                },
                |i| {
                    let (id, _) = snapshot.results().nth(i)?;
                    let r = list.row_at_index(id as i32)?.compute_bounds(&list)?;
                    Some((f64::from(r.y()), f64::from(r.height())))
                },
            );
            if let Some((id, _)) = snapshot.results().nth(next) {
                if let Some(row) = list.row_at_index(id as i32) {
                    list.select_row(Some(&row));
                    if results.reveal_ticks.get() == 0 {
                        results.reveal_selected();
                    }
                }
            };
        }
        true.into()
    });
    // The dialog receives input before Adwaita maps the filter. Forward
    // unhandled keys to its native editor and IM context during that gap.
    let forward = {
        let query = query.downgrade();
        move |controller: &gtk::EventControllerKey| {
            query
                .upgrade()
                .is_some_and(|entry| crate::ui::forward_opening_key(controller, &entry))
        }
    };
    let opening = crate::find_input::OpeningQuery::new(&query);
    let release = forward.clone();
    keys.connect_key_pressed(move |controller, _, _, _| {
        opening.opening_query_key(|| forward(controller)).into()
    });
    keys.connect_key_released(move |controller, _, _, _| {
        release(controller);
    });
    dialog.add_controller(keys);
    let on_hide = owner.connect_unmap({
        let closing = closing.clone();
        let dialog = dialog.downgrade();
        move |owner| {
            // A large resize can briefly unmap the terminal while GtkPaned
            // collapses its sidebars. Closing here would tear down the sheet
            // during Adwaita's own layout transition. On idle the same pane
            // may already be back. An actual close, hide or move still wins.
            let dialog = dialog.clone();
            let closing = closing.clone();
            let owner = owner.downgrade();
            gtk::glib::idle_add_local_once(move || {
                let Some(dialog) = dialog.upgrade() else {
                    return;
                };
                if !owner
                    .upgrade()
                    .is_some_and(|pane| owner_is_current(&pane, &dialog))
                {
                    close_picker(&dialog, &closing);
                }
            });
        }
    });
    let on_blur = RefCell::new(Some(on_blur));
    let weak_window = window.downgrade();
    let on_hide = RefCell::new(Some(on_hide));
    let weak = owner.downgrade();
    dialog.connect_closed(move |_| {
        closing.set(true);
        if let (Some(window), Some(id)) = (weak_window.upgrade(), on_blur.take()) {
            window.disconnect(id);
        }
        if let (Some(owner), Some(id)) = (weak.upgrade(), on_hide.take()) {
            owner.disconnect(id);
        }
    });
    dialog.set_focus(Some(&query));
    dialog.present(Some(window));
    query.grab_focus();
}

#[cfg(all(test, forge_shared_terminal, target_os = "linux"))]
#[test]
fn alternate_wraps_require_identical_painted_text_and_geometry() {
    use jterm_engine::terminal::Terminal;
    let mut terminal = Terminal::new(2, 8).unwrap();
    terminal.feed(b"./abcde-fgh").unwrap();
    let painted = "./abcde-\nfgh     ";
    let primary = terminal.frame().unwrap();
    assert!(!Alternate::matches(&primary, painted));
    terminal.feed(b"\x1b[?1049h\x1b[H./abcde-fgh").unwrap();
    let frame = terminal.frame().unwrap();
    assert!(Alternate::matches(&frame, painted));
    assert!(!Alternate::matches(&frame, "./abcde-\nfgi     "));
    assert!(!Alternate::matches(&frame, "./abcd\ne-fgh     "));
    assert!(!Alternate::matches(&frame, "./abcde-\nfgh     \n"));
    let mut snapshot = QuickSelect::new();
    snapshot.scan_cell_frame(&frame, false);
    assert_eq!(snapshot.copy_all().as_deref(), Some("./abcde-fgh"));
    terminal.feed(b"\x1b[2;1H\x1b[8mfgh").unwrap();
    let mut concealed = QuickSelect::new();
    concealed.scan_cell_frame(&terminal.frame().unwrap(), false);
    assert_eq!(concealed.copy_all(), None);
}

#[cfg(test)]
#[path = "quick_select_dialog_tests.rs"]
mod interaction_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/common/quick_select_benchmark.rs"]
mod benchmark;
