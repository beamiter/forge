use super::{
    paste_feedback, paste_order::PasteOrder, DynamicColors, LiveCommitSink, OwnedPty,
    SelectionFeedHold, SubmissionSurface,
};
use crate::{
    config::{Config, TerminalMode},
    ui::shared_terminal::{SharedPane, SharedTerminal},
};
use gtk4::prelude::*;
use jterm_gtk_view::{
    EmbeddedTerminal, FindFrame, FindMatch, FindRegion, FindSnapshot, HistoryAnchor,
    KittyScreenRouting, Pty, PtyExit, TerminalOutput, TerminalProfile, TranscriptAnchor,
    TranscriptView,
};
use std::{
    cell::{Cell, OnceCell},
    io,
    rc::Rc,
};

type DirectoryReport = Box<dyn Fn(&str)>;

pub(super) struct SharedActiveTerminal {
    #[cfg(target_os = "linux")]
    pub(super) phone: Rc<crate::terminal_remote_gtk::Recent>,
    terminal: Rc<EmbeddedTerminal<Transport>>,
    output: Rc<ActiveTerminalOutput>,
    transcript: Option<TranscriptView<Transport>>,
    output_start: Cell<Option<TranscriptAnchor>>,
    pending_prompt_start: Cell<Option<TranscriptAnchor>>,
    shell_paper: Rc<Cell<Option<gtk4::gdk::RGBA>>>,
    pub(super) widget: gtk4::Widget,
    pub(super) direct_cli: bool,
    space_layout: gtk4::pango::Layout,
    #[cfg(target_os = "linux")]
    pub(super) codex_grid: Rc<crate::codex_preview_gtk::Grid>,
    fullscreen_fit: Cell<Option<FullscreenFit>>,
    input: Rc<OnceCell<InputBinding>>,
    resize_error: Rc<Cell<Option<io::ErrorKind>>>,
    mode: TerminalMode,
}

#[derive(Clone, Copy)]
struct FullscreenFit {
    width: i32,
    height: i32,
    stride: i32,
    rows: u16,
}

pub(super) struct ActiveTerminalOutput {
    runtime: TerminalOutput<Transport>,
    directory_report: OnceCell<DirectoryReport>,
    kitty: KittyScreenRouting,
}

impl ActiveTerminalOutput {
    pub(super) fn apply(&self, bytes: &[u8]) {
        if let Some(report) = self.directory_report.get() {
            // The host parser admits OSC 7 as an individual ST-terminated
            // packet and retains that boundary during coalescing.
            let uri = bytes
                .strip_prefix(b"\x1b]7;")
                .and_then(|payload| payload.strip_suffix(b"\x1b\\"))
                .and_then(|payload| std::str::from_utf8(payload).ok());
            if let Some(uri) = uri {
                report(uri);
            }
        }
        if let Err(error) = self.runtime.apply(bytes) {
            log::warn!("Could not process active terminal output: {error}");
        }
    }

    pub(super) fn finish(&self, status: PtyExit) {
        self.runtime.handle().pty().order.cancel();
        self.runtime.finish(status);
    }

    pub(super) fn apply_kitty_screen(&self, payload: &[u8], alternate: bool) -> bool {
        self.kitty
            .forward(payload, alternate, |bytes| self.apply(bytes))
    }

    pub(super) fn reset_prompt(&self, preserve_scrollback: bool) {
        self.kitty.reset();
        self.apply(if preserve_scrollback {
            b"\x1b[0m"
        } else {
            b"\x1bc"
        });
    }
}

pub(super) struct Transport {
    pty: Rc<OwnedPty>,
    input: Rc<OnceCell<InputBinding>>,
    resize_error: Rc<Cell<Option<io::ErrorKind>>>,
    order: PasteOrder,
    admitting_paste: Cell<bool>,
}

struct InputBinding {
    sink: LiveCommitSink,
    hold: Rc<SelectionFeedHold>,
}

impl InputBinding {
    fn write(&self, bytes: &[u8]) -> bool {
        self.sink.write_typed(bytes, self.sink.bstate.get())
    }
}

