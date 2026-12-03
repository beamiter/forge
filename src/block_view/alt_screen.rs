//! alt — VTE builder + small parser helpers for the live terminal.
//!
//! forge aligns with Warp's alt-screen model: when an alt-screen app
//! (top/vim/htop/...) sends `?47h`, `?1047h`, or `?1049h`, the live VTE receives
//! that exact DEC mode and renders full-viewport. The matching leave sequence
//! discards the alt-screen frame; the block keeps only command metadata.
//! No frame-merge / pager-snapshot path runs, matching Warp.
#[cfg(any(test, forge_legacy_renderer))]
use crate::config::Config;
#[cfg(any(test, forge_legacy_renderer))]
use crate::terminal::apply_terminal_theme;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::glib;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::prelude::*;
use jterm_core::parser::{MouseEncoding, MouseMode};
#[cfg(any(test, forge_legacy_renderer))]
use vte4::TerminalExt;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::{CursorBlinkMode, CursorShape, Format, Terminal};

/// Give dense block output the same breathing room as anvil. Patched
/// monospace fonts often paint close to VTE's default cell boundary.
pub(crate) const BLOCK_CELL_HEIGHT_SCALE: f64 = 1.12;

/// Headroom added to every finished-VTE pixel height request. VTE re-derives
/// its grid rows from the *allocated content* height, and CSS border/padding
/// accounting can leave that a couple of pixels short of `rows * cell` — at
/// which point the grid loses a row, the snapshot's first line slides into
/// scrollback, and a fitting output grows a scrollbar. The slack must stay
/// below one cell height so it can never add a phantom row.
pub(crate) const FINISHED_VTE_HEIGHT_SLACK_PX: i32 = 6;

/// Absolute retained grid bound for each read-only finished VTE. Full command
/// and output text remains in BlockData/copy/export; the renderer keeps only a
/// bounded terminal window so the newest-block exception cannot allocate an
/// unbounded cell/attribute grid in every pane.
pub(crate) const MAX_FINISHED_VTE_GRID_CELLS: usize = 1_048_576;
/// Defensive ceiling for malicious/legacy persisted column counts. Real pane
/// widths are far smaller, while one row at u16::MAX columns is already a large
/// allocation before any scrollback exists.
pub(crate) const MAX_FINISHED_VTE_COLUMNS: i64 = 4_096;

/// Total rows a finished VTE may hold at `cols` — screen plus scrollback.
pub(crate) fn bounded_finished_vte_max_rows(cols: i64) -> i64 {
    let cols = cols.clamp(1, MAX_FINISHED_VTE_COLUMNS);
    (MAX_FINISHED_VTE_GRID_CELLS / cols as usize).max(1) as i64
}

pub(crate) fn bounded_finished_vte_geometry(
    cols: i64,
    visible_rows: i64,
    requested_scrollback_rows: i64,
) -> (i64, i64, i64) {
    let cols = cols.clamp(1, MAX_FINISHED_VTE_COLUMNS);
    let max_rows = bounded_finished_vte_max_rows(cols);
    let visible_rows = visible_rows.clamp(1, max_rows);
    let scrollback_rows = requested_scrollback_rows
        .max(0)
        .min(max_rows.saturating_sub(visible_rows));
    (cols, visible_rows, scrollback_rows)
}

/// The one formula for a finished VTE's pixel height: `rows * cell` plus the
/// bounded slack above.
pub(crate) fn finished_vte_height_px(rows: i64, cell_height: i32) -> i32 {
    let cell = cell_height.max(1);
    (rows.clamp(1, i32::MAX as i64) as i32)
        .saturating_mul(cell)
        .saturating_add(FINISHED_VTE_HEIGHT_SLACK_PX.min(cell - 1))
}

// ─── Mouse Reporting ──────────────────────────────────────────────────────────

/// Tracking modes, as bits, in libvte's priority order (highest last).
const MOUSE_TRACK_X10: u8 = 1 << 0; // ?9
const MOUSE_TRACK_NORMAL: u8 = 1 << 1; // ?1000
const MOUSE_TRACK_BUTTON: u8 = 1 << 2; // ?1002
const MOUSE_TRACK_ANY: u8 = 1 << 3; // ?1003
/// Encodings, as bits.
const MOUSE_ENC_UTF8: u8 = 1 << 0; // ?1005
const MOUSE_ENC_SGR: u8 = 1 << 1; // ?1006
const MOUSE_ENC_URXVT: u8 = 1 << 2; // ?1015

/// DECSET sequence that switches every mouse tracking mode, encoding and focus
/// report off: what a live VTE that is NOT reset at a prompt boundary is fed
/// there, so it stops generating reports for a program that is gone.
pub(crate) const MOUSE_AND_FOCUS_REPORTING_OFF: &[u8] =
    b"\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1004l";

/// Whether DEC private `mode` is one [`MOUSE_AND_FOCUS_REPORTING_OFF`]
/// switches off.
pub(crate) fn is_mouse_or_focus_reporting_mode(mode: u32) -> bool {
    matches!(mode, 9 | 1000 | 1002 | 1003 | 1004 | 1005 | 1006 | 1015)
}

/// The mouse reporting the running program asked for: WHICH events it wants
/// (tracking: `?9`, `?1000`, `?1002`, `?1003`) and HOW they are written
/// (encoding: `?1005`, `?1006`, `?1015`), kept apart.
///
/// They are independent terminal modes, and treating them as one
/// last-write-wins value got the common orders wrong: htop and ncurses send
/// `?1006;1000h`, vim `?1006;1000h` then `?1002h`, so the tracking mode arrived
/// last and the SGR encoding they asked for was forgotten — they got legacy
/// `ESC [ M` wheel bytes, which ncurses (kmous=`\E[<`) reads as keys. A lone
/// `?1006h`, conversely, is only an encoding and turns no reporting on.
///
/// Every mode is its own bit, like libvte's private-mode set, so this mirrors
/// the state the live VTE encodes its own click/motion reports from: the
/// highest enabled tracking mode wins, and switching one off leaves the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct MouseReporting {
    tracking: u8,
    encoding: u8,
}

