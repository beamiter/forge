use gtk4::prelude::*;
#[cfg(test)]
use std::cell::RefCell;
use std::rc::Rc;
use unicode_width::UnicodeWidthStr;
use vte4::{Format, Terminal, TerminalExt};

use jterm_core::link::{
    detect_delimited_references, detect_explicit_file_references_with_wrapping, DelimitedReference,
};

const CONTEXT_ROWS: i64 = 7;

fn rows(terminal: &Terminal, first: i64, last: i64) -> Vec<String> {
    (first..=last)
        .map(|row| {
            terminal
                .text_range_format(Format::Text, row, 0, row, terminal.column_count())
                .0
                .map_or_else(String::new, |text| text.to_string())
        })
        .collect()
}

fn soft_wraps_at(terminal: &Terminal, first: i64, selected: usize, rows: &[&str]) -> Vec<bool> {
    let mut soft_wraps = vec![false; rows.len()];
    let columns = terminal.column_count();
    let joins = |index: usize| {
        let left = rows[index];
        let right = rows[index + 1];
        if left.is_empty() || right.is_empty() {
            return false;
        }
        let row = first + index as i64;
        // VTE omits a line feed in a pair range only at an actual soft wrap.
        // Require exact bytes so spacing or a synthetic margin cannot alter the path.
        terminal
            .text_range_format(Format::Text, row, 0, row + 1, columns)
            .0
            .is_some_and(|pair| pair.strip_prefix(left) == Some(right))
    };
    for index in (0..selected).rev() {
        if !joins(index) {
            break;
        }
        soft_wraps[index] = true;
    }
    for index in selected..rows.len().saturating_sub(1) {
        if !joins(index) {
            break;
        }
        soft_wraps[index] = true;
    }
    soft_wraps
}

pub(crate) fn hit(terminal: &Terminal, x: f64, y: f64) -> Option<DelimitedReference> {
    let border = terminal.border();
    let (left, top) = border.map_or((0.0, 0.0), |border| {
        (f64::from(border.left()), f64::from(border.top()))
    });
    let dx = (x - left) / terminal.char_width().max(1) as f64;
    let dy = (y - top) / terminal.char_height().max(1) as f64;
    if dx < 0.0
        || dx >= terminal.column_count() as f64
        || dy < 0.0
        || dy >= terminal.row_count() as f64
    {
        return None;
    }
    let adjustment = terminal.vadjustment()?;
    let row = (adjustment.value() + dy).floor() as i64;
    let first = (row - CONTEXT_ROWS).max(adjustment.lower() as i64);
    let last = (row + CONTEXT_ROWS).min(adjustment.upper().ceil() as i64 - 1);
    let lines = rows(terminal, first, last);
    let selected_row = usize::try_from(row - first).ok()?;
    lines.get(selected_row)?;
    let col = dx.floor() as usize;
    let rows: Vec<_> = lines.iter().map(String::as_str).collect();
    let contains_click = |reference: &DelimitedReference| {
        reference.spans.iter().any(|(row, bytes)| {
            *row == selected_row
                && (lines[*row][..bytes.start].width()..lines[*row][..bytes.end].width())
                    .contains(&col)
        })
    };
    if rows
        .iter()
        .any(|row| row.contains(['"', '\'', '`', '「', '“', '<']))
    {
        let soft_wraps = soft_wraps_at(terminal, first, selected_row, &rows);
        if soft_wraps.contains(&true) {
            if let Some(reference) =
                detect_explicit_file_references_with_wrapping(&rows, &soft_wraps)
                    .into_iter()
                    .find(&contains_click)
            {
                return Some(reference);
            }
        }
    }
    detect_delimited_references(&rows)
        .into_iter()
        .find(contains_click)
}

pub(crate) fn web_match(terminal: &Terminal, x: f64, y: f64) -> Option<String> {
    if let Some(reference) = hit(terminal, x, y) {
        return (reference.web && !reference.blocked).then_some(reference.target);
    }
    let text = terminal.check_match_at(x, y).0?;
    let mut url: &str = text.as_str();
    if url.ends_with(')') {
        let opens = url.bytes().filter(|&byte| byte == b'(').count();
        let closes = url.bytes().filter(|&byte| byte == b')').count();
        let trailing = url.bytes().rev().take_while(|&byte| byte == b')').count();
        url = &url[..url.len() - closes.saturating_sub(opens).min(trailing)];
    }
    Some(
        url.trim_end_matches(['.', ',', ';', '!', '"', '\''])
            .to_owned(),
    )
}