// Keep the embedded pane's input limit and control-character checks even on
// discarded lines. Only a bracketed paste may insert more than one line.
fn clipboard_bytes<P: Pty>(
    output: &TerminalOutput<P>,
    text: &str,
) -> Result<(Vec<u8>, bool), String> {
    output.handle().inspect(|terminal| {
        let mut bytes = terminal.encode_paste(text)?;
        if !terminal.bracketed_paste_active() {
            if let Some(end) = bytes.iter().position(|byte| *byte == b'\r') {
                bytes.truncate(end);
                return Ok((bytes, true));
            }
        }
        Ok((bytes, false))
    })
}

impl Pty for Transport {
    fn foreground_is_codex(&self) -> bool {
        self.pty.foreground_is_codex()
    }

    #[cfg(target_os = "linux")]
    fn foreground_uses_inline_history(&self, mouse_reporting: bool) -> bool {
        self.foreground_is_codex()
            || crate::immersive_command::foreground_inline_cli(self.pty.pid_i32())
                .is_some_and(|agent| agent.owns_inline_history(mouse_reporting))
    }

    fn before_input(&self) {
        // The clipboard callback flushed before encoding its payload.
        if self.admitting_paste.get() {
            return;
        }
        if let Some(input) = self.input.get() {
            input.hold.flush_now();
        }
    }

    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        let input = self.input.get().ok_or("terminal input is not connected")?;
        // The current paste owns the head of the queue. Consume its permit
        // before any observer can synchronously submit more input.
        if !self.admitting_paste.take() {
            if super::classify_terminal_report(bytes, false).is_some() {
                return self.write_reply(bytes);
            }
            if matches!(bytes, [3] | [4]) {
                self.order.cancel();
            }
            let origin = Rc::downgrade(&self.input);
            return self.order.write_key(bytes, move |bytes, _| {
                let binding = origin.upgrade().ok_or("terminal input is closed")?;
                let input = binding.get().ok_or("terminal input is not connected")?;
                input
                    .write(bytes)
                    .then_some(())
                    .ok_or_else(|| "PTY input was rejected".into())
            });
        }
        if input.write(bytes) {
            Ok(())
        } else {
            Err("PTY input was rejected".into())
        }
    }

    fn write_reply(&self, bytes: &[u8]) -> Result<(), String> {
        self.pty
            .write_protocol_reply(bytes)
            .map_err(|error| error.to_string())?;
        if let Some(input) = self.input.get() {
            input.sink.account_report(input.sink.bstate.get());
        }
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.resize_with_pixels(cols, rows, None)
    }

    fn resize_with_pixels(
        &self,
        cols: u16,
        rows: u16,
        pixels: Option<(u16, u16)>,
    ) -> Result<(), String> {
        self.pty
            .resize_with_pixels(cols, rows, pixels.unwrap_or_default())
            .map_err(|error| {
                self.resize_error.set(Some(error.kind()));
                error.to_string()
            })
    }

    fn stop(&self) {
        self.order.cancel();
        self.pty.kill();
    }

    fn start_reader(
        &self,
        _output: impl FnMut(Vec<u8>) + 'static,
        _exit: impl FnOnce(PtyExit) + 'static,
    ) -> Result<(), String> {
        Err("the pane's existing reader owns PTY output".into())
    }
}

fn active_shell_paper(config: &Config) -> Option<gtk4::gdk::RGBA> {
    config
        .workspace_wallpaper
        .then(|| crate::block_view::WallpaperLayer::shell_background(config.background, true))
}

/// Scrolling output normally leaves the cursor on the last live row. Use
/// the engine's grid, since GTK may already be proposing a different size.
/// An anchor includes scrollback and is unavailable on the alternate screen.
fn full_primary_rows(terminal: &jterm_engine::terminal::Terminal) -> Option<usize> {
    let rows = terminal.window_geometry()?.rows;
    let cursor = terminal.primary_cursor_anchor()?.row;
    let live_row = cursor.checked_sub(terminal.history_extent().end)?;
    (live_row == (rows - 1) as u64).then_some(rows)
}

