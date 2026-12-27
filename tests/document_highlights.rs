//! Run GTK checks with xvfb-run -a cargo test --test document_highlights -- --ignored --skip search_benchmark.
//! Run make benchmark-search separately to isolate the peak RSS measurement.
use jterm_gtk_view::document_find as document_highlights;
#[path = "common/search_benchmark.rs"]
mod search_benchmark;
use document_highlights::{clear, paint, DocumentCursor, DocumentMatches};
use gtk::prelude::*;
use gtk4 as gtk;

fn drain() {
    let context = gtk::glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

#[gtk::test]
#[ignore = "requires a private GTK display"]
fn interrupted_paint_never_overwrites_a_new_query_or_replacement_document() {
    let view = gtk::TextView::new();
    let buffer = view.buffer();
    let text = "🙂错 错\r\n".repeat(400);
    let hits = || {
        text.match_indices('错')
            .map(|(i, c)| i..i + c.len())
            .collect()
    };
    buffer.set_text(&text);
    let style = gtk::TextTag::builder().foreground("blue").build();
    buffer.tag_table().add(&style);
    buffer.apply_tag(&style, &buffer.start_iter(), &buffer.end_iter());
    buffer.select_range(&buffer.iter_at_offset(1), &buffer.iter_at_offset(2));
    let tag = || buffer.tag_table().lookup("block-document-find");

    paint(&view, hits());
    let first = tag().unwrap();
    assert!(
        !buffer.iter_at_offset(1).has_tag(&first),
        "first slice must yield"
    );
    assert!(buffer
        .iter_at_offset(buffer.char_count() - 3)
        .has_tag(&first));
    drain();
    assert!(first.priority() > style.priority());
    assert_eq!(
        first.background_rgba(),
        gtk::gdk::RGBA::parse("#82511d").ok()
    );
    assert_eq!(
        first.foreground_rgba(),
        gtk::gdk::RGBA::parse("#ffffff").ok()
    );
    for (i, ch) in text.chars().enumerate() {
        assert_eq!(buffer.iter_at_offset(i as i32).has_tag(&first), ch == '错');
    }

    paint(&view, hits());
    paint(&view, std::iter::once(0..4).collect());
    drain();
    let newer = tag().unwrap();
    assert!(buffer.start_iter().has_tag(&newer));
    assert!(!buffer.iter_at_offset(1).has_tag(&newer));
    assert!(!buffer
        .iter_at_offset(buffer.char_count() - 3)
        .has_tag(&newer));
    paint(&view, hits());
    clear(&view);
    clear(&view);
    drain();
    assert!(tag().is_none());
    assert!(buffer.start_iter().has_tag(&style));
    for i in 0..buffer.char_count() {
        assert_eq!(
            buffer.iter_at_offset(i).tags().as_slice(),
            std::slice::from_ref(&style)
        );
    }
    let (a, b) = buffer.selection_bounds().unwrap();
    assert_eq!((a.offset(), b.offset()), (1, 2));
    assert_eq!(buffer.tag_table().size(), 1);

    paint(&view, hits());
    buffer.set_text(&text.replace('错', "新"));
    drain();
    assert!(tag().is_none());
    paint(&view, hits());
    view.set_buffer(Some(&gtk::TextBuffer::default()));
    drain();
    assert!(tag().is_none());

    let weak = view.downgrade();
    view.set_buffer(Some(&buffer));
    paint(&view, hits());
    drop(view);
    drain();
    assert!(weak.upgrade().is_none());
    assert!(tag().is_none());
}

#[gtk::test]
#[ignore = "requires a private GTK display"]
fn indexed_selection_tracks_the_scanned_buffer() {
    let view = gtk::TextView::new();
    let scroll = gtk::ScrolledWindow::builder().child(&view).build();
    let window = gtk::Window::builder()
        .default_width(320)
        .default_height(240)
        .child(&scroll)
        .build();
    let buffer = view.buffer();
    let text = "a界🙂 界界\r\n".repeat(400);
    let hits = || {
        text.match_indices(['界', '🙂'])
            .map(|(i, c)| i..i + c.len())
            .collect()
    };
    buffer.set_text(&text);
    window.present();
    drain();
    assert!(view.is_realized());
    let primary = view.primary_clipboard();
    primary.set_text("keep primary");
    let original = primary.content();
    assert!(original.is_some());

    // A stale scan, malformed UTF-8 offset or zero-width range cannot lead
    // to a partially indexed document with shifted navigation ordinals.
    assert!(DocumentMatches::install(&view, "different", hits()).is_none());
    assert!(DocumentMatches::install(&view, &text, vec![1..4, 4..6, 9..12]).is_none());
    assert!(DocumentMatches::install(&view, &text, vec![1..4, 4..4, 9..12]).is_none());
    let cursor = DocumentCursor::default();
    let index = DocumentMatches::install(&view, &text, hits()).unwrap();
    for (ordinal, start) in [(0, 1), (1, 2), (1599, 399 * 8 + 5), (2, 4), (0, 1)] {
        assert!(index.select(&view, ordinal, &cursor));
        let (a, b) = buffer.selection_bounds().unwrap();
        assert_eq!((a.offset(), b.offset()), (start, start + 1));
        assert_eq!(buffer.cursor_position(), start + 1);
        assert_eq!(primary.content(), original);
    }
    assert!(!index.select(&view, 1600, &cursor));
    drain();
    assert!(
        index.select(&view, 1, &cursor),
        "applying tags must preserve offsets"
    );

    // Navigate to the bottom from the first row. The inner scroller must
    // expose the selected match without a second scroll from the caller.
    assert!(index.select(&view, 1599, &cursor));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let (start, _) = buffer.selection_bounds().unwrap();
    while view
        .visible_rect()
        .intersect(&view.iter_location(&start))
        .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "selected row stayed offscreen"
        );
        drain();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    buffer.set_text(&text.replace('界', "新"));
    assert!(!index.select(&view, 1, &cursor));
    assert!(!buffer.has_selection());
    buffer.set_text(&text);
    assert!(
        !index.select(&view, 1, &cursor),
        "an old index must stay retired"
    );
    let index = DocumentMatches::install(&view, &text, hits()).unwrap();
    let replacement = gtk::TextBuffer::default();
    replacement.set_text(&text);
    view.set_buffer(Some(&replacement));
    assert!(!index.select(&view, 2, &cursor));
    assert!(!replacement.has_selection());
    replacement.select_range(&replacement.start_iter(), &replacement.end_iter());
    index.clear();
    assert!(
        replacement.has_selection(),
        "cleanup cannot touch replacement text"
    );
    drain();
    window.close();
}