impl MouseReporting {
    /// No tracking mode and the default encoding.
    pub(crate) const OFF: Self = Self {
        tracking: 0,
        encoding: 0,
    };

    /// Apply one DEC private mode. Returns false for a mode that is not a
    /// mouse tracking mode or encoding.
    pub(crate) fn apply_decset(&mut self, mode: u32, set: bool) -> bool {
        let (field, bit) = match mode {
            9 => (&mut self.tracking, MOUSE_TRACK_X10),
            1000 => (&mut self.tracking, MOUSE_TRACK_NORMAL),
            1002 => (&mut self.tracking, MOUSE_TRACK_BUTTON),
            1003 => (&mut self.tracking, MOUSE_TRACK_ANY),
            1005 => (&mut self.encoding, MOUSE_ENC_UTF8),
            1006 => (&mut self.encoding, MOUSE_ENC_SGR),
            1015 => (&mut self.encoding, MOUSE_ENC_URXVT),
            _ => return false,
        };
        if set {
            *field |= bit;
        } else {
            *field &= !bit;
        }
        true
    }

    /// Whether the program receives mouse events at all.
    pub(crate) fn is_reporting(self) -> bool {
        self.tracking != 0
    }

    /// The effective tracking mode: the highest one enabled.
    pub(crate) fn tracking(self) -> MouseMode {
        if self.tracking & MOUSE_TRACK_ANY != 0 {
            MouseMode::AnyEvent
        } else if self.tracking & MOUSE_TRACK_BUTTON != 0 {
            MouseMode::ButtonEvent
        } else if self.tracking & MOUSE_TRACK_NORMAL != 0 {
            MouseMode::Normal
        } else if self.tracking & MOUSE_TRACK_X10 != 0 {
            MouseMode::X10
        } else {
            MouseMode::None
        }
    }

    /// The effective wire encoding. SGR wins over urxvt over UTF-8, as in
    /// libvte and xterm.
    pub(crate) fn encoding(self) -> MouseEncoding {
        if self.encoding & MOUSE_ENC_SGR != 0 {
            MouseEncoding::Sgr
        } else if self.encoding & MOUSE_ENC_URXVT != 0 {
            MouseEncoding::Urxvt
        } else if self.encoding & MOUSE_ENC_UTF8 != 0 {
            MouseEncoding::Utf8
        } else {
            MouseEncoding::Default
        }
    }
}

/// Most wheel reports one scroll event may send. A single event can carry a
/// large delta (a fast flick in surface pixels, a driver's coalesced burst);
/// the application should scroll far, not receive a few hundred reports in
/// one write.
pub(crate) const MAX_WHEEL_REPORTS_PER_EVENT: u32 = 10;

/// Encode `notches` whole wheel notches as mouse reports for `reporting`, in
/// one buffer. Negative notches scroll up (towards history), positive down,
/// as in GTK. Returns `None` when there is nothing to send: no notch, or no
/// tracking mode on.
///
/// `col` / `row` are 1-based cell coordinates under the pointer; if you don't
/// have them, pass 1/1 — pagers (less/vim) look at the button code, not the
/// coordinate.
///
/// The count is clamped to [`MAX_WHEEL_REPORTS_PER_EVENT`].
pub(crate) fn encode_mouse_wheel_notches(
    reporting: MouseReporting,
    notches: i32,
    col: i64,
    row: i64,
    modifiers: gtk4::gdk::ModifierType,
) -> Option<Vec<u8>> {
    if notches == 0 {
        return None;
    }
    let one = encode_mouse_wheel(reporting, f64::from(notches.signum()), col, row, modifiers)?;
    let count = notches.unsigned_abs().min(MAX_WHEEL_REPORTS_PER_EVENT) as usize;
    Some(one.repeat(count))
}