fn drawn_row_count(terminal: &jterm_engine::terminal::Terminal) -> usize {
    if let Some(rows) = full_primary_rows(terminal) {
        return rows;
    }
    // Output below the cursor can still determine the live card's height.
    let Ok(frame) = terminal.frame() else {
        return 1;
    };
    let minimum = frame.cursor().row + 1;
    frame
        .rows()
        .iter()
        .enumerate()
        .skip(minimum)
        .rfind(|(_, row)| {
            row.cells
                .iter()
                .any(|cell| !cell.is_reflow_trimmable_blank())
        })
        .map_or(minimum, |(index, _)| index + 1)
}

impl SharedActiveTerminal {
    pub(super) fn new(
        config: &Config,
        pty: Rc<OwnedPty>,
        mode: &TerminalMode,
        direct_cli: bool,
    ) -> Result<Rc<Self>, String> {
        let input = Rc::new(OnceCell::new());
        let resize_error = Rc::new(Cell::new(None));
        let (cols, rows) = super::child_winsize_or_initial((0, 0));
        let links = SharedTerminal::links();
        let runtime = TerminalOutput::new(
            Transport {
                pty,
                input: input.clone(),
                resize_error: resize_error.clone(),
                order: PasteOrder::default(),
                admitting_paste: Cell::new(false),
            },
            cols,
            rows,
            TerminalProfile::Embedded,
            links.admit,
        )?;
        // The live grid must use the same paper in Block, Chat and Unified.
        let theme = SharedPane::shell_theme(config, config.default_font_scale);
        let shell_paper = Rc::new(Cell::new(active_shell_paper(config)));
        let (widget, terminal) = EmbeddedTerminal::attach(
            runtime.handle(),
            theme.clone(),
            |message, _| message.to_owned(),
            links,
        )?;
        // Block and Chat can move the live grid inside a card. Its margins
        // need a palette backing that moves with the viewport, underneath
        // the screen's own OSC 11 background.
        if !mode.is_unified() {
            if let Some(viewport) = terminal
                .pane()
                .screen()
                .ancestor(gtk4::ScrolledWindow::static_type())
            {
                viewport.add_css_class("shared-grid-viewport");
            }
        }
        {
            // The view already paints the translucent shell paper; repeating it
            // on every default cell tag dims the workspace wallpaper twice.
            let paper = Rc::clone(&shell_paper);
            terminal
                .pane()
                .screen()
                .buffer()
                .tag_table()
                .connect_tag_added(move |_, tag| {
                    if tag.name().is_some() || !tag.is_background_set() {
                        return;
                    }
                    if let Some(expected) = paper.get() {
                        if tag.background_rgba() == Some(expected) {
                            tag.set_background_rgba(None);
                        }
                    }
                });
        }
        runtime.handle().pty().order.watch(&terminal);
        terminal
            .pane()
            .set_history_row_limit(config.terminal_scrollback_lines as usize);
        terminal.enable_transcript_sources();
        #[cfg(target_os = "linux")]
        let phone =
            crate::terminal_remote_gtk::embedded(crate::terminal_remote::App::Forge, &terminal);
        #[cfg(target_os = "linux")]
        terminal.install_inline_paging(&widget, super::ime_gate::blocked);
        terminal
            .pane()
            .screen()
            .update_property(&[gtk4::accessible::Property::Description(
                "Shared active terminal",
            )]);
        let space_layout = terminal.pane().screen().create_pango_layout(Some(" "));
        space_layout.set_font_description(Some(&theme.font));
        let transcript = mode
            .is_unified()
            .then(|| TranscriptView::new(terminal.clone()));
        Ok(Rc::new(Self {
            #[cfg(target_os = "linux")]
            codex_grid: crate::codex_preview_gtk::Grid::attach(&terminal, &space_layout),
            #[cfg(target_os = "linux")]
            phone,
            terminal,
            output: Rc::new(ActiveTerminalOutput {
                runtime,
                directory_report: OnceCell::new(),
                kitty: KittyScreenRouting::default(),
            }),
            transcript,
            output_start: Cell::new(None),
            pending_prompt_start: Cell::new(None),
            shell_paper,
            widget,
            direct_cli,
            space_layout,
            fullscreen_fit: Cell::new(None),
            input,
            resize_error,
            mode: mode.clone(),
        }))
    }