pub(crate) fn selected_text(terminal: &Terminal) -> Option<String> {
    // Native VTE selection owns real soft-wrap handling. Hard-line whitespace
    // must never be rewritten into a different authority or filename.
    terminal
        .text_selected(Format::Text)
        .map(|text| text.to_string())
}

pub(crate) fn copy_selection(terminal: &Terminal) {
    if let Some(text) = selected_text(terminal) {
        terminal.clipboard().set_text(&text);
    }
}

pub(crate) fn install_hover(terminal: &Terminal) {
    terminal.set_word_char_exceptions("-_./~:+?&=#%@");
    let motion = gtk4::EventControllerMotion::new();
    let custom = Rc::new(std::cell::Cell::new(false));
    let previous = custom.clone();
    let weak = terminal.downgrade();
    motion.connect_motion(move |controller, x, y| {
        let Some(terminal) = weak.upgrade() else {
            return;
        };
        let ctrl_only = crate::link_gesture::ctrl_only_modifiers(controller.current_event_state());
        let matched = ctrl_only
            && terminal.check_hyperlink_at(x, y).is_none()
            && hit(&terminal, x, y).is_some_and(|reference| {
                !reference.blocked
                    && (!reference.web || jterm_core::link::is_openable_url(&reference.target))
            });
        if matched != previous.replace(matched) {
            terminal.set_cursor_from_name(matched.then_some("pointer"));
        }
    });
    let weak = terminal.downgrade();
    motion.connect_leave(move |_| {
        if custom.replace(false) {
            if let Some(terminal) = weak.upgrade() {
                terminal.set_cursor_from_name(None);
            }
        }
    });
    terminal.add_controller(motion);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle() {
        let context = gtk4::glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(180);
        while std::time::Instant::now() < deadline {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn mapped_vte_never_reconstructs_a_url_authority() {
        gtk4::init().unwrap();
        let terminal = Terminal::new();
        // Match production terminal construction: VTE otherwise ignores OSC 8.
        terminal.set_allow_hyperlink(true);
        terminal.set_size(80, 4);
        crate::block_view::add_url_match_regex(&terminal);
        let window = gtk4::Window::new();
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed(b"(https://trusted. \r\nevil.example/path)\r\n");
        settle();
        let border = terminal.border();
        let left = border.as_ref().map_or(0.0, |b| f64::from(b.left()));
        let top = border.as_ref().map_or(0.0, |b| f64::from(b.top()));
        let point = |row: f64, col: f64| {
            (
                left + (col + 0.5) * terminal.char_width() as f64,
                top + (row + 0.5) * terminal.char_height() as f64,
            )
        };
        for (row, col) in [(0.0, 8.0), (1.0, 5.0)] {
            let (x, y) = point(row, col);
            let reference = hit(&terminal, x, y).unwrap();
            assert!(reference.blocked);
            assert_eq!(web_match(&terminal, x, y), None);
            assert_eq!(crate::terminal::openable_link_at(&terminal, x, y), None);
        }
        terminal.select_all();
        let native = terminal.text_selected(Format::Text).unwrap().to_string();
        assert!(native.contains('\n') && native.contains("trusted."));
        assert_eq!(selected_text(&terminal), Some(native));
        terminal.unselect_all();
        terminal.feed(b"\x1b[2J\x1b[H(https://example.org/path)\r\n");
        settle();
        let (x, y) = point(0.0, 8.0);
        assert_eq!(
            crate::terminal::openable_link_at(&terminal, x, y).as_deref(),
            Some("https://example.org/path")
        );
        terminal.feed(
            b"\x1b[2J\x1b[H\x1b]8;;https://explicit.example/path\x1b\\label\x1b]8;;\x1b\\\r\n",
        );
        settle();
        let (x, y) = point(0.0, 2.0);
        assert_eq!(
            crate::terminal::openable_link_at(&terminal, x, y).as_deref(),
            Some("https://explicit.example/path")
        );
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display and real X11 pointer input"]
    fn mapped_vte_blocks_ambiguous_paths_and_preserves_native_selection() {
        let exercise_pointer = true;
        if gtk4::init().is_err() {
            assert!(!exercise_pointer, "pointer test requires an X11 display");
            return;
        }
        let terminal = Terminal::new();
        terminal.set_size(80, 4);
        let window = gtk4::Window::new();
        window.set_decorated(false);
        window.set_title(Some("jterm-wrapped-reference-test"));
        window.set_child(Some(&terminal));
        window.present();
        terminal.feed("路线图 (/tmp/中 文/PMG-SOTA-\r\n    roadmap.canvas.tsx) \r\n".as_bytes());
        settle();
        let border = terminal.border();
        let (left, top) = border.map_or((0.0, 0.0), |border| {
            (f64::from(border.left()), f64::from(border.top()))
        });
        let hit_col = |row: f64, col: f64| {
            hit(
                &terminal,
                left + (col + 0.5) * terminal.char_width() as f64,
                top + (row + 0.5) * terminal.char_height() as f64,
            )
            .filter(|reference| !reference.blocked)
            .map(|reference| reference.target)
        };
        let expected = Some("/tmp/中 文/PMG-SOTA-roadmap.canvas.tsx".into());
        assert_eq!(hit_col(0.0, 12.0), None);
        assert_eq!(hit_col(1.0, 8.0), None);
        assert_eq!(hit_col(1.0, 2.0), None);
        // Positive control: the identical exact target on one physical row is
        // still available. Keep the same click coordinates for the OS fixture.
        terminal
            .feed("\x1b[2J\x1b[H\r\n    (/tmp/中 文/PMG-SOTA-roadmap.canvas.tsx) \r\n".as_bytes());
        settle();
        assert_eq!(hit_col(1.0, 8.0), expected);
        if exercise_pointer {
            let target = Rc::new(RefCell::new(None));
            let activated = target.clone();
            let weak = terminal.downgrade();
            crate::link_gesture::install(
                &terminal,
                move |x, y| {
                    hit(&weak.upgrade()?, x, y)
                        .filter(|reference| !reference.blocked)
                        .map(|reference| reference.target)
                },
                move |path| *activated.borrow_mut() = Some(path),
            );
            let xdotool = |args: &[&str]| {
                let output = std::process::Command::new("xdotool")
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{args:?}: {output:?}");
                String::from_utf8(output.stdout).unwrap()
            };
            let id = xdotool(&["search", "--name", "^jterm-wrapped-reference-test$"]);
            let id = id.lines().next().unwrap();
            xdotool(&["windowfocus", id]);
            settle();
            let x = (left + 8.5 * terminal.char_width() as f64)
                .floor()
                .to_string();
            let y = (top + 1.5 * terminal.char_height() as f64)
                .floor()
                .to_string();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &x,
                &y,
                "keydown",
                "Control_L",
                "mousedown",
                "1",
            ]);
            settle();
            assert!(target.borrow().is_none());
            xdotool(&["mouseup", "1", "keyup", "Control_L"]);
            settle();
            assert_eq!(target.borrow_mut().take(), expected);
            std::thread::sleep(std::time::Duration::from_millis(300));
            xdotool(&[
                "keydown",
                "Control_L",
                "mousedown",
                "1",
                "mousemove_relative",
                "50",
                "0",
                "mouseup",
                "1",
                "keyup",
                "Control_L",
            ]);
            settle();
            assert!(target.borrow().is_none());

            // Hard-line whitespace remains native selection data, never a
            // synthesized no-space path. No blocked region may activate.
            terminal.feed(
                "\x1b[2J\x1b[H路线图 (/tmp/中 文/PMG-SOTA- \r\n    roadmap.canvas.tsx) \r\n"
                    .as_bytes(),
            );
            settle();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &x,
                &y,
                "keydown",
                "Control_L",
                "mousedown",
                "1",
                "mouseup",
                "1",
                "keyup",
                "Control_L",
            ]);
            settle();
            assert!(target.borrow().is_none());
            let start_x = (left + 8.1 * terminal.char_width() as f64)
                .ceil()
                .to_string();
            let start_y = (top + 0.5 * terminal.char_height() as f64)
                .floor()
                .to_string();
            let end_x = (left + 21.9 * terminal.char_width() as f64)
                .floor()
                .to_string();
            xdotool(&[
                "mousemove",
                "--window",
                id,
                &start_x,
                &start_y,
                "mousedown",
                "1",
            ]);
            settle();
            xdotool(&["mousemove", "--window", id, &end_x, &y]);
            settle();
            xdotool(&["mouseup", "1"]);
            settle();
            let native = terminal
                .text_selected(Format::Text)
                .expect("drag must select native text")
                .to_string();
            assert!(
                native.contains('\n'),
                "fixture must select both hard lines: {native:?}"
            );
            assert_eq!(
                selected_text(&terminal),
                Some(native),
                "selection must remain exactly VTE-owned"
            );
        }
        window.close();
    }
}