/// Encode a wheel-scroll event as a mouse-reporting byte sequence appropriate
/// for `reporting`. Returns `None` if no tracking mode is on or the delta is 0.
///
/// `delta_y` follows the GTK convention (negative = up, positive = down); only
/// its sign matters — [`encode_mouse_wheel_notches`] is the entry point that
/// counts notches.
///
/// libvte encodes wheel events itself only through its own input path; forge
/// synthesises them so the count follows the unit-normalised accumulator
/// (VTE 0.76 treats a surface-pixel delta as that many notches).
pub(crate) fn encode_mouse_wheel(
    reporting: MouseReporting,
    delta_y: f64,
    col: i64,
    row: i64,
    modifiers: gtk4::gdk::ModifierType,
) -> Option<Vec<u8>> {
    if delta_y == 0.0 || !delta_y.is_finite() || !reporting.is_reporting() {
        return None;
    }
    // Buttons per xterm: 64 = wheel up, 65 = wheel down.
    let mut button: u32 = if delta_y < 0.0 { 64 } else { 65 };
    for (modifier, bit) in [
        (gtk4::gdk::ModifierType::SHIFT_MASK, 4),
        (gtk4::gdk::ModifierType::ALT_MASK, 8),
        (gtk4::gdk::ModifierType::CONTROL_MASK, 16),
    ] {
        if modifiers.contains(modifier) {
            button |= bit;
        }
    }
    let c = col.clamp(1, u32::MAX as i64 - 32) as u32;
    let r = row.clamp(1, u32::MAX as i64 - 32) as u32;
    match reporting.encoding() {
        MouseEncoding::Sgr => Some(format!("\x1b[<{button};{c};{r}M").into_bytes()),
        MouseEncoding::Urxvt => Some(format!("\x1b[{};{c};{r}M", button + 32).into_bytes()),
        MouseEncoding::Utf8 => {
            // Each field is `value + 32` as a UTF-8 character; xterm caps the
            // coordinates at 2015 (2047 - 32).
            let mut out = b"\x1b[M".to_vec();
            for value in [button + 32, c.min(2015) + 32, r.min(2015) + 32] {
                let ch = char::from_u32(value).unwrap_or(' ');
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            Some(out)
        }
        MouseEncoding::Default => {
            // X10-style fields are single bytes `value + 32`; clamp to the
            // legacy 223-column limit (255 - 32).
            let cb = (button + 32).min(255) as u8;
            let cc = (c + 32).min(255) as u8;
            let cr = (r + 32).min(255) as u8;
            Some(vec![0x1b, b'[', b'M', cb, cc, cr])
        }
    }
}

/// Convert VTE's adjustment extent into the number of rows retained by a
/// finished snapshot. Negative `lower` represents wrapped/overflow rows in
/// scrollback; `upper - lower` covers both that scrollback and the visible grid.
fn finished_buffer_rows_from_adjustment(lower: f64, upper: f64, visible_rows: i64) -> i64 {
    let visible_rows = visible_rows.max(1);
    if !lower.is_finite() || !upper.is_finite() || upper <= lower {
        return visible_rows;
    }
    let span = (upper - lower).ceil();
    if span >= i64::MAX as f64 {
        i64::MAX
    } else {
        (span as i64).max(visible_rows)
    }
}

/// Count visual rows in VTE's plain-text buffer export.
///
/// VTE preserves hard line breaks in `text_format`, but joins soft-wrapped rows
/// back into one logical line. Re-apply the terminal width so a wrapped last
/// line cannot be clipped when the provisional grid is resized.
fn rendered_text_rows(text: &str, cols: i64) -> i64 {
    use unicode_width::UnicodeWidthChar;

    let text = text.trim_end_matches(['\n', '\r', ' ', '\t', '\0']);
    if text.is_empty() {
        return 0;
    }

    let cols = cols.max(1) as usize;
    text.split('\n')
        .map(|line| {
            let mut width = 0usize;
            for ch in line.trim_end_matches('\r').chars() {
                width += match ch {
                    '\t' => 8 - (width % 8),
                    _ => UnicodeWidthChar::width(ch).unwrap_or(0),
                };
            }
            width.max(1).div_ceil(cols) as i64
        })
        .sum()
}

/// Resolve actual occupied rows from VTE's rendered text and final cursor.
///
/// Unlike the old adjustment-only calculation, this may shrink below
/// `visible_rows`: the provisional grid itself contributes blank rows to the
/// adjustment extent, so treating that extent as content made every
/// overestimate permanent.
fn finished_content_rows(
    rendered_text: Option<&str>,
    cols: i64,
    cursor_row: i64,
    lower: f64,
    upper: f64,
    visible_rows: i64,
) -> i64 {
    let extent = finished_buffer_rows_from_adjustment(lower, upper, visible_rows);
    let cursor_rows = cursor_rows_from_retained_start(cursor_row, lower);
    // The VTE cursor can reach the next row before GTK's adjustment records
    // it. That row must fit before the settle pass can discard scrollback.
    let retained_rows = if cursor_rows == extent.saturating_add(1) {
        cursor_rows
    } else {
        extent
    };
    let text_rows = rendered_text
        .map(|text| rendered_text_rows(text, cols))
        .unwrap_or(extent);
    cursor_rows.max(text_rows).clamp(1, retained_rows)
}

fn cursor_rows_from_retained_start(cursor_row: i64, lower: f64) -> i64 {
    let lower_row = if lower.is_finite() {
        lower.floor().clamp(i64::MIN as f64, i64::MAX as f64) as i64
    } else {
        0
    };
    cursor_row
        .saturating_sub(lower_row)
        .saturating_add(1)
        .max(1)
}

#[cfg(test)]
thread_local! {
    static FIND_RENDER_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_find_render_trace(enabled: bool) {
    FIND_RENDER_TRACE.with(|trace| trace.set(enabled));
}

#[cfg(test)]
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn trace_find_render(event: &str, terminal: &Terminal) {
    if !FIND_RENDER_TRACE.with(std::cell::Cell::get) {
        return;
    }
    let adjustment = terminal
        .vadjustment()
        .map(|a| (a.lower(), a.value(), a.upper(), a.page_size()));
    eprintln!(
        "FIND-RENDER {event} terminal={terminal:?} mapped={} selected={:?} grid={}x{} pixel={}x{} adjustment={adjustment:?}",
        terminal.is_mapped(),
        terminal.text_selected(vte4::Format::Text),
        terminal.column_count(), terminal.row_count(), terminal.width(), terminal.height(),
    );
}

/// Fit a read-only finished VTE to the rows it actually rendered.
///
/// Measuring VTE's text/cursor state covers ANSI cursor movement, erases, tabs,
/// combining/wide glyphs, CR redraws, and automatic wrapping. The resize is
/// intentionally bidirectional: estimates are only capture capacity, never a
/// minimum visible height.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn fit_finished_terminal_to_content(terminal: &Terminal) {
    #[cfg(test)]
    trace_find_render("fit-before", terminal);

    let visible_rows = terminal.row_count().max(1);
    let cols = terminal.column_count().max(1);
    let (_, cursor_row) = terminal.cursor_position();
    let rendered = terminal
        .text_format(Format::Text)
        .map(|text| text.to_string());
    let rows = terminal
        .vadjustment()
        .map(|adj| {
            finished_content_rows(
                rendered.as_deref(),
                cols,
                cursor_row,
                adj.lower(),
                adj.upper(),
                visible_rows,
            )
        })
        .unwrap_or_else(|| {
            rendered
                .as_deref()
                .map(|text| rendered_text_rows(text, cols).max(1))
                .unwrap_or(visible_rows)
        });

    // A fit can race a later asynchronous feed. In particular, the second
    // idle fit queued by an earlier render may run after a filter/map render
    // reset the terminal but before that render's bytes have all landed. Keep
    // the unused part of the absolute grid budget as scrollback so those late
    // rows remain recoverable by the new render's tail-gated settle pass.
    // Setting scrollback to zero here loses every row after the newly shrunken
    // grid and turns a real six-line snapshot into a permanent one-line card.
    let (cols, rows, scrollback_rows) = bounded_finished_vte_geometry(cols, rows, i64::MAX);
    if rows != visible_rows || cols != terminal.column_count() {
        terminal.set_size(cols, rows);
    }
    // Recompute rather than retain the old capture limit: visible rows plus
    // this remainder still fit the single MAX_FINISHED_VTE_GRID_CELLS budget.
    terminal.set_scrollback_lines(scrollback_rows);
    let cell_height = (terminal.char_height() as i32).max(1);
    terminal.set_height_request(finished_vte_height_px(rows, cell_height));
    anchor_terminal_top(terminal);
    #[cfg(test)]
    trace_find_render("fit-after", terminal);
}

/// Poll cadence and bound for the feed-applied detectors below. The cap is a
/// worst-case guard: on expiry the pass runs anyway, degrading to the old
/// (timing-blind) behavior instead of never settling.
const SETTLE_TICK: std::time::Duration = std::time::Duration::from_millis(16);
const SETTLE_MAX_TICKS: u32 = 125;

/// The last visible line the snapshot is expected to render — the proof that
/// VTE has applied the whole asynchronous `feed()`. `None` for all-blank
/// snapshots (nothing observable to wait for).
pub(crate) fn snapshot_settle_tail(display_text: &str) -> Option<String> {
    // Ordinary command output needs no terminal replay. Search from the tail
    // so a multi-megabyte build log pays only for its final visible line,
    // rather than allocating and scanning an equally large stripped copy on
    // every map/filter/resize render. ESC, CR, and BS are the same conservative
    // identity boundary used by the finished-output row counter.
    if let Some(plain) = super::plain_ansi_replay_prefix(display_text) {
        return plain.lines().rev().find_map(|line| {
            let line = line.trim();
            (!line.is_empty()).then(|| line.to_string())
        });
    }
    snapshot_settle_tail_replay(display_text)
}

fn snapshot_settle_tail_replay(display_text: &str) -> Option<String> {
    let plain = super::strip_ansi(display_text);
    plain.lines().rev().find_map(|line| {
        let line = line.trim();
        (!line.is_empty()).then(|| line.to_string())
    })
}

/// Whether the terminal's rendered text already ends with the snapshot's
/// expected final line. Trailing blank rows are ignored on both sides.
#[cfg(any(test, forge_legacy_renderer))]
fn feed_tail_applied(terminal: &Terminal, expected_tail: Option<&str>) -> bool {
    let Some(tail) = expected_tail else {
        return true;
    };
    terminal
        .text_format(Format::Text)
        .map(|text| text.trim_end().ends_with(tail))
        .unwrap_or(false)
}

#[cfg(any(test, forge_legacy_renderer))]
fn anchor_terminal_top(terminal: &Terminal) {
    // Native find has already scrolled its confirmed match into view. A
    // later render-settle pin must not hide that selection again.
    if terminal.search_get_regex().is_some() && terminal.has_selection() {
        return;
    }
    if let Some(adj) = terminal.vadjustment() {
        adj.set_value(adj.lower());
    }
}

/// VTE updates its buffer asynchronously after `feed()`, and under load (a
/// streaming sibling terminal shares VTE's process scheduler) that can take
/// many main-loop turns. Measuring on a fixed idle used to catch the buffer
/// mid-feed: the grid shrank to however many rows happened to be rendered,
/// the rest of the snapshot overflowed into scrollback, and the card stuck
/// bottom-anchored showing only its last lines — with a scrollbar on output
/// that fits. Wait for proof the feed is fully applied (the snapshot's final
/// line is rendered), then fold the retained rows into the card and pin the
/// first row.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn settle_finished_terminal_after_feed(
    terminal: &Terminal,
    expected_tail: Option<&str>,
) {
    let weak = terminal.downgrade();
    let tail = expected_tail.map(str::to_owned);
    let mut ticks = 0u32;
    glib::timeout_add_local(SETTLE_TICK, move || {
        let Some(terminal) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        ticks += 1;
        if !feed_tail_applied(&terminal, tail.as_deref()) && ticks < SETTLE_MAX_TICKS {
            return glib::ControlFlow::Continue;
        }
        fit_finished_terminal_to_content(&terminal);
        let terminal = terminal.clone();
        let settled_tail = tail.clone();
        glib::idle_add_local_once(move || {
            // The first fit can itself trigger allocation and another render.
            // Re-check the tail before the destructive final fold so an idle
            // callback left behind by an older generation cannot discard the
            // new generation's feed while it is still arriving.
            let tail_still_applied = settled_tail
                .as_deref()
                .is_some_and(|tail| feed_tail_applied(&terminal, Some(tail)));
            if settled_tail.is_some() && !tail_still_applied {
                return;
            }
            fit_finished_terminal_to_content(&terminal);
            let grid_contains_retained_rows = terminal.vadjustment().is_some_and(|adj| {
                let rows = terminal.row_count();
                let (_, cursor_row) = terminal.cursor_position();
                cursor_rows_from_retained_start(cursor_row, adj.lower()) <= rows
                    && finished_buffer_rows_from_adjustment(adj.lower(), adj.upper(), rows) <= rows
            });
            if tail_still_applied && grid_contains_retained_rows {
                // Disabling scrollback before the fitted grid contains the
                // retained rows can permanently delete the first output row.
                #[cfg(test)]
                trace_find_render("settle-before-drop-ring", &terminal);
                terminal.set_scrollback_lines(0);
                #[cfg(test)]
                trace_find_render("settle-after-drop-ring", &terminal);
            }
            let terminal = terminal.clone();
            glib::idle_add_local_once(move || {
                anchor_terminal_top(&terminal);
                #[cfg(test)]
                trace_find_render("settle-final-anchor", &terminal);
            });
        });
        glib::ControlFlow::Break
    });
}