    pub(super) fn transcript(&self) -> Option<&TranscriptView<Transport>> {
        self.transcript.as_ref()
    }

    pub(super) fn begin_pending_prompt(&self) {
        self.pending_prompt_start.set(
            self.terminal
                .inspect(|terminal| terminal.transcript_cursor()),
        );
    }

    pub(super) fn clear_pending_prompt(&self) {
        self.pending_prompt_start.set(None);
    }

    pub(super) fn reveal_running_command_start(&self) -> bool {
        let Some(anchor) = self
            .pending_prompt_start
            .get()
            .or_else(|| self.output_start.get())
        else {
            return false;
        };
        let Some(row) = self.terminal.inspect(|terminal| {
            let start = terminal.locate_transcript_source(anchor)?;
            Some(terminal.history_layout().ok()?.row_at(start))
        }) else {
            return false;
        };
        let adj = self.scrollback();
        let max_value = (adj.upper() - adj.page_size()).max(adj.lower());
        adj.set_value((row as f64).clamp(adj.lower(), max_value));
        true
    }

    pub(super) fn begin_output(&self) {
        self.output_start.set(
            self.terminal
                .inspect(|terminal| terminal.transcript_cursor()),
        );
    }

    pub(super) fn reset_output(&self) {
        self.output_start.set(None);
    }

    /// Read the published grid, retaining grapheme heads and soft wraps.
    /// Return whether the primary command archive belongs to this screen.
    pub(super) fn scan_quick_select(&self, picker: &mut crate::quick_select::QuickSelect) -> bool {
        self.terminal.inspect(|terminal| {
            if terminal.publication_held() {
                picker.mark_limited();
                return false;
            }
            let Ok(frame) = terminal.frame() else {
                picker.mark_limited();
                return false;
            };
            let primary = !terminal.alternate_screen_active();
            let clipped = primary
                && terminal.history_rows() > 0
                && terminal
                    .history_page(0, 1)
                    .map_or(true, |page| page.row(0).is_none_or(|row| row.wrapped));
            picker.scan_cell_frame(&frame, clipped);
            primary
        })
    }

    pub(super) fn find_snapshot(
        &self,
        screen_only: bool,
        byte_limit: usize,
        expired: &mut dyn FnMut() -> bool,
    ) -> Option<FindSnapshot> {
        let region = if screen_only {
            FindRegion::Screen
        } else if self.transcript.is_some() {
            FindRegion::Transcript
        } else {
            self.output_start
                .get()
                .map_or(FindRegion::Screen, FindRegion::CommandOutput)
        };
        self.terminal.find_snapshot(region, byte_limit, expired)
    }

    pub(super) fn find_is_current(&self, frame: &FindFrame) -> bool {
        self.terminal.find_is_current(frame)
    }

    pub(super) fn show_find(
        &self,
        frame: &FindFrame,
        hits: Rc<[FindMatch]>,
        occurrence: usize,
    ) -> bool {
        self.terminal.show_find(frame, hits, occurrence)
    }

    pub(super) fn highlight_find(&self, frame: &FindFrame, hits: Rc<[FindMatch]>) {
        self.terminal.highlight_find(frame, hits, None);
    }

    pub(super) fn clear_find(&self) {
        self.terminal.clear_find();
    }

    pub(super) fn bind_input(&self, sink: LiveCommitSink, hold: Rc<SelectionFeedHold>) {
        assert!(self.input.set(InputBinding { sink, hold }).is_ok());
    }

    pub(super) fn screen(&self) -> &gtk4::TextView {
        self.terminal.pane().screen()
    }

    pub(super) fn scrollback(&self) -> &gtk4::Adjustment {
        self.terminal.scrollback_adjustment()
    }

    pub(super) fn embedded(&self) -> &Rc<EmbeddedTerminal<Transport>> {
        &self.terminal
    }

    pub(super) fn paste_order(&self) -> PasteOrder {
        self.output.runtime.handle().pty().order.clone()
    }

