//! Highlight byte ranges from completed-document Find and cross-block jumps.
use gtk::{glib, prelude::*};
use gtk4 as gtk;
use std::{
    cell::Cell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

const TAG: &str = "block-document-find";
const SLICE: Duration = Duration::from_millis(4);
const MAX_PER_SLICE: usize = 256;

// Both scanners emit disjoint ranges in order. Visit each UTF-8 prefix
// once, preserving the byte-to-character mapping across lines and CRLF.
fn character_ranges(text: &str, ranges: Vec<Range<usize>>) -> Vec<Range<i32>> {
    let (mut byte, mut character) = (0, 0);
    ranges
        .into_iter()
        .filter_map(|range| {
            let start = character + text.get(byte..range.start)?.chars().count() as i32;
            let end = start + text.get(range.clone())?.chars().count() as i32;
            (byte, character) = (range.end, end);
            (end > start).then_some(start..end)
        })
        .collect()
}

// Keep one range per navigable hit. Only coalesce adjacent spans for GTK
// painting, where a solid tag is much cheaper on long runs of dense matches.
fn paint_ranges(hits: &[Range<i32>]) -> Vec<Range<i32>> {
    let mut spans: Vec<Range<i32>> = Vec::new();
    for hit in hits {
        if let Some(last) = spans.last_mut().filter(|last| last.end == hit.start) {
            last.end = hit.end;
        } else {
            spans.push(hit.clone());
        }
    }
    spans
}

/// Exact GTK offsets for one completed document in the current Find pass.
/// The pane-wide match cap applies before indexing. No text survives the pass
/// setup, and buffer changes invalidate even a same-length replacement.
pub(super) struct DocumentMatches {
    view: gtk::TextView,
    buffer: gtk::TextBuffer,
    changed: Rc<Cell<bool>>,
    handler: Option<glib::SignalHandlerId>,
    hits: Box<[Range<i32>]>,
}

impl DocumentMatches {
    pub(super) fn install(
        view: &gtk::TextView,
        scanned: &str,
        ranges: Vec<Range<usize>>,
    ) -> Option<Self> {
        clear(view);
        let buffer = view.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        if text.as_str() != scanned {
            return None;
        }
        let count = ranges.len();
        let hits = character_ranges(scanned, ranges);
        // Never drop an invalid range and silently renumber later matches.
        if hits.len() != count || hits.is_empty() {
            return None;
        }
        let changed = Rc::new(Cell::new(false));
        let cancelled = changed.clone();
        let handler = Some(buffer.connect_changed(move |_| cancelled.set(true)));
        let index = Self {
            view: view.clone(),
            buffer,
            changed,
            handler,
            hits: hits.into_boxed_slice(),
        };
        paint_characters(view, paint_ranges(&index.hits));
        Some(index)
    }

    pub(super) fn is_current(&self) -> bool {
        !self.changed.get() && self.view.buffer() == self.buffer
    }

    pub(super) fn clear(&self) {
        if let Some(tag) = self.buffer.tag_table().lookup(TAG) {
            remove(&self.buffer, &tag);
        }
        if self.is_current() {
            self.buffer.place_cursor(&self.buffer.start_iter());
        }
    }

    pub(super) fn select(&self, view: &gtk::TextView, occurrence: usize) -> bool {
        let Some(range) = self.hits.get(occurrence) else {
            return false;
        };
        if view != &self.view || !self.is_current() {
            return false;
        }
        // Match jterm_gtk_view's finished-text selection contract, including
        // X11 PRIMARY isolation, insertion at the end and inner scrolling.
        let primary = view.is_realized().then(|| view.primary_clipboard());
        if let Some(clipboard) = &primary {
            self.buffer.remove_selection_clipboard(clipboard);
        }
        if self.is_current() {
            let start = self.buffer.iter_at_offset(range.start);
            let end = self.buffer.iter_at_offset(range.end);
            self.buffer.select_range(&end, &start);
        }
        if let Some(clipboard) = &primary {
            self.buffer.add_selection_clipboard(clipboard);
        }
        // Selection notifications can change or replace the text synchronously.
        if !self.is_current() {
            return false;
        }
        if view
            .vadjustment()
            .is_some_and(|adj| adj.upper() - adj.lower() > adj.page_size())
        {
            let mut start = self.buffer.iter_at_offset(range.start);
            view.scroll_to_iter(&mut start, 0.05, false, 0.0, 0.0);
        }
        self.is_current()
    }
}

impl Drop for DocumentMatches {
    fn drop(&mut self) {
        if let Some(id) = self.handler.take() {
            self.buffer.disconnect(id);
        }
    }
}

// Removing thousands of tag boundaries from one long line in a single GTK
// operation repeatedly walks the same fragments. Clear from the front in
// small groups, skipping unmarked text and keeping long solid spans whole.
fn remove(buffer: &gtk::TextBuffer, tag: &gtk::TextTag) {
    let mut cursor = buffer.start_iter();
    while !cursor.is_end() && (cursor.has_tag(tag) || cursor.forward_to_tag_toggle(Some(tag))) {
        let start = cursor;
        cursor.forward_to_tag_toggle(Some(tag));
        cursor.forward_chars(256);
        buffer.remove_tag(tag, &start, &cursor);
    }
    // Retire the identity checked by any pending slices.
    buffer.tag_table().remove(tag);
}

pub(super) fn clear(view: &gtk::TextView) {
    let buffer = view.buffer();
    if let Some(tag) = buffer.tag_table().lookup(TAG) {
        remove(&buffer, &tag);
    }
}

pub(super) fn paint(view: &gtk::TextView, ranges: Vec<Range<usize>>) {
    clear(view);
    let buffer = view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    paint_characters(view, character_ranges(&text, ranges));
}

fn paint_characters(view: &gtk::TextView, mut spans: Vec<Range<i32>>) {
    let buffer = view.buffer();
    if spans.is_empty() {
        return;
    }

    // A fresh, highest-priority tag has the finished-text Find colors and
    // doubles as the identity of this pass. Other document tags stay intact.
    let tag = gtk::TextTag::builder()
        .name(TAG)
        .background("#82511d")
        .foreground("#ffffff")
        .build();
    if !buffer.tag_table().add(&tag) {
        return;
    }

    let changed = Rc::new(Cell::new(false));
    let cancelled = changed.clone();
    let mut handler = Some(buffer.connect_changed(move |_| cancelled.set(true)));
    let weak_buffer = buffer.downgrade();
    let weak_view = view.downgrade();
    let mut paint_slice = move || {
        let Some(buffer) = weak_buffer.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let table = buffer.tag_table();
        let start = Instant::now();
        for applied in 1..=MAX_PER_SLICE {
            if table.lookup(TAG).as_ref() != Some(&tag) {
                break;
            }
            if changed.get()
                || weak_view
                    .upgrade()
                    .is_none_or(|view| view.buffer() != buffer)
            {
                remove(&buffer, &tag);
                break;
            }
            // Insert from the end. Seeking a later hit on a long line would
            // otherwise traverse every tag boundary already added before it.
            let Some(range) = spans.pop() else { break };
            buffer.apply_tag(
                &tag,
                &buffer.iter_at_offset(range.start),
                &buffer.iter_at_offset(range.end),
            );
            if !spans.is_empty() && (applied == MAX_PER_SLICE || start.elapsed() >= SLICE) {
                return glib::ControlFlow::Continue;
            }
        }
        if let Some(id) = handler.take() {
            buffer.disconnect(id);
        }
        glib::ControlFlow::Break
    };
    if paint_slice().is_continue() {
        glib::idle_add_local(paint_slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_ranges_follow_scalar_offsets_after_unicode_and_line_breaks() {
        let text = "🙂e\u{301}错 \r\n界错\n错 ";
        let hits = text
            .match_indices('错')
            .map(|(i, c)| i..i + c.len())
            .collect();
        assert_eq!(character_ranges(text, hits), vec![3..4, 8..9, 10..11]);
    }

    #[test]
    fn adjacent_unicode_matches_keep_individual_navigation_and_coalesce_only_for_paint() {
        let spans = character_ranges("a界🙂 界界", vec![1..4, 4..8, 9..12, 12..15]);
        assert_eq!(spans, [1..2, 2..3, 4..5, 5..6]);
        assert_eq!(paint_ranges(&spans), [1..3, 4..6]);

        let dense = character_ranges(
            &"界".repeat(10_000),
            (0..10_000).map(|i| i * 3..i * 3 + 3).collect(),
        );
        assert_eq!(dense.len(), 10_000);
        assert_eq!(dense[9_999], 9_999..10_000);
        let painted = paint_ranges(&dense);
        assert_eq!(painted.len(), 1);
        assert_eq!(painted[0], 0..10_000);
    }

    #[test]
    fn invalid_or_empty_ranges_do_not_shift_later_highlights() {
        assert_eq!(
            character_ranges("甲 x 乙", vec![0..1, 1..3, 0..0, 0..3, 7..20, 4..5, 6..9]),
            vec![0..1, 2..3, 4..5]
        );
        assert!(character_ranges("", vec![]).is_empty());
    }
}