/// Keep a deliberately capped snapshot anchored at its first retained row.
///
/// `feed()` is asynchronous; while the buffer still fits the grid the view's
/// top and bottom coincide, so VTE's at-bottom follow drags the view down as
/// soon as the content overflows. Reassert the top on every tick until either
/// the buffer has overflowed (an anchored view detaches from the follow and
/// later bytes can no longer move it) or the whole snapshot proved shorter
/// than the grid (its final line is visible).
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn settle_finished_terminal_at_top(terminal: &Terminal, expected_tail: Option<&str>) {
    let weak = terminal.downgrade();
    let tail = expected_tail.map(str::to_owned);
    let mut ticks = 0u32;
    glib::timeout_add_local(SETTLE_TICK, move || {
        let Some(terminal) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        ticks += 1;
        anchor_terminal_top(&terminal);
        let overflowed = terminal
            .vadjustment()
            .map(|adj| adj.upper() - adj.lower() > adj.page_size() + 0.5)
            .unwrap_or(false);
        if overflowed || feed_tail_applied(&terminal, tail.as_deref()) || ticks >= SETTLE_MAX_TICKS
        {
            anchor_terminal_top(&terminal);
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

// ─── VTE builder ─────────────────────────────────────────────────────────────

/// The single persistent live VTE for block mode. It keeps `input_enabled(true)`
/// so the VTE translates keypresses into terminal byte sequences and emits them
/// via its `commit` signal (which we forward to our PTY). It also owns IME
/// natively, so there is no separate IMMulticontext to fight for fcitx/ibus focus.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn create_active_terminal(config: &Config) -> Terminal {
    let terminal = Terminal::builder()
        .hexpand(true)
        .vexpand(true)
        .name("term_name")
        .can_focus(true)
        .allow_hyperlink(true)
        .bold_is_bright(true)
        .input_enabled(true)
        .scrollback_lines(config.terminal_scrollback_lines)
        // Reading the running command's scrollback must survive streaming:
        // VTE's default yanks the view to the bottom on every output chunk.
        // A view that is already at the bottom still follows output natively.
        .scroll_on_output(false)
        // Keep the live surface behavior-identical to the regular VTE mode.
        // In particular, respect the desktop cursor-blink preference instead
        // of forcing a different policy only in block mode.
        .cursor_blink_mode(CursorBlinkMode::System)
        .cursor_shape(CursorShape::Block)
        .font_scale(config.default_font_scale)
        .cell_height_scale(BLOCK_CELL_HEIGHT_SCALE)
        .opacity(1.0)
        .pointer_autohide(true)
        .enable_sixel(true)
        .build();
    terminal.set_mouse_autohide(true);
    // Backspace must emit ASCII DEL (0x7f), not BS (0x08). Our PTY isn't VTE-owned,
    // so VTE's Auto binding can't read the tty erase char and falls back to 0x08,
    // which readline-style line editors (incl. jsh) ignore — making Backspace dead.
    terminal.set_backspace_binding(vte4::EraseBinding::AsciiDelete);
    apply_terminal_theme(&terminal, config);
    // Match the regular VTE surface: links are detectable while the command is
    // still running, not only after its output becomes a finished block.
    add_url_match_regex(&terminal);
    terminal
}

/// One PCRE2 compile of the URL pattern for the whole thread.
///
/// `vte4::Regex::for_match` compiles and JIT-studies the pattern; the live VTE
/// and every finished card's TWO read-only VTEs used to do that independently,
/// so a session with 200 blocks paid ~400 identical compiles.
/// `match_add_regex` takes its own reference, so one handle can be shared by
/// every terminal.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn add_url_match_regex(terminal: &Terminal) {
    thread_local! {
        static URL_REGEX: Option<vte4::Regex> = vte4::Regex::for_match(
            r"[a-z]+://[[:graph:]]+",
            pcre2_sys::PCRE2_CASELESS | pcre2_sys::PCRE2_MULTILINE,
        )
        .ok();
    }
    URL_REGEX.with(|regex| {
        if let Some(regex) = regex.as_ref() {
            terminal.match_add_regex(regex, 0);
        }
    });
}

/// Apply the common terminal theme to a snapshot VTE, then restore its hidden
/// cursor. Keeping this separate avoids theme changes turning a finished block's
/// inert caret visible again.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn apply_snapshot_theme_to_vte(terminal: &Terminal, config: &Config) {
    apply_terminal_theme(terminal, config);
    let mut transparent = config.background;
    transparent.set_alpha(0.0);
    terminal.set_color_cursor(Some(&transparent));
    if terminal.has_css_class("chat-command-terminal")
        || terminal.has_css_class("chat-output-terminal")
    {
        terminal.set_color_background(&transparent);
    }
}

/// A read-only PTY-less VTE used as the renderer for a single finished block.
/// Input is disabled; cursor is hidden (block widget shows completed output, not
/// a live prompt). Most completed outputs expand to their full retained buffer
/// and participate in the outer block history. Only exceptionally large outputs
/// stay capped at `viewport_cap` and keep private scrollback as a safety valve.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn create_finished_terminal(
    config: &Config,
    cols: i64,
    output_rows: i64,
    viewport_cap: i64,
    expand_to_buffer: bool,
) -> Terminal {
    let requested_visible_rows = output_rows.min(viewport_cap).max(1);
    // Estimates can be low for cursor movement, CR redraws, tabs, wide glyphs,
    // and wrapping. Keep temporary capture capacity until the post-feed settle
    // pass folds VTE's actual buffer rows into the card.
    let requested_capture_rows = output_rows
        .max(viewport_cap)
        .max(config.truncation_threshold_lines as i64)
        .max(4096)
        .clamp(1, u32::MAX as i64);
    let (cols, visible_rows, capture_rows) =
        bounded_finished_vte_geometry(cols, requested_visible_rows, requested_capture_rows);
    let terminal = Terminal::builder()
        .hexpand(true)
        .vexpand(false)
        .can_focus(true)
        .allow_hyperlink(true)
        .bold_is_bright(true)
        .input_enabled(false)
        .scrollback_lines(capture_rows as u32)
        .cursor_blink_mode(CursorBlinkMode::Off)
        .cursor_shape(CursorShape::Block)
        .font_scale(config.default_font_scale)
        .cell_height_scale(BLOCK_CELL_HEIGHT_SCALE)
        .opacity(1.0)
        .pointer_autohide(true)
        // Sixel is still rendered by the bounded live VTE. Replaying an
        // arbitrary captured DCS payload into every persistent snapshot would
        // allocate image surfaces outside the finished-cell/image ledgers.
        .enable_sixel(false)
        .scroll_on_output(false)
        .scroll_on_keystroke(false)
        .build();
    terminal.set_mouse_autohide(true);
    apply_snapshot_theme_to_vte(&terminal, config);
    terminal.set_size(cols, visible_rows);

    if expand_to_buffer {
        let expanded = std::cell::Cell::new(false);
        terminal.connect_map(move |terminal| {
            if expanded.replace(true) {
                return;
            }
            // Re-fit on remap: the snapshot was fed long ago and is fully
            // applied, so there is no tail to wait for.
            settle_finished_terminal_after_feed(terminal, None);
        });
    }

    add_url_match_regex(&terminal);
    terminal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_snapshot_tail_fast_path_matches_terminal_replay() {
        let cases = [
            "",
            "one line",
            "first\nsecond\n",
            "first\n\n  \nlast visible\n\n",
            "Unicode 界 🙂\ncombining e\u{301}\n",
            "tabs\tand\0controls\nfinal\tvalue",
        ];
        for text in cases {
            assert!(super::super::plain_ansi_replay_prefix(text).is_some());
            assert_eq!(
                snapshot_settle_tail(text),
                snapshot_settle_tail_replay(text),
                "plain fast path diverged for {text:?}",
            );
        }
    }

    #[test]
    #[ignore = "micro-benchmark; run explicitly with --ignored --nocapture"]
    fn plain_snapshot_tail_micro_benchmark() {
        for bytes in [1 << 20, 8 << 20] {
            let mut text = "ordinary compiler output payload\n".repeat(bytes / 33 + 1);
            text.truncate(bytes.saturating_sub("\nFINAL BUILD LINE\n".len()));
            text.push_str("\nFINAL BUILD LINE\n");

            let replay_started = std::time::Instant::now();
            let replay = std::hint::black_box(snapshot_settle_tail_replay(&text));
            let replay_elapsed = replay_started.elapsed();

            let fast_started = std::time::Instant::now();
            let fast = std::hint::black_box(snapshot_settle_tail(&text));
            let fast_elapsed = fast_started.elapsed();
            assert_eq!(fast, replay);
            eprintln!(
                "plain snapshot tail {} MiB: replay={replay_elapsed:?}, fast={fast_elapsed:?}",
                bytes >> 20,
            );
        }
    }

    #[test]
    fn finished_vte_geometry_never_exceeds_cell_or_column_caps() {
        let (cols, visible, scrollback) =
            bounded_finished_vte_geometry(i64::MAX, i64::MAX, i64::MAX);
        assert_eq!(cols, MAX_FINISHED_VTE_COLUMNS);
        assert!(visible >= 1);
        assert_eq!(scrollback, 0);
        assert!(
            (cols as usize).saturating_mul((visible + scrollback) as usize)
                <= MAX_FINISHED_VTE_GRID_CELLS
        );

        let (cols, visible, scrollback) = bounded_finished_vte_geometry(80, 24, i64::MAX);
        assert_eq!(cols, 80);
        assert_eq!(visible, 24);
        assert_eq!(
            (visible + scrollback) as usize,
            MAX_FINISHED_VTE_GRID_CELLS / 80
        );
    }

    fn reporting(modes: &[u32]) -> MouseReporting {
        let mut state = MouseReporting::OFF;
        for &mode in modes {
            assert!(state.apply_decset(mode, true));
        }
        state
    }

    #[test]
    fn sgr_wheel_up_encodes_button_64() {
        // delta_y < 0 → wheel up → button 64 (xterm convention).
        let seq = encode_mouse_wheel(
            reporting(&[1000, 1006]),
            -1.0,
            10,
            5,
            gtk4::gdk::ModifierType::empty(),
        )
        .unwrap();
        assert_eq!(seq, b"\x1b[<64;10;5M");
    }

    #[test]
    fn sgr_wheel_down_encodes_button_65() {
        let seq = encode_mouse_wheel(
            reporting(&[1003, 1006]),
            1.0,
            1,
            1,
            gtk4::gdk::ModifierType::empty(),
        )
        .unwrap();
        assert_eq!(seq, b"\x1b[<65;1;1M");
    }

    #[test]
    fn x10_wheel_up_uses_value_plus_32() {
        // Legacy encoding: each field encoded as byte = value + 32.
        let seq = encode_mouse_wheel(
            reporting(&[1002]),
            -1.0,
            1,
            1,
            gtk4::gdk::ModifierType::empty(),
        )
        .unwrap();
        assert_eq!(seq, vec![0x1b, b'[', b'M', 64 + 32, 1 + 32, 1 + 32]);
    }

    #[test]
    fn urxvt_and_utf8_encodings_are_honoured() {
        let seq = encode_mouse_wheel(
            reporting(&[1000, 1015]),
            1.0,
            3,
            4,
            gtk4::gdk::ModifierType::empty(),
        )
        .unwrap();
        assert_eq!(seq, b"\x1b[97;3;4M");
        let seq = encode_mouse_wheel(
            reporting(&[1000, 1005]),
            -1.0,
            300,
            2,
            gtk4::gdk::ModifierType::empty(),
        )
        .unwrap();
        let mut expected = b"\x1b[M".to_vec();
        for ch in [
            char::from(96u8),
            char::from_u32(332).unwrap(),
            char::from(34u8),
        ] {
            let mut buf = [0u8; 4];
            expected.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
        assert_eq!(seq, expected);
    }

    #[test]
    fn none_mode_returns_no_bytes() {
        assert!(encode_mouse_wheel(
            MouseReporting::OFF,
            -1.0,
            1,
            1,
            gtk4::gdk::ModifierType::empty()
        )
        .is_none());
        // An encoding alone is not reporting.
        assert!(encode_mouse_wheel(
            reporting(&[1006]),
            -1.0,
            1,
            1,
            gtk4::gdk::ModifierType::empty()
        )
        .is_none());
    }

    #[test]
    fn zero_delta_returns_no_bytes() {
        // Spurious 0 delta from GTK shouldn't paginate the app.
        assert!(encode_mouse_wheel(
            reporting(&[1000, 1006]),
            0.0,
            1,
            1,
            gtk4::gdk::ModifierType::empty()
        )
        .is_none());
        assert!(encode_mouse_wheel_notches(
            reporting(&[1000, 1006]),
            0,
            1,
            1,
            gtk4::gdk::ModifierType::empty()
        )
        .is_none());
    }

    #[test]
    fn tracking_and_encoding_are_independent_modes() {
        // htop / ncurses: `CSI ?1006;1000h` — the tracking mode arrives after
        // the encoding and must not erase it.
        let htop = reporting(&[1006, 1000]);
        assert_eq!(htop.tracking(), MouseMode::Normal);
        assert_eq!(htop.encoding(), MouseEncoding::Sgr);
        assert_eq!(
            encode_mouse_wheel(htop, 1.0, 2, 3, gtk4::gdk::ModifierType::empty()).unwrap(),
            b"\x1b[<65;2;3M".to_vec()
        );

        // vim 9: `?1006;1000h` then `?1002h`; turning 1002 back off leaves
        // 1000, as in libvte's per-mode bits.
        let mut vim = reporting(&[1006, 1000, 1002]);
        assert_eq!(vim.tracking(), MouseMode::ButtonEvent);
        assert_eq!(vim.encoding(), MouseEncoding::Sgr);
        vim.apply_decset(1002, false);
        assert_eq!(vim.tracking(), MouseMode::Normal);

        // claude's fullscreen UI and opentui: 1000, 1002, 1003, 1006.
        let mut claude = reporting(&[1000, 1002, 1003, 1006]);
        assert_eq!(claude.tracking(), MouseMode::AnyEvent);
        assert_eq!(claude.encoding(), MouseEncoding::Sgr);
        // Its clean exit turns each back off.
        for mode in [1006, 1003, 1002, 1000] {
            claude.apply_decset(mode, false);
        }
        assert_eq!(claude, MouseReporting::OFF);
        assert!(!claude.is_reporting());

        // SGR outranks urxvt, which outranks UTF-8, whatever the order.
        assert_eq!(reporting(&[1006, 1015]).encoding(), MouseEncoding::Sgr);
        assert_eq!(reporting(&[1015, 1005]).encoding(), MouseEncoding::Urxvt);

        let mut other = MouseReporting::OFF;
        assert!(!other.apply_decset(2004, true));
        assert!(!other.apply_decset(1004, true));
        assert_eq!(other, MouseReporting::OFF);
    }

    /// The encoding the host synthesises follows what the program's DECSETs
    /// ask for, exactly as jterm_core's parser records them.
    #[test]
    fn parser_driven_decsets_produce_the_requested_encoding() {
        let mut parser = jterm_core::parser::Parser::new();
        let mut events = Vec::new();
        parser.feed(b"\x1b[?1006;1000h", &mut events);
        let mut state = MouseReporting::OFF;
        for event in &events {
            if let jterm_core::parser::ParserEvent::DecsetMode { mode, set } = event {
                state.apply_decset(*mode, *set);
            }
        }
        assert_eq!(state.tracking(), parser.mouse_mode());
        assert_eq!(state.encoding(), parser.mouse_encoding());
        assert_eq!(
            encode_mouse_wheel_notches(state, 1, 7, 9, gtk4::gdk::ModifierType::empty()).unwrap(),
            b"\x1b[<65;7;9M".to_vec()
        );
    }

    #[test]
    fn wheel_notches_repeat_the_report_and_are_clamped_per_event() {
        let sgr = reporting(&[1003, 1006]);
        assert_eq!(
            encode_mouse_wheel_notches(sgr, -2, 1, 1, gtk4::gdk::ModifierType::empty()).unwrap(),
            b"\x1b[<64;1;1M\x1b[<64;1;1M".to_vec()
        );
        let burst =
            encode_mouse_wheel_notches(sgr, 500, 1, 1, gtk4::gdk::ModifierType::empty()).unwrap();
        assert_eq!(
            burst.len(),
            b"\x1b[<65;1;1M".len() * MAX_WHEEL_REPORTS_PER_EVENT as usize
        );
        assert!(encode_mouse_wheel_notches(
            MouseReporting::OFF,
            3,
            1,
            1,
            gtk4::gdk::ModifierType::empty()
        )
        .is_none());
    }

    #[test]
    fn the_prompt_boundary_reset_switches_every_mode_off() {
        let mut parser = jterm_core::parser::Parser::new();
        let mut events = Vec::new();
        parser.feed(b"\x1b[?1000;1002;1003;1005;1006;1015;9h", &mut events);
        let mut state = MouseReporting::OFF;
        for event in events.drain(..) {
            if let jterm_core::parser::ParserEvent::DecsetMode { mode, set } = event {
                state.apply_decset(mode, set);
            }
        }
        assert!(state.is_reporting());
        parser.feed(MOUSE_AND_FOCUS_REPORTING_OFF, &mut events);
        for event in events.drain(..) {
            if let jterm_core::parser::ParserEvent::DecsetMode { mode, set } = event {
                state.apply_decset(mode, set);
            }
        }
        assert_eq!(state, MouseReporting::OFF);
        assert_eq!(parser.mouse_mode(), MouseMode::None);
        for mode in [9, 1000, 1002, 1003, 1004, 1005, 1006, 1015] {
            let reset = format!("\x1b[?{mode}l");
            assert!(is_mouse_or_focus_reporting_mode(mode));
            assert!(MOUSE_AND_FOCUS_REPORTING_OFF
                .windows(reset.len())
                .any(|window| window == reset.as_bytes()));
        }
        assert!(!is_mouse_or_focus_reporting_mode(2004));
        assert!(!parser.focus_events());
    }

    #[test]
    fn finished_buffer_rows_include_wrapped_scrollback() {
        assert_eq!(finished_buffer_rows_from_adjustment(-7.0, 5.0, 5), 12);
    }

    #[test]
    fn finished_buffer_rows_never_shrink_the_provisional_grid() {
        assert_eq!(finished_buffer_rows_from_adjustment(0.0, 1.0, 5), 5);
        assert_eq!(finished_buffer_rows_from_adjustment(f64::NAN, 1.0, 3), 3);
    }

    #[test]
    fn measured_content_can_shrink_an_overestimated_grid() {
        assert_eq!(
            finished_content_rows(Some("alpha\nbeta\n\n\n"), 80, 1, 0.0, 60.0, 60,),
            2
        );
        assert_eq!(finished_content_rows(Some(""), 80, 0, 0.0, 60.0, 60), 1);
    }

    #[test]
    fn measured_content_keeps_rows_below_an_upward_moved_cursor() {
        assert_eq!(
            finished_content_rows(Some("top\nmiddle\nbottom"), 80, 0, 0.0, 40.0, 40,),
            3
        );
    }

    #[test]
    fn measured_content_reapplies_soft_wrapping() {
        assert_eq!(rendered_text_rows("123456789", 4), 3);
        assert_eq!(rendered_text_rows("12345678", 4), 2);
        assert_eq!(rendered_text_rows("界界界", 4), 2);
        assert_eq!(rendered_text_rows("\tX", 4), 3);
    }

    #[test]
    fn measured_content_never_exceeds_retained_vte_buffer() {
        assert_eq!(
            finished_content_rows(Some("alpha"), 80, 999, 0.0, 60.0, 60),
            60
        );
    }

    #[test]
    fn measured_content_keeps_a_cursor_row_missing_from_the_adjustment() {
        assert_eq!(
            finished_content_rows(
                Some("second\nthird\nfourth\nfifth\nsixth"),
                120,
                6,
                0.0,
                6.0,
                6
            ),
            7
        );
    }

    #[test]
    fn cursor_preserves_intentional_trailing_blank_rows() {
        assert_eq!(
            finished_content_rows(Some("alpha\n\n"), 80, 2, 0.0, 20.0, 20),
            3
        );
    }
    #[test]
    fn disabled_reporting_never_reaches_the_host_wheel_encoder() {
        use jterm_core::parser::{Parser, ParserConfig, ParserEvent};
        for stream in [
            b"\x1b[?1000h".as_slice(),
            b"\x1b[?1000\x00h",
            b"\x1b[?1000\x07;1006h",
            b"\x1b[?10\x7f00;1004h",
            b"\x1b[?1006;1000;1004h",
            b"\x1b[?2004;1049;1003;1006;1004h",
        ] {
            for enabled in [false, true] {
                let mut parser = Parser::with_config(ParserConfig {
                    mouse_reporting: enabled,
                    focus_reporting: enabled,
                });
                let mut events = Vec::new();
                parser.feed(stream, &mut events);
                let mut state = MouseReporting::OFF;
                for event in &events {
                    if let ParserEvent::DecsetMode { mode, set } = event {
                        state.apply_decset(*mode, *set);
                    }
                }
                assert_eq!(
                    encode_mouse_wheel(state, 1.0, 7, 9, gtk4::gdk::ModifierType::empty())
                        .is_some(),
                    enabled,
                    "stream={stream:?}"
                );
                if !enabled {
                    assert!(!events
                        .iter()
                        .any(|event| matches!(event, ParserEvent::DecsetMode { mode: 1004, .. })));
                    assert!(!parser.focus_events());
                    assert_eq!(parser.mouse_mode(), MouseMode::None);
                }
            }
        }
    }
}

// Local source preview must not steal a live application's pointer sequence.
fn local_preview_pointer_allowed(fullscreen: bool, mouse: MouseReporting) -> bool {
    !fullscreen && mouse == MouseReporting::OFF
}

impl super::TermView {
    pub(crate) fn host_owns_local_preview_click(&self) -> bool {
        local_preview_pointer_allowed(self.fullscreen.get(), self.mouse_reporting_mode.get())
    }
}

#[cfg(test)]
mod local_preview_tests {
    use super::*;
    #[test]
    fn retains_mouse_modes_and_fullscreen_ownership() {
        assert!(local_preview_pointer_allowed(false, MouseReporting::OFF));
        assert!(!local_preview_pointer_allowed(true, MouseReporting::OFF));
        for mode in [9, 1000, 1002, 1003, 1005, 1006, 1015] {
            let mut mouse = MouseReporting::OFF;
            assert!(mouse.apply_decset(mode, true));
            assert!(!local_preview_pointer_allowed(false, mouse));
            assert!(!local_preview_pointer_allowed(true, mouse));
            assert!(mouse.apply_decset(mode, false));
            assert!(local_preview_pointer_allowed(false, mouse));
        }
    }
}

#[cfg(test)]
#[test]
fn wheel_reports_preserve_event_modifiers() {
    let modifiers = gtk4::gdk::ModifierType::CONTROL_MASK | gtk4::gdk::ModifierType::ALT_MASK;
    let mut state = MouseReporting::OFF;
    state.apply_decset(1000, true);
    state.apply_decset(1006, true);
    assert_eq!(
        encode_mouse_wheel(state, -1.0, 7, 9, modifiers).unwrap(),
        b"\x1b[<88;7;9M"
    );
    state.apply_decset(1006, false);
    assert_eq!(
        encode_mouse_wheel(state, -1.0, 7, 9, modifiers).unwrap(),
        b"\x1b[Mx')"
    );
    state.apply_decset(1005, true);
    assert_eq!(
        encode_mouse_wheel(state, 1.0, 7, 9, gtk4::gdk::ModifierType::SHIFT_MASK).unwrap(),
        b"\x1b[Me')"
    );
    state.apply_decset(1015, true);
    assert_eq!(
        encode_mouse_wheel(state, 1.0, 7, 9, modifiers).unwrap(),
        b"\x1b[121;7;9M"
    );
}