    pub(super) fn paste(self: &Rc<Self>) {
        let pane = self.terminal.pane();
        if !pane.view_is_attached() || !self.screen().has_focus() {
            return;
        }
        if pane.paste_image_if_available() {
            return;
        }
        let Some(transport) = pane.pty() else {
            return;
        };
        let owner = Rc::downgrade(self);
        let notify = paste_feedback::notifier(self.screen());
        transport
            .order
            .read(self.screen(), notify.clone(), move |result| {
                let Some(owner) = owner.upgrade() else {
                    return false;
                };
                let Some(text) = paste_feedback::read_text(result, &*notify) else {
                    return false;
                };
                match owner.deliver_paste(text.as_str(), &*notify) {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        log::warn!("Terminal paste rejected: {error}");
                        notify("Paste rejected. Pending input was cancelled.");
                        false
                    }
                }
            });
    }

    fn deliver_paste(&self, text: &str, notify: &dyn Fn(&str)) -> Result<bool, String> {
        let pane = self.terminal.pane();
        let transport = pane.pty().ok_or("terminal input is not connected")?;
        transport.before_input();
        if !pane.view_is_attached() || !self.screen().is_mapped() || !self.screen().has_focus() {
            return Ok(false);
        }
        let (bytes, truncated) = clipboard_bytes(&self.output.runtime, text)?;
        if bytes.is_empty() {
            paste_feedback::report(notify, truncated, false);
            return Ok(false);
        }
        // Keep the pane's closed-view checks and accepted-input accounting.
        // An early rejection may return without ever invoking Transport::write.
        transport.admitting_paste.set(true);
        let result = pane.write_input(bytes);
        transport.admitting_paste.set(false);
        result?;
        paste_feedback::report(notify, truncated, true);
        // Never allow queued Enter to execute only the retained first line.
        Ok(!truncated)
    }

    pub(super) fn on_directory_uri(&self, report: impl Fn(&str) + 'static) {
        assert!(self.output.directory_report.set(Box::new(report)).is_ok());
    }

    pub(super) fn output(&self) -> &Rc<ActiveTerminalOutput> {
        &self.output
    }

    #[cfg(test)]
    pub(super) fn feed(&self, bytes: &[u8]) {
        self.output.apply(bytes);
    }

    pub(super) fn on_event(&self, handler: impl Fn(jterm_gtk_view::PaneEvent) + 'static) {
        assert!(self.terminal.pane().set_event_handler(handler));
    }

    pub(super) fn grid_size(&self) -> (u16, u16) {
        self.terminal.pane().grid_size()
    }

    pub(super) fn fit_grid(&self, width: i32, height: i32, fullscreen: bool) -> (u16, u16) {
        // Keep the renderer's grid limits. In Block, measure the text itself:
        // rounding each cell up can lose several columns across a wide pane.
        let block = self.mode == TerminalMode::Block;
        let (columns, rows) = self.terminal.fit_grid(
            if block { i32::MAX } else { width },
            if fullscreen { i32::MAX } else { height },
        );
        let screen = self.screen();
        let (space_width, space_height) = self.space_layout.size();
        let scale = f64::from(gtk4::pango::SCALE);
        // GTK leaves one pixel for the native caret after the last glyph.
        let available = (width - screen.left_margin() - screen.right_margin() - 1).max(0);
        let advance = f64::from(space_width) / scale;
        let advance = if block && advance > 0.0 {
            advance
        } else {
            advance.max(f64::from(self.cell_metrics().2))
        };
        let cols = (f64::from(available) / advance) as u16;
        let rows = if fullscreen {
            // GTK rounds each paragraph to the nearest pixel.
            let stride = (f64::from(space_height) / scale).round() as i32
                + screen.pixels_above_lines()
                + screen.pixels_below_lines();
            self.fullscreen_rows(width, height, stride.max(1), rows)
        } else {
            self.fullscreen_fit.set(None);
            rows
        };
        (cols.clamp(1, columns), rows)
    }

    fn fullscreen_rows(&self, width: i32, height: i32, stride: i32, limit: u16) -> u16 {
        let screen = self.screen();
        let margins = screen.top_margin() + screen.bottom_margin();
        let available = (height - margins).max(1);
        let mut rows = (available / stride).clamp(1, i32::from(limit)) as u16;
        // Fallback fonts can make whole paragraphs taller. Only tighten the
        // fit for a fully rendered grid at the same size. Growing again on
        // the resulting redraw would cause a SIGWINCH loop.
        if let Some(previous) = self
            .fullscreen_fit
            .get()
            .filter(|old| (old.width, old.height, old.stride) == (width, height, stride))
        {
            rows = previous.rows;
            // During a Codex redraw, measure only once the row-height tags
            // have settled. New geometry still uses the fresh budget above.
            #[cfg(target_os = "linux")]
            if self.codex_grid.layout_pending() {
                return rows;
            }
            if self.grid_size().1 == rows && screen.buffer().line_count() == i32::from(rows) {
                let measured = self.rendered_rows_height(i64::from(rows)) - margins;
                if measured > available {
                    rows = (i64::from(rows) * i64::from(available) / i64::from(measured)).max(1)
                        as u16;
                }
            }
        }
        self.fullscreen_fit.set(Some(FullscreenFit {
            width,
            height,
            stride,
            rows,
        }));
        rows
    }

    pub(super) fn cell_metrics(&self) -> (i32, i32, i32, i32) {
        self.terminal.pane().cell_metrics()
    }

    pub(super) fn rendered_rows_height(&self, rows: i64) -> i32 {
        let screen = self.screen();
        let Some(last) = screen.buffer().iter_at_line((rows - 1) as i32) else {
            return 0;
        };
        let (y, height) = screen.line_yrange(&last);
        // During reflow GTK can report the end of the entire buffer as y
        // for an unmeasured row. Keep the cell-based height until it settles.
        if height <= 0 {
            return 0;
        }
        y + height + screen.top_margin() + screen.bottom_margin()
    }

    pub(super) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.resize_error.set(None);
        self.terminal.resize(cols, rows).map_err(|message| {
            io::Error::new(
                self.resize_error
                    .take()
                    .unwrap_or(io::ErrorKind::InvalidInput),
                message,
            )
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn set_codex_grid(&self, active: bool) {
        self.codex_grid
            .set_active(self.screen(), &self.space_layout, active);
    }

    pub(super) fn update_theme(&self, config: &Config, scale: f64) {
        self.shell_paper.set(active_shell_paper(config));
        let theme = SharedPane::shell_theme(config, scale);
        self.fullscreen_fit.set(None);
        self.space_layout.set_font_description(Some(&theme.font));
        self.terminal.pane().set_theme(theme);
        #[cfg(target_os = "linux")]
        self.codex_grid.refresh(self.screen(), &self.space_layout);
        self.set_history_row_limit(config.terminal_scrollback_lines as usize);
    }

    pub(super) fn set_history_row_limit(&self, rows: usize) {
        self.terminal.pane().set_history_row_limit(rows);
    }

    pub(super) fn update_font(&self, config: &Config) {
        let font = SharedPane::scaled_font(config, config.default_font_scale);
        self.fullscreen_fit.set(None);
        self.space_layout.set_font_description(Some(&font));
        self.terminal.pane().set_font(&font);
        #[cfg(target_os = "linux")]
        self.codex_grid.refresh(self.screen(), &self.space_layout);
    }

    pub(super) fn output_colors(&self) -> DynamicColors {
        let rgba = |(r, g, b)| {
            gtk4::gdk::RGBA::new(
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
                1.0,
            )
        };
        self.terminal.inspect(|terminal| {
            let Some((_, colors)) = terminal.paint_colors() else {
                return DynamicColors::default();
            };
            DynamicColors {
                foreground: colors.foreground_override().map(rgba),
                background: colors.background_override().map(rgba),
                cursor: None,
            }
        })
    }

    pub(super) fn drawn_rows(&self) -> u16 {
        self.terminal.inspect(drawn_row_count) as u16
    }

    pub(super) fn capture(&self, start: (i64, i64), end: (i64, i64)) -> Option<String> {
        let point = |(column, row): (i64, i64)| {
            Some(HistoryAnchor {
                row: row.try_into().ok()?,
                column: column.try_into().ok()?,
            })
        };
        let start = point(start)?;
        let end = point(end)?;
        self.terminal
            .inspect(|terminal| terminal.primary_text_range(start, end).ok())
    }

    pub(super) fn kitty_cursor(&self) -> Option<(i64, i64)> {
        self.terminal.inline_image_cursor()
    }

    pub(super) fn prepare_inline_image(
        &self,
        texture: gtk4::gdk::Texture,
        encoded_source_bytes: usize,
        requested: super::kitty_graphics::DisplayPlacement,
    ) -> Option<jterm_gtk_view::PendingInlineImage> {
        requested.geometry_valid.then_some(())?;
        self.terminal.prepare_inline_image(
            texture,
            encoded_source_bytes,
            jterm_gtk_view::InlineImageRequest {
                columns: requested.columns,
                rows: requested.rows?,
                move_cursor: requested.cursor_moves?,
                cursor: (requested.cursor_col, requested.cursor_row),
            },
        )
    }

    pub(super) fn admit_inline_image(&self, pending: jterm_gtk_view::PendingInlineImage) -> bool {
        self.terminal.admit_inline_image(pending)
    }

    /// Return the recent primary-screen capture and the number of live rows
    /// through the cursor. The grid height may include blank rows below it.
    pub(super) fn codex_snapshot(&self) -> Option<(String, usize)> {
        let columns = self.grid_size().0.min(2048);
        self.terminal.inspect(|terminal| {
            let cursor = terminal.primary_cursor_anchor()?;
            if cursor.row == 0 || columns == 0 {
                return None;
            }
            let history = terminal.history_extent();
            let visible_rows = usize::try_from(cursor.row.checked_sub(history.end)?).ok()? + 1;
            let start = crate::codex_presentation::capture_start(cursor.row.try_into().ok()?);
            let text = terminal
                .primary_text_range(
                    HistoryAnchor {
                        row: history.start.max(start as u64),
                        column: 0,
                    },
                    HistoryAnchor {
                        row: cursor.row,
                        column: columns,
                    },
                )
                .ok()?;
            Some((text, visible_rows))
        })
    }

    pub(super) fn cursor(&self) -> Option<(i64, i64)> {
        self.terminal.inspect(|terminal| {
            let anchor = terminal.primary_cursor_anchor()?;
            Some((i64::from(anchor.column), anchor.row.try_into().ok()?))
        })
    }
}

impl SubmissionSurface for SharedActiveTerminal {
    fn cursor_position(&self) -> (i64, i64) {
        self.cursor().unwrap_or((-1, -1))
    }

    fn row_count(&self) -> i64 {
        i64::from(self.grid_size().1)
    }

    fn prompt_anchor(&self, provisional: (i64, i64), _recorded_rows: i64) -> (i64, i64) {
        provisional
    }

    fn visible_editor_text(&self, anchor: (i64, i64)) -> Option<String> {
        self.capture(anchor, self.cursor()?)
    }

    fn suffix_is_empty(&self, _suggestion_rgb: [u8; 3]) -> Option<bool> {
        self.terminal
            .inspect(|terminal| terminal.primary_suffix_is_empty())
    }
}

#[test]
fn drawn_rows_follow_scrollback_resize_and_alternate_screen() {
    use jterm_engine::native_window_ops::NativeWindowPixels;
    let pixels = NativeWindowPixels::Cell {
        width: 8,
        height: 16,
    };
    let mut terminal = jterm_engine::terminal::Terminal::new(6, 16).unwrap();
    terminal.enable_grapheme_clusters();
    terminal.set_history_row_limit(8);
    terminal
        .feed("编译 1️⃣ 👩🏽‍💻 e\u{301}\r\n".repeat(64).as_bytes())
        .unwrap();
    assert!(terminal.history_extent().start > 0);
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 6);
    terminal.set_window_pixels(6, 16, pixels).unwrap();
    assert_eq!(full_primary_rows(&terminal), Some(6));
    terminal
        .resize_with_window_pixels(8, 16, Some(pixels), || Ok(()))
        .unwrap();
    terminal.feed(b"\x1b[8;1H0123456789abcdef").unwrap();
    assert_eq!(full_primary_rows(&terminal), Some(8));
    terminal.feed(b"\x1b[?1049h\x1b[8;1H").unwrap();
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 8);
    terminal.feed(b"\x1b[?1049l\x1b[1;1H").unwrap();
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 8);
}

#[test]
fn drawn_rows_match_full_scan_at_every_cursor_row() {
    for (output, last) in [
        ("", 0),
        ("ascii", 1),
        ("\x1b[3;1H中", 3),
        ("\x1b[4;1H👩🏽‍💻", 4),
        ("\x1b[5;1H\x1b[44m \x1b[0m", 5),
        ("\x1b[6;1H ", 6),
    ] {
        let mut terminal = jterm_engine::terminal::Terminal::new(6, 16).unwrap();
        terminal.enable_grapheme_clusters();
        terminal.track_printed_spaces();
        terminal
            .set_window_pixels(
                6,
                16,
                jterm_engine::native_window_ops::NativeWindowPixels::Cell {
                    width: 8,
                    height: 16,
                },
            )
            .unwrap();
        terminal.feed(output.as_bytes()).unwrap();
        for row in 1_usize..=6 {
            terminal.feed(format!("\x1b[{row};1H").as_bytes()).unwrap();
            let frame = terminal.frame().unwrap();
            let drawn = frame.rows().iter().rposition(|line| {
                line.cells
                    .iter()
                    .any(|cell| !cell.is_reflow_trimmable_blank())
            });
            let previous = 1 + drawn.unwrap_or(0).max(frame.cursor().row);
            assert_eq!(previous, row.max(last), "{output:?} at row {row}");
            assert_eq!(full_primary_rows(&terminal), (row == 6).then_some(6));
            assert_eq!(
                drawn_row_count(&terminal),
                previous,
                "{output:?} at row {row}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_screen_paper_uses_the_workspace_opacity_in_every_mode() {
        let mut config = Config::safe_defaults();
        config.workspace_wallpaper = true;
        for mode in [
            TerminalMode::Block,
            TerminalMode::Chat,
            TerminalMode::Unified,
        ] {
            config.terminal_mode = mode;
            let theme = SharedPane::shell_theme(&config, config.default_font_scale);
            assert_eq!(Some(theme.background), active_shell_paper(&config));
            assert_eq!(theme.background.alpha(), 0.72);
            assert_eq!(theme.background.red(), config.background.red());
            assert_eq!(theme.background.green(), config.background.green());
            assert_eq!(theme.background.blue(), config.background.blue());
        }
        config.workspace_wallpaper = false;
        assert!(active_shell_paper(&config).is_none());
        let theme = SharedPane::shell_theme(&config, config.default_font_scale);
        assert_eq!(theme.background, config.background);
    }

    #[test]
    fn ordered_clipboard_uses_live_framing_and_validates_discarded_lines() {
        let output = TerminalOutput::new(
            OwnedPty::for_tests(crate::pty::PtyForeground::Shell).unwrap(),
            80,
            24,
            TerminalProfile::Embedded,
            |_, _| false,
        )
        .unwrap();
        let text = "中文\r\nnext";
        assert_eq!(
            clipboard_bytes(&output, text).unwrap(),
            ("中文".as_bytes().to_vec(), true)
        );
        assert_eq!(clipboard_bytes(&output, "\nnext").unwrap(), (vec![], true));
        assert_eq!(clipboard_bytes(&output, "z").unwrap(), (vec![b'z'], false));
        assert!(clipboard_bytes(&output, "first\n\x1b[201~").is_err());
        output.apply(b"\x1b[?2004h").unwrap();
        assert_eq!(
            clipboard_bytes(&output, text).unwrap(),
            ("\x1b[200~中文\rnext\x1b[201~".as_bytes().to_vec(), false)
        );
        assert!(clipboard_bytes(&output, "first\n\x1b[201~").is_err());
        assert!(clipboard_bytes(&output, &"x".repeat(4096)).is_err());
        output.apply(b"\x1b[?2004l").unwrap();
        assert_eq!(
            clipboard_bytes(&output, text).unwrap(),
            ("中文".as_bytes().to_vec(), true)
        );
    }
}
