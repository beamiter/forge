//! Confirmation-first, nonexecuting local source preview. Unknown live VTE
//! ownership remains with the application; source text never opens an editor.
use super::local_preview_file::{
    self as reader, read_preview as read_exact, LocatedPreviewContent as LoadedPreview,
    PreviewContent,
};
use super::preview_navigation::{match_background, ImageZoom, Occurrence, SourceMatches};
use super::preview_syntax::{
    extract_outline, format_byte_size, parse_markdown_blocks, parse_markdown_inlines,
    tokenize_line_stateful, Language, LineLexState, MdBlock, MdInline, OutlineItem, TokenKind,
};
use super::PaneLeaf;
use super::{local_preview_file, local_reference, UiState};
use gtk4::prelude::*;
use jterm_core::link::SourceLocation;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::{prelude::TerminalExtManual, TerminalExt};

thread_local! {
    static CONVERSATION_PREVIEWS: RefCell<Vec<std::rc::Weak<UiState>>> = const { RefCell::new(Vec::new()) };
}

type ConversationPreview = Rc<dyn Fn(&gtk4::Widget, &str)>;

pub(crate) fn native_conversation_preview(stack: &gtk4::Stack) -> ConversationPreview {
    let state = Rc::new(PreviewState::default());
    state.observe_stack(stack);
    let stack = stack.downgrade();
    Rc::new(move |origin, raw| {
        let (Some(stack), Some(path)) = (stack.upgrade(), candidate(raw, true)) else {
            return;
        };
        let panel = state.present(&stack, ReadTarget::terminal(path, None), None);
        panel.focus_origin.set(Some(origin));
    })
}

/// The existing terminal preview keeps its path checks and explicit confirmation.
pub(crate) fn preview_conversation_reference(origin: &gtk4::Widget, raw: &str) {
    let Some(path) = candidate(raw, true) else {
        return;
    };
    let _ = present_local(origin, ReadTarget::terminal(path, None));
}

pub(crate) fn preview_codex_file(origin: &gtk4::Widget, path: PathBuf) -> Result<(), &'static str> {
    present_local(
        origin,
        ReadTarget {
            path,
            mode: ReadMode::Codex,
        },
    )
}

fn present_local(origin: &gtk4::Widget, target: ReadTarget) -> Result<(), &'static str> {
    let ui = CONVERSATION_PREVIEWS
        .with(|owners| {
            owners
                .borrow()
                .iter()
                .filter_map(std::rc::Weak::upgrade)
                .find(|ui| ui.window.root() == origin.root())
        })
        .ok_or("Preview sidebar unavailable")?;
    ui.show_terminal_file_preview(origin, target);
    Ok(())
}

static READER_BUSY: AtomicBool = AtomicBool::new(false);
const PAGE: &str = "local-source-preview";
#[derive(Default)]
pub(crate) struct PreviewState {
    current: RefCell<Option<Rc<PreviewPanel>>>,
    previous: RefCell<String>,
}

fn candidate(raw: &str, explicit_literal: bool) -> Option<PathBuf> {
    if raw.len() > local_reference::MAX_REFERENCE_BYTES {
        return None;
    }
    let path = if raw.starts_with("file:///") || raw.starts_with("file://localhost/") {
        gtk4::gio::File::for_uri(raw).path()?.to_str()?.to_owned()
    } else {
        raw.to_owned()
    };
    let parsed = local_reference::parse_candidate(&path)?;
    let path = PathBuf::from(&parsed.exact_path);
    let plausible = explicit_literal
        || path.is_absolute()
        || parsed.exact_path.contains('/')
        || super::local_preview_tokens::is_bare_source_name(&parsed.exact_path);
    (plausible
        && !parsed.exact_path.contains('$')
        && !path.starts_with("~")
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)))
    .then_some(path)
}

#[cfg(any(test, forge_legacy_renderer))]
fn host_owns_click(terminal: &vte4::Terminal) -> bool {
    // Finished output VTEs cannot report this click to a PTY application.
    if !terminal.is_input_enabled() {
        return true;
    }
    let mut widget = terminal.clone().upcast::<gtk4::Widget>();
    loop {
        if let Some(leaf) = PaneLeaf::from_widget(&widget) {
            return match leaf {
                PaneLeaf::Block(view) => {
                    view.legacy_terminal() == Some(terminal) && view.host_owns_local_preview_click()
                }
                _ => false, // VTE exposes no trusted mouse-mode query.
            };
        }
        let Some(parent) = widget.parent() else {
            return false;
        };
        widget = parent;
    }
}

type PreviewHit = (gtk4::Widget, ReadTarget);

#[cfg(forge_shared_terminal)]
fn shared_text_at(document: &gtk4::TextView, x: f64, y: f64) -> Option<(String, usize)> {
    if let Some(text) = jterm_gtk_view::finished_text_at(document, x, y) {
        return Some(text);
    }
    let ancestors = std::iter::successors(Some(document.clone().upcast()), gtk4::Widget::parent);
    for widget in ancestors {
        if let Some(leaf) = PaneLeaf::from_widget(&widget) {
            return leaf.local_reference_text_at(document, x, y);
        }
        if let Some(terminal) = super::shared_terminal::SharedTerminal::from_page(&widget) {
            return terminal.local_reference_text_at(document, x, y);
        }
    }
    None
}

fn hit(window: &gtk4::Widget, x: f64, y: f64) -> Option<PreviewHit> {
    let mut picked = window.pick(x, y, gtk4::PickFlags::DEFAULT)?;
    loop {
        #[cfg(forge_shared_terminal)]
        if let Some(document) = picked.downcast_ref::<gtk4::TextView>() {
            let point =
                window.compute_point(document, &gtk4::graphene::Point::new(x as f32, y as f32))?;
            let (text, byte) = shared_text_at(document, point.x().into(), point.y().into())?;
            let reference = jterm_core::link::document_local_source_at(&text, byte)?;
            return candidate(&reference.target, reference.delimited)
                .map(|path| (picked, ReadTarget::terminal(path, reference.location)));
        }
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = picked.downcast_ref::<vte4::Terminal>() {
            return legacy_hit(window, terminal, x, y);
        }
        picked = picked.parent()?;
    }
}

#[cfg(any(test, forge_legacy_renderer))]
fn legacy_hit(
    window: &gtk4::Widget,
    terminal: &vte4::Terminal,
    x: f64,
    y: f64,
) -> Option<PreviewHit> {
    if !host_owns_click(terminal) {
        return None;
    }
    let point = window.compute_point(terminal, &gtk4::graphene::Point::new(x as f32, y as f32))?;
    // Explicit hyperlinks and the existing URL matcher take priority; never
    // reinterpret a refused remote OSC8 label as a local path.
    let explicit = terminal
        .check_hyperlink_at(point.x().into(), point.y().into())
        .map(|s| s.to_string());
    let reference = if explicit.is_none() {
        crate::vte_reference::hit(terminal, point.x().into(), point.y().into())
    } else {
        None
    };
    if reference
        .as_ref()
        .is_some_and(|reference| reference.blocked)
    {
        return None;
    }
    let explicit_literal = reference.as_ref().is_some_and(|reference| !reference.web);
    let location = reference.as_ref().and_then(|reference| reference.location);
    let raw = explicit
        .or_else(|| reference.map(|reference| reference.target))
        .or_else(|| {
            terminal
                .check_match_at(point.x().into(), point.y().into())
                .0
                .map(|s| s.to_string())
        });
    let owner = terminal.clone().upcast();
    if let Some(raw) = raw {
        return candidate(&raw, explicit_literal)
            .map(|path| (owner, ReadTarget::terminal(path, location)));
    }
    // Click-local probing does not register a competing URL/selection matcher.
    thread_local! {
        static LOCAL_REFERENCE: Option<vte4::Regex> = vte4::Regex::for_match(
            super::local_preview_tokens::PATTERN, pcre2_sys::PCRE2_MULTILINE).ok();
    }
    LOCAL_REFERENCE.with(|regex| {
        terminal
            .check_regex_simple_at(point.x().into(), point.y().into(), &[regex.as_ref()?], 0)
            .first()
            .and_then(|raw| candidate(raw, false))
            .map(|path| (owner, ReadTarget::terminal(path, None)))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    Exact,
    // Already verified by the focused Codex path transaction or artifact gesture.
    Codex,
    LiteralFirst,
    AtLocation(SourceLocation),
}

impl ReadMode {
    fn location(self) -> Option<SourceLocation> {
        match self {
            Self::AtLocation(location) => Some(location),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ReadTarget {
    path: PathBuf,
    mode: ReadMode,
}

impl ReadTarget {
    fn exact(path: PathBuf) -> Self {
        Self {
            path,
            mode: ReadMode::Exact,
        }
    }

    fn terminal(path: PathBuf, location: Option<SourceLocation>) -> Self {
        Self {
            path,
            mode: location.map_or(ReadMode::LiteralFirst, ReadMode::AtLocation),
        }
    }

    fn is_terminal_reference(&self) -> bool {
        !matches!(self.mode, ReadMode::Exact | ReadMode::Codex)
    }

    // Freeze the choice on the original reference. A reload of e.g.
    // report.json:23 must not switch to reformatted JSON after resolving it.
    fn use_document_reader(&self) -> bool {
        self.mode == ReadMode::Codex
            || (self.mode.location().is_none()
                && crate::codex_document::prefers_document(&self.path)
                && !builtin_raster(&self.path))
    }

    fn confirmation_target(&self) -> String {
        let Some(location) = self.mode.location() else {
            return reader::confirmation_target(&self.path);
        };
        let coordinates = match location.column {
            Some(column) => format!("line {}, column {column} (reported)", location.line),
            None => format!("line {}", location.line),
        };
        format!(
            "Local source location\n{} ({coordinates})",
            self.path.display()
        )
    }
}

struct RemotePreviewSource {
    host: crate::config::RemoteHost,
    label: String,
    is_current: Box<dyn Fn() -> bool>,
}

fn builtin_raster(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["png", "jpg", "jpeg"]
            .iter()
            .any(|ext| e.eq_ignore_ascii_case(ext))
    })
}

// The worker returns the page it actually read. A shortened document can
// return its first page even when we requested a later one.
struct PreviewSnapshot {
    preview: LoadedPreview,
    label: String,
    page: usize,
    pages: usize,
}

impl PreviewSnapshot {
    fn single(preview: LoadedPreview) -> Self {
        Self {
            preview,
            label: String::new(),
            page: 0,
            pages: 1,
        }
    }
}

fn load_document(path: PathBuf, page: usize) -> std::io::Result<PreviewSnapshot> {
    use crate::codex_document::{load_current, Content};
    let (page, document) = match load_current(&path, page) {
        Ok(doc) => doc,
        Err(error) if page == 0 && builtin_raster(&path) => {
            let content = read_exact(&path).map_err(|_| std::io::Error::other(error))?;
            return Ok(PreviewSnapshot::single(LoadedPreview {
                path,
                content,
                location: None,
            }));
        }
        Err(error) => return Err(std::io::Error::other(error)),
    };
    let content = match document.content {
        Content::Image {
            width,
            height,
            rgba,
        } => PreviewContent::Image(super::local_preview_image::RgbaPreview {
            width,
            height,
            pixels: rgba,
        }),
        Content::Text(text) => PreviewContent::Text(text),
    };
    Ok(PreviewSnapshot {
        preview: LoadedPreview {
            path,
            content,
            location: None,
        },
        label: document.label,
        page,
        pages: document.pages,
    })
}

struct PreviewPanel {
    open_default: gtk4::Button,
    page: Cell<usize>,
    // Only the latest destination is retained while one decoder is running.
    // The rendered page stays committed until we have a usable result.
    requested_page: Cell<Option<usize>>,
    page_label: gtk4::Label,
    page_count: Cell<usize>,
    submit_on_load: Cell<bool>,
    page_number: gtk4::Entry,
    open_serial: Cell<u64>,
    open_error: gtk4::Label,
    previous_page: gtk4::Button,
    next_page: gtk4::Button,
    codex: bool,
    restore_inspector: RefCell<Option<Box<dyn FnOnce()>>>,
    document: bool,
    page_controls: gtk4::Box,
    read_approved: Cell<bool>,
    root: gtk4::Box,
    focus_origin: gtk4::glib::WeakRef<gtk4::Widget>,
    filename: gtk4::Label,
    path: gtk4::Label,
    meta: gtk4::Box,
    approval: gtk4::ScrolledWindow,
    disclosure: gtk4::Label,
    directory: gtk4::Entry,
    prepare: gtk4::Button,
    confirm: gtk4::Button,
    status: gtk4::Label,
    read_status: gtk4::Label,
    tools: gtk4::FlowBox,
    reload: gtk4::Button,
    wrap_toggle: gtk4::ToggleButton,
    markdown_toggle: gtk4::ToggleButton,
    outline_toggle: gtk4::ToggleButton,
    close: gtk4::Button,
    copy_path: gtk4::Button,
    copy_text: gtk4::Button,
    copy_line: gtk4::Button,
    outline_scroll: gtk4::ScrolledWindow,
    outline_box: gtk4::Box,
    source_tools: gtk4::Box,
    line: gtk4::Entry,
    find: gtk4::ToggleButton,
    find_tools: gtk4::Box,
    find_query: gtk4::Entry,
    match_case: gtk4::CheckButton,
    whole_word: gtk4::CheckButton,
    find_count: gtk4::Label,
    find_previous: gtk4::Button,
    find_next: gtk4::Button,
    matches: RefCell<SourceMatches>,
    dense_syntax: RefCell<Vec<DenseRow>>,
    dense_matches: RefCell<Vec<DenseRow>>,
    paint_pending: Cell<bool>,
    cached_source: RefCell<String>,
    cached_outline: RefCell<Vec<OutlineItem>>,
    zoom_bar: gtk4::FlowBox,
    zoom: gtk4::DropDown,
    checker_toggle: gtk4::ToggleButton,
    texture: RefCell<Option<gtk4::gdk::Texture>>,
    body: gtk4::Stack,
    gutter: gtk4::TextView,
    text: gtk4::TextView,
    markdown_box: gtk4::Box,
    highlight: gtk4::TextTag,
    syntax_tags: [gtk4::TextTag; 7],
    match_tag: gtk4::TextTag,
    active_match_tag: gtk4::TextTag,
    picture: gtk4::Picture,
    image_scroll: gtk4::ScrolledWindow,
    target: RefCell<Option<ReadTarget>>,
    remote: Option<RemotePreviewSource>,
    active: Cell<bool>,
    loaded: Cell<bool>,
    loading: Cell<bool>,
    is_markdown: Cell<bool>,
    seek: Cell<Option<(usize, Option<usize>)>>,
    pending_scroll: RefCell<Option<gtk4::TickCallbackId>>,
}

// Each tag splits a GTK text line into more segments. Thousands of tags on
// a single line make subsequent lookups quadratic. Keep the complete ranges
// but only materialize the visible portion of unusually dense lines.
const DENSE_ROW_THRESHOLD: usize = 192;

struct DenseRow {
    line: i32,
    spans: Vec<(std::ops::Range<usize>, usize)>,
    painted: std::ops::Range<usize>,
}

impl DenseRow {
    fn visible_spans(
        &self,
        view: &gtk4::TextView,
        line: &gtk4::TextIter,
    ) -> std::ops::Range<usize> {
        let rect = view.visible_rect();
        if rect.width() <= 1 || rect.height() <= 1 {
            return 0..0;
        }
        let (top, height) = view.line_yrange(line);
        let left = rect.x().max(view.left_margin());
        let right = rect.x() + rect.width() - 1;
        let first_y = top.max(rect.y());
        let last_y = (top + height - 1).min(rect.y() + rect.height() - 1);
        // GTK returns None over blank space. The right edge can be past a
        // wrap, or the entire line can be to the left of the viewport.
        let at = |x, y| {
            view.iter_at_location(x, y)
                .filter(|i| i.line() == self.line)
        };
        let first = at(left, first_y).or_else(|| {
            let mut it = at(right, first_y)?;
            view.backward_display_line_start(&mut it);
            Some(it)
        });
        let last = at(right, last_y).or_else(|| {
            let mut it = at(left, last_y)?;
            view.forward_display_line_end(&mut it);
            Some(it)
        });
        let (Some(first), Some(last)) = (first, last) else {
            return 0..0;
        };
        let (start, end) = (first.line_index() as usize, last.line_index() as usize);
        let a = self
            .spans
            .partition_point(|(span, _)| span.end <= start.min(end));
        let b = self
            .spans
            .partition_point(|(span, _)| span.start <= end.max(start));
        // A small margin avoids retagging for every scroll increment.
        if self.painted.start <= a && self.painted.end >= b && self.painted.len() <= b - a + 64 {
            return self.painted.clone();
        }
        a.saturating_sub(16)..(b + 16).min(self.spans.len())
    }

    fn refresh(
        &mut self,
        view: &gtk4::TextView,
        tags: &[gtk4::TextTag],
        visible: &std::ops::RangeInclusive<i32>,
    ) {
        let in_view = visible.contains(&self.line);
        if !in_view && self.painted.is_empty() {
            return;
        }
        let buffer = view.buffer();
        let Some(line) = buffer.iter_at_line(self.line) else {
            return;
        };
        let next = if in_view {
            self.visible_spans(view, &line)
        } else {
            0..0
        };
        if self.painted == next {
            return;
        }
        for (range, add) in [(&self.painted, false), (&next, true)] {
            for i in range.clone().rev() {
                if self.painted.contains(&i) && next.contains(&i) {
                    continue;
                }
                let (span, style) = &self.spans[i];
                let mut start = line;
                let mut end = line;
                // These UTF-8 offsets are from the same immutable snapshot
                // as the buffer. Editing tags preserves existing text iters.
                start.set_line_index(span.start as i32);
                end.set_line_index(span.end as i32);
                if add {
                    buffer.apply_tag(&tags[*style], &start, &end);
                } else {
                    buffer.remove_tag(&tags[*style], &start, &end);
                }
            }
        }
        self.painted = next;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LayoutStep {
    Retry,
    Ready,
    Stalled,
}

#[derive(Default)]
struct LayoutWait {
    last_geometry: Cell<Option<(i32, i32, f64, f64)>>,
    stalled: Cell<usize>,
}

impl LayoutWait {
    fn step(&self, y: i32, height: i32, upper: f64, page_size: f64) -> LayoutStep {
        let geometry = Some((y, height, upper, page_size));
        let previous = self.last_geometry.replace(geometry);
        // At first map GTK can give a line a provisional height, and a
        // Wrap change reallocates the gutter after the first tick. Require
        // a stable target across a layout pass. Rows below it can still grow.
        if height > 0
            && page_size > 1.0
            && f64::from(y + height) <= upper
            && previous.is_some_and(|(top, h, _, page)| (top, h, page) == (y, height, page_size))
        {
            return LayoutStep::Ready;
        }
        // Long buffers take many frames to measure. Count only consecutive
        // frames without progress toward the requested line.
        if previous == geometry {
            self.stalled.set(self.stalled.get() + 1);
        } else {
            self.stalled.set(0);
        }
        if self.stalled.get() >= 30 {
            LayoutStep::Stalled
        } else {
            LayoutStep::Retry
        }
    }
}

enum HorizontalTarget {
    Offset(f64),
    MatchStart(usize),
}

fn match_tag(active: bool) -> gtk4::TextTag {
    let [red, green, blue] = match_background(active).map(|channel| f32::from(channel) / 255.0);
    gtk4::TextTag::builder()
        .background_rgba(&gtk4::gdk::RGBA::new(red, green, blue, 1.0))
        .foreground_rgba(&gtk4::gdk::RGBA::new(0.14, 0.09, 0.03, 1.0))
        .build()
}

fn syntax_tag(kind: TokenKind) -> gtk4::TextTag {
    let [r, g, b] = kind.rgb().map(|c| f32::from(c) / 255.0);
    gtk4::TextTag::builder()
        .foreground_rgba(&gtk4::gdk::RGBA::new(r, g, b, 1.0))
        .build()
}

fn flash_copied(button: &gtk4::Button, original: &'static str) {
    button.set_label("Copied ✓");
    button.add_css_class("local-preview-copied");
    let weak = button.downgrade();
    gtk4::glib::timeout_add_local_once(Duration::from_millis(1200), move || {
        if let Some(button) = weak.upgrade() {
            button.set_label(original);
            button.remove_css_class("local-preview-copied");
        }
    });
}

fn build_meta_chip(text: &str, accent: bool) -> gtk4::Label {
    let chip = gtk4::Label::new(Some(text));
    // Keep row and column coordinates visible in a narrow inspector. The
    // full single-line label still serves as the tooltip.
    if let Some((rows, columns)) = text.split_once(" · cols ") {
        chip.set_text(&format!("{rows}\ncols {columns}"));
        chip.set_xalign(0.0);
    }
    chip.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    chip.set_tooltip_text(Some(text));
    chip.add_css_class("local-preview-chip");
    if accent {
        chip.add_css_class("local-preview-chip-accent");
    }
    chip
}

fn wrapped_label(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .max_width_chars(36)
        .build()
}

fn md_wrapped_label(text: &str) -> gtk4::Label {
    let mut plain = String::with_capacity(text.len());
    let attrs = gtk4::pango::AttrList::new();
    for inline in parse_markdown_inlines(text) {
        let start = plain.len() as u32;
        match inline {
            MdInline::Plain(s) => plain.push_str(&s),
            MdInline::Bold(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_weight(gtk4::pango::Weight::Bold);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
            MdInline::Italic(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_style(gtk4::pango::Style::Italic);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
            MdInline::Code(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut fam = gtk4::pango::AttrString::new_family("DejaVu Sans Mono");
                fam.set_start_index(start);
                fam.set_end_index(end);
                attrs.insert(fam);
                let mut fg = gtk4::pango::AttrColor::new_foreground(32000, 53000, 65535);
                fg.set_start_index(start);
                fg.set_end_index(end);
                attrs.insert(fg);
                let mut bg = gtk4::pango::AttrColor::new_background(5600, 9000, 14500);
                bg.set_start_index(start);
                bg.set_end_index(end);
                attrs.insert(bg);
            }
            MdInline::Strike(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_strikethrough(true);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
        }
    }
    let lbl = gtk4::Label::builder()
        .label(&plain)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .selectable(true)
        .build();
    lbl.set_attributes(Some(&attrs));
    lbl
}

fn highlighted_code_label(code: &str, lang_tag: &str) -> gtk4::Label {
    let lbl = gtk4::Label::builder()
        .label(code)
        .xalign(0.0)
        .selectable(true)
        .build();
    lbl.add_css_class("local-preview-md-code-text");
    if let Some(lang) = Language::from_fence_tag(lang_tag) {
        if code.len() <= 64_000 {
            let attrs = gtk4::pango::AttrList::new();
            let mut state = LineLexState::default();
            let mut offset = 0usize;
            for line in code.split('\n') {
                for token in tokenize_line_stateful(line, lang, &mut state) {
                    let [r, g, b] = token.kind.rgb();
                    let mut fg = gtk4::pango::AttrColor::new_foreground(
                        u16::from(r) * 257,
                        u16::from(g) * 257,
                        u16::from(b) * 257,
                    );
                    fg.set_start_index((offset + token.range.start) as u32);
                    fg.set_end_index((offset + token.range.end) as u32);
                    attrs.insert(fg);
                }
                offset += line.len() + 1;
            }
            lbl.set_attributes(Some(&attrs));
        }
    }
    lbl
}

fn scroll_body() -> gtk4::ScrolledWindow {
    gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .min_content_width(1)
        .min_content_height(1)
        .build()
}

impl PreviewPanel {
    fn owns_focus(&self) -> bool {
        self.root
            .root()
            .and_then(|root| gtk4::prelude::RootExt::focus(&root))
            .is_some_and(|widget| widget.is_ancestor(&self.root))
    }

    fn focus_on_first_map(self: &Rc<Self>, relative: bool) {
        let weak = Rc::downgrade(self);
        let first = Cell::new(true);
        self.root.connect_map(move |_| {
            if !first.replace(false) {
                return;
            }
            let weak = weak.clone();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(panel) = weak
                    .upgrade()
                    .filter(|panel| panel.active.get() && panel.root.is_mapped())
                {
                    if relative {
                        panel.directory.grab_focus();
                    } else {
                        panel.confirm.grab_focus();
                    }
                }
            });
        });
    }

    fn new(
        target: ReadTarget,
        remote: Option<RemotePreviewSource>,
        close_preview: impl Fn(&Rc<Self>) + 'static,
    ) -> Rc<Self> {
        let from_terminal = target.is_terminal_reference();
        let path = &target.path;
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        root.add_css_class("local-preview");
        root.set_margin_top(8);
        root.set_margin_bottom(8);
        root.set_margin_start(8);
        root.set_margin_end(8);

        let filename = gtk4::Label::builder()
            .label(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Preview"),
            )
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        filename.add_css_class("local-preview-filename");
        let source_pill = gtk4::Label::new(Some(
            remote
                .as_ref()
                .map(|source| format!("Remote · {}", source.label))
                .as_deref()
                .unwrap_or("Local"),
        ));
        source_pill.add_css_class("local-preview-source-pill");
        source_pill.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        source_pill.set_max_width_chars(16);
        let close = gtk4::Button::with_label("×");
        close.set_tooltip_text(Some("Close preview (Esc)"));
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        header.add_css_class("local-preview-header");
        header.append(&filename);
        header.append(&source_pill);
        header.append(&close);
        let path_label = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::Middle)
            .selectable(true)
            .build();
        path_label.add_css_class("local-preview-path");
        let meta = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        meta.add_css_class("local-preview-meta");
        meta.set_visible(false);

        let relative = !path.is_absolute();
        let approval = scroll_body();
        approval.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let prompt = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        prompt.add_css_class("local-preview-approval");
        prompt.append(&wrapped_label(
            "Confirm that the terminal reference belongs to this computer before reading.",
        ));
        let directory = gtk4::Entry::builder()
            .placeholder_text("Absolute local directory")
            .tooltip_text("Type the directory on this computer.")
            .max_length(4096)
            .width_chars(1)
            .visible(relative)
            .build();
        let prepare = gtk4::Button::with_label("Prepare local target");
        prepare.set_visible(relative);
        prepare.set_sensitive(false);
        let disclosure = wrapped_label("");
        disclosure.set_selectable(true);
        let confirm = gtk4::Button::with_label("Read local file");
        confirm.set_sensitive(!relative);
        prompt.append(&directory);
        prompt.append(&prepare);
        prompt.append(&disclosure);
        prompt.append(&confirm);
        approval.set_child(Some(&prompt));
        approval.set_visible(from_terminal);

        let tools = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(5)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        let reload = gtk4::Button::with_label("Reload");
        reload.set_sensitive(!from_terminal);
        reload.set_tooltip_text(Some("Reload file (Ctrl+R)"));
        let wrap_toggle = gtk4::ToggleButton::with_label("Wrap");
        wrap_toggle.set_tooltip_text(Some("Toggle soft line wrapping"));
        wrap_toggle.set_visible(false);
        let markdown_toggle = gtk4::ToggleButton::with_label("Rendered");
        markdown_toggle.set_tooltip_text(Some("Toggle inert rendered Markdown view"));
        markdown_toggle.set_visible(false);
        let outline_toggle = gtk4::ToggleButton::with_label("Outline");
        outline_toggle.set_tooltip_text(Some("Toggle document outline / symbols"));
        outline_toggle.set_visible(false);
        let copy_path = gtk4::Button::with_label("Copy path");
        let copy_text = gtk4::Button::with_label("Copy text");
        copy_text.set_visible(false);
        let copy_line = gtk4::Button::with_label("Copy line");
        copy_line.set_tooltip_text(Some("Copy the selected line without its line number"));
        copy_line.set_visible(false);
        copy_line.set_sensitive(false);
        copy_path.set_sensitive(false);
        let open_default = gtk4::Button::with_label("Open in default app");
        open_default.set_tooltip_text(Some("Open the original local file (Ctrl+O)"));
        open_default.set_visible(remote.is_none());
        open_default.set_sensitive(false);
        let previous_page = gtk4::Button::from_icon_name("go-previous-symbolic");
        previous_page.set_tooltip_text(Some("Previous page (Alt+PageUp) · First (Alt+Home)"));
        let next_page = gtk4::Button::from_icon_name("go-next-symbolic");
        next_page.set_tooltip_text(Some("Next page (Alt+PageDown) · Last (Alt+End)"));
        let page_number = gtk4::Entry::builder()
            .width_chars(3)
            .max_width_chars(5)
            .max_length(5)
            .input_purpose(gtk4::InputPurpose::Digits)
            .tooltip_text("Jump to page (Ctrl+J, then Enter) · First / last (Alt+Home / Alt+End)")
            .build();
        let page_label = gtk4::Label::new(None);
        let pages = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        pages.set_visible(false);
        pages.append(&previous_page);
        pages.append(&page_number);
        pages.append(&page_label);
        pages.append(&next_page);
        tools.append(&open_default);
        tools.append(&pages);
        tools.append(&reload);
        tools.append(&wrap_toggle);
        tools.append(&markdown_toggle);
        tools.append(&outline_toggle);
        tools.append(&copy_path);
        tools.append(&copy_text);
        tools.append(&copy_line);
        tools.set_visible(!from_terminal);

        let outline_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let outline_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .max_content_height(156)
            .propagate_natural_height(true)
            .child(&outline_box)
            .visible(false)
            .build();
        outline_scroll.add_css_class("local-preview-outline");

        let source_tools = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let line = gtk4::Entry::builder()
            .placeholder_text("Line #")
            .tooltip_text("One-based source line (Ctrl+G)")
            .input_purpose(gtk4::InputPurpose::Digits)
            .max_length(10)
            .width_chars(4)
            .hexpand(true)
            .build();
        let jump = gtk4::Button::with_label("Go");
        jump.set_tooltip_text(Some("Jump to line"));
        source_tools.append(&line);
        source_tools.append(&jump);
        let find = gtk4::ToggleButton::with_label("Find");
        find.set_tooltip_text(Some("Find in file (Ctrl+F)"));
        source_tools.append(&find);
        source_tools.set_visible(false);

        let find_query = gtk4::Entry::builder()
            .placeholder_text("Find in file…")
            .tooltip_text("Search literal text (Enter: next, Shift+Enter: prev, Esc: close)")
            .width_chars(1)
            .max_length(256)
            .hexpand(true)
            .build();
        let find_previous = gtk4::Button::with_label("Prev");
        find_previous.set_tooltip_text(Some("Previous match (Shift+F3)"));
        let find_next = gtk4::Button::with_label("Next");
        find_next.set_tooltip_text(Some("Next match (F3)"));
        let match_case = gtk4::CheckButton::with_label("Aa");
        match_case.set_tooltip_text(Some("Match case"));
        match_case.set_active(true);
        let whole_word = gtk4::CheckButton::with_label("W");
        whole_word.set_tooltip_text(Some("Match whole word"));
        let search_row = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(5)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        search_row.append(&find_previous);
        search_row.append(&find_next);
        search_row.append(&match_case);
        search_row.append(&whole_word);
        let find_count = wrapped_label("");
        find_count.add_css_class("dim-label");
        let find_tools = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        find_tools.append(&find_query);
        find_tools.append(&search_row);
        find_tools.append(&find_count);
        find_tools.set_visible(false);

        let zoom_bar = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(4)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        let zoom_out = gtk4::Button::with_label("−");
        zoom_out.set_tooltip_text(Some("Zoom out"));
        let zoom_labels = ImageZoom::OPTIONS.map(|zoom| zoom.to_string());
        let zoom = gtk4::DropDown::from_strings(&zoom_labels.each_ref().map(String::as_str));
        zoom.set_tooltip_text(Some("Image zoom"));
        zoom.set_hexpand(true);
        let zoom_in = gtk4::Button::with_label("+");
        zoom_in.set_tooltip_text(Some("Zoom in"));
        let checker_toggle = gtk4::ToggleButton::with_label("Grid");
        checker_toggle.set_tooltip_text(Some("Toggle transparency checkerboard"));
        checker_toggle.set_active(true);
        zoom_bar.append(&zoom_out);
        zoom_bar.append(&zoom);
        zoom_bar.append(&zoom_in);
        zoom_bar.append(&checker_toggle);
        zoom_bar.set_visible(false);

        let status = wrapped_label("");
        status.add_css_class("local-preview-status");
        status.set_visible(false);
        let read_status = wrapped_label("");
        read_status.add_css_class("local-preview-banner");
        read_status.set_visible(false);

        let gutter = gtk4::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .can_focus(false)
            .monospace(true)
            .justification(gtk4::Justification::Right)
            .wrap_mode(gtk4::WrapMode::None)
            .left_margin(6)
            .right_margin(6)
            .top_margin(6)
            .bottom_margin(6)
            .build();
        gutter.add_css_class("local-preview-gutter");
        let gutter_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .vexpand(true)
            .child(&gutter)
            .build();

        let text = gtk4::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .monospace(true)
            .wrap_mode(gtk4::WrapMode::None)
            .left_margin(8)
            .right_margin(8)
            .top_margin(6)
            .bottom_margin(6)
            .build();
        text.add_css_class("local-preview-textview");
        let highlight = gtk4::TextTag::builder()
            .paragraph_background_rgba(&gtk4::gdk::RGBA::new(0.24, 0.36, 0.62, 0.34))
            .build();
        let syntax_tags = TokenKind::ALL.map(syntax_tag);
        let table = text.buffer().tag_table();
        let active_match_tag = match_tag(true);
        let match_tag = match_tag(false);
        table.add(&highlight);
        for tag in &syntax_tags {
            table.add(tag);
        }
        table.add(&match_tag);
        table.add(&active_match_tag);

        let source_scroll = scroll_body();
        source_scroll.set_child(Some(&text));
        // The gutter also receives wheel events. Mirror the position in
        // both directions, but keep the independently measured ranges.
        source_scroll
            .vadjustment()
            .bind_property("value", &gutter_scroll.vadjustment(), "value")
            .bidirectional()
            .sync_create()
            .build();
        let source_frame = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        source_frame.add_css_class("local-preview-code-frame");
        source_frame.set_vexpand(true);
        source_frame.append(&gutter_scroll);
        source_frame.append(&source_scroll);

        let markdown_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        markdown_box.add_css_class("local-preview-markdown");
        let markdown_scroll = scroll_body();
        markdown_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        markdown_scroll.set_child(Some(&markdown_box));

        let picture = gtk4::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk4::ContentFit::ScaleDown)
            .build();
        let image_scroll = scroll_body();
        image_scroll.add_css_class("local-preview-image-scroll");
        image_scroll.add_css_class("local-preview-checkerboard");
        image_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Never);
        image_scroll.set_child(Some(&picture));
        let body = gtk4::Stack::builder().vexpand(true).visible(false).build();
        body.add_named(&source_frame, Some("source"));
        body.add_named(&markdown_scroll, Some("markdown"));
        body.add_named(&image_scroll, Some("image"));

        root.append(&header);
        root.append(&path_label);
        root.append(&meta);
        root.append(&status);
        let open_error = wrapped_label("");
        open_error.add_css_class("local-preview-banner");
        open_error.add_css_class("local-preview-banner-error");
        open_error.set_visible(false);
        root.append(&open_error);
        root.append(&approval);
        root.append(&tools);
        // Keep the page buttons under the pointer when the loading banner appears.
        root.append(&read_status);
        root.append(&outline_scroll);
        root.append(&source_tools);
        root.append(&find_tools);
        root.append(&zoom_bar);
        root.append(&body);

        let panel = Rc::new(Self {
            open_default,
            previous_page,
            next_page,
            page_label,
            page_count: Cell::new(1),
            submit_on_load: Cell::new(false),
            page_number,
            open_serial: Cell::new(0),
            open_error,
            page: Cell::new(0),
            requested_page: Cell::new(None),
            codex: target.mode == ReadMode::Codex,
            restore_inspector: RefCell::new(None),
            document: remote.is_none() && target.use_document_reader(),
            page_controls: pages,
            read_approved: Cell::new(!from_terminal),
            root,
            focus_origin: gtk4::glib::WeakRef::new(),
            filename,
            path: path_label,
            meta,
            approval,
            disclosure,
            directory,
            prepare,
            confirm,
            status,
            read_status,
            tools,
            reload,
            wrap_toggle,
            markdown_toggle,
            outline_toggle,
            close: close.clone(),
            copy_path,
            copy_text,
            copy_line,
            outline_scroll,
            outline_box,
            source_tools,
            line,
            find,
            find_tools,
            find_query,
            match_case,
            whole_word,
            find_count,
            find_previous,
            find_next,
            matches: RefCell::new(SourceMatches::default()),
            dense_syntax: RefCell::default(),
            dense_matches: RefCell::default(),
            paint_pending: Cell::new(false),
            cached_source: RefCell::new(String::new()),
            cached_outline: RefCell::new(Vec::new()),
            zoom_bar,
            zoom,
            checker_toggle,
            texture: RefCell::new(None),
            body,
            gutter,
            text,
            markdown_box,
            highlight,
            syntax_tags,
            match_tag,
            active_match_tag,
            picture,
            image_scroll,
            target: RefCell::new((!relative).then(|| target.clone())),
            remote,
            active: Cell::new(true),
            loaded: Cell::new(false),
            loading: Cell::new(false),
            is_markdown: Cell::new(false),
            seek: Cell::new(None),
            pending_scroll: RefCell::new(None),
        });
        for adj in [source_scroll.hadjustment(), source_scroll.vadjustment()] {
            let weak = Rc::downgrade(&panel);
            adj.connect_value_changed(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.queue_dense_paint();
                }
            });
            let weak = Rc::downgrade(&panel);
            adj.connect_changed(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.queue_dense_paint();
                }
            });
        }
        panel.show_path(path);
        if from_terminal && !relative {
            panel.disclosure.set_text(&target.confirmation_target());
        }
        if relative {
            let weak = Rc::downgrade(&panel);
            let reference = target.clone();
            panel.directory.connect_changed(move |entry| {
                if let Some(panel) = weak.upgrade() {
                    let prepared = local_preview_file::selected_local_path(
                        &reference.path,
                        entry.text().as_str(),
                    );
                    panel.prepare.set_sensitive(prepared.is_ok());
                    if let Ok(path) = prepared {
                        let prepared = ReadTarget {
                            path,
                            mode: reference.mode,
                        };
                        panel.disclosure.set_text(&prepared.confirmation_target());
                    } else {
                        panel.disclosure.set_text("");
                    }
                }
            });
            let weak = Rc::downgrade(&panel);
            let reference = target;
            panel.prepare.connect_clicked(move |_| {
                let Some(panel) = weak.upgrade() else {
                    return;
                };
                if panel.target.borrow().is_none() {
                    if let Ok(path) = local_preview_file::selected_local_path(
                        &reference.path,
                        panel.directory.text().as_str(),
                    ) {
                        let prepared = ReadTarget {
                            path,
                            mode: reference.mode,
                        };
                        panel.disclosure.set_text(&prepared.confirmation_target());
                        panel.target.replace(Some(prepared));
                        panel.directory.set_editable(false);
                        panel.prepare.set_sensitive(false);
                        panel.confirm.set_sensitive(true);
                    }
                }
            });
        }

        let weak = Rc::downgrade(&panel);
        panel.open_default.connect_clicked(move |_| {
            let Some(panel) = weak.upgrade().filter(|p| {
                p.active.get()
                    && p.read_approved.get()
                    && p.remote.is_none()
                    && p.open_default.is_mapped()
                    && p.open_default.is_sensitive()
            }) else {
                return;
            };
            if let Some(target) = panel.target.borrow().as_ref() {
                panel.launch_default(&target.path);
            };
        });
        let weak = Rc::downgrade(&panel);
        panel.page_number.connect_activate(move |entry| {
            if let Some(panel) = weak.upgrade() {
                if panel.loading.get() && !panel.loaded.get() && panel.editing_page() {
                    // The real bounds are only available after the first read.
                    panel.submit_on_load.set(true);
                    return;
                }
                let number = entry.text().trim().parse::<usize>().ok();
                if let Some(n) = number.filter(|n| (1..=panel.page_count.get()).contains(n)) {
                    if n - 1 != panel.navigation_page() {
                        panel.request_page(n - 1);
                    }
                    if !panel.loading.get() {
                        panel.reset_page_number();
                    }
                } else {
                    entry.add_css_class("error");
                }
                entry.select_region(0, -1);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.page_number.connect_changed(move |entry| {
            entry.remove_css_class("error");
            if let Some(panel) = weak.upgrade() {
                panel.submit_on_load.set(false);
            }
        });
        let page_focus = gtk4::EventControllerFocus::new();
        let weak = Rc::downgrade(&panel);
        page_focus.connect_enter(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.select_page_number();
            }
        });
        let weak = Rc::downgrade(&panel);
        page_focus.connect_leave(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.submit_on_load.set(false);
                panel.reset_page_number();
            }
        });
        panel.page_number.add_controller(page_focus);
        for (button, direction) in [(&panel.previous_page, -1), (&panel.next_page, 1)] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |button| {
                if let Some(panel) = weak.upgrade().filter(|_| button.is_sensitive()) {
                    if let Some(page) = panel.navigation_page().checked_add_signed(direction) {
                        panel.request_page(page);
                    }
                }
            });
        }
        let close_preview = Rc::new(close_preview);
        let close_click = close_preview.clone();
        let weak = Rc::downgrade(&panel);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                close_click(&panel);
            }
        });
        let weak = Rc::downgrade(&panel);
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let escape_pressed = Rc::new(Cell::new(false));
        let esc = escape_pressed.clone();
        let weak_press = weak.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            if weak_press
                .upgrade()
                .is_some_and(|p| p.page_shortcut(key, mods))
            {
                return gtk4::glib::Propagation::Stop;
            }
            let ctrl = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
            if ctrl {
                if let Some(panel) = weak_press.upgrade() {
                    let has_source = panel.loaded.get() && !panel.cached_source.borrow().is_empty();
                    if matches!(key, gtk4::gdk::Key::f | gtk4::gdk::Key::F) && has_source {
                        if panel.markdown_toggle.is_active() {
                            panel.markdown_toggle.set_active(false);
                        }
                        panel.find.set_active(true);
                        panel.find_query.grab_focus();
                        panel.find_query.select_region(0, -1);
                        return gtk4::glib::Propagation::Stop;
                    }
                    if matches!(key, gtk4::gdk::Key::g | gtk4::gdk::Key::G) && has_source {
                        if panel.markdown_toggle.is_active() {
                            panel.markdown_toggle.set_active(false);
                        }
                        panel.line.grab_focus();
                        panel.line.select_region(0, -1);
                        return gtk4::glib::Propagation::Stop;
                    }
                    if matches!(key, gtk4::gdk::Key::o | gtk4::gdk::Key::O)
                        && mods & gtk4::accelerator_get_default_mod_mask()
                            == gtk4::gdk::ModifierType::CONTROL_MASK
                        && panel.open_default.is_mapped()
                        && panel.open_default.is_sensitive()
                    {
                        panel.open_default.emit_clicked();
                        return gtk4::glib::Propagation::Stop;
                    }
                    if matches!(key, gtk4::gdk::Key::r | gtk4::gdk::Key::R)
                        && panel.reload.is_sensitive()
                    {
                        panel.read();
                        return gtk4::glib::Propagation::Stop;
                    }
                }
            }
            if !ctrl {
                if let Some(panel) = weak_press.upgrade() {
                    if panel.zoom_bar.is_visible()
                        && !panel.editing_page()
                        && !panel.find_query.has_focus()
                        && !panel.line.has_focus()
                    {
                        if matches!(
                            key,
                            gtk4::gdk::Key::plus | gtk4::gdk::Key::equal | gtk4::gdk::Key::KP_Add
                        ) {
                            let current = ImageZoom::OPTIONS
                                .get(panel.zoom.selected() as usize)
                                .copied()
                                .unwrap_or_default();
                            panel.zoom.set_selected(current.zoom_in().index() as u32);
                            return gtk4::glib::Propagation::Stop;
                        }
                        if matches!(key, gtk4::gdk::Key::minus | gtk4::gdk::Key::KP_Subtract) {
                            let current = ImageZoom::OPTIONS
                                .get(panel.zoom.selected() as usize)
                                .copied()
                                .unwrap_or_default();
                            panel.zoom.set_selected(current.zoom_out().index() as u32);
                            return gtk4::glib::Propagation::Stop;
                        }
                        if matches!(key, gtk4::gdk::Key::_0 | gtk4::gdk::Key::KP_0) {
                            panel.zoom.set_selected(ImageZoom::Fit.index() as u32);
                            return gtk4::glib::Propagation::Stop;
                        }
                    }
                }
            }
            if key == gtk4::gdk::Key::F3 {
                if let Some(panel) = weak_press.upgrade() {
                    if panel.find_tools.is_visible() {
                        panel.find_step(shift);
                        return gtk4::glib::Propagation::Stop;
                    }
                }
            }
            if key != gtk4::gdk::Key::Escape {
                return gtk4::glib::Propagation::Proceed;
            }
            if let Some(panel) = weak_press.upgrade() {
                if panel.find.is_active() {
                    panel.find.set_active(false);
                    panel.text.grab_focus();
                    return gtk4::glib::Propagation::Stop;
                }
            }
            esc.set(true);
            gtk4::glib::Propagation::Stop
        });
        keys.connect_key_released(move |_, key, _, _| {
            if key != gtk4::gdk::Key::Escape || !escape_pressed.replace(false) {
                return;
            }
            // The terminal regains focus after the physical key-up, so a
            // held Escape cannot repeat into the terminal after dismissal.
            let weak = weak.clone();
            let close = close_preview.clone();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(panel) = weak.upgrade().filter(|panel| panel.owns_focus()) {
                    close(&panel);
                }
            });
        });
        panel.root.add_controller(keys);
        let find_keys = gtk4::EventControllerKey::new();
        let weak_find = Rc::downgrade(&panel);
        find_keys.connect_key_pressed(move |_, key, _, mods| {
            if matches!(key, gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter)
                && mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
            {
                if let Some(panel) = weak_find.upgrade() {
                    panel.find_step(true);
                    return gtk4::glib::Propagation::Stop;
                }
            }
            gtk4::glib::Propagation::Proceed
        });
        panel.find_query.add_controller(find_keys);
        let text_click = gtk4::GestureClick::new();
        let weak_click = Rc::downgrade(&panel);
        text_click.connect_released(move |_, n_press, x, y| {
            if n_press != 1 {
                return;
            }
            let Some(panel) = weak_click.upgrade() else {
                return;
            };
            if !panel.source_tools.is_visible() || panel.text.buffer().has_selection() {
                return;
            }
            let (_, by) = panel.text.window_to_buffer_coords(
                gtk4::TextWindowType::Widget,
                x as i32,
                y as i32,
            );
            let (iter, _) = panel.text.line_at_y(by);
            let target_line = (iter.line() + 1).max(1) as usize;
            panel.select_source_line(target_line, false);
        });
        panel.text.add_controller(text_click);

        let weak = Rc::downgrade(&panel);
        let gutter_scroll_ref = gutter_scroll.clone();
        panel.wrap_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                // Keep a visible search hit in view through reflow, but do
                // not jump back to it after the reader has scrolled away.
                let visible_hit = panel.matches.borrow().active().filter(|hit| {
                    panel.find_tools.is_visible()
                        && panel
                            .text
                            .buffer()
                            .iter_at_line_index((hit.line - 1) as i32, hit.start as i32)
                            .is_some_and(|it| {
                                panel
                                    .text
                                    .visible_rect()
                                    .intersect(&panel.text.iter_location(&it))
                                    .is_some()
                            })
                });
                let wrap = toggle.is_active();
                panel.text.set_wrap_mode(if wrap {
                    gtk4::WrapMode::WordChar
                } else {
                    gtk4::WrapMode::None
                });
                gutter_scroll_ref.set_visible(!wrap);
                if let Some(hit) = visible_hit {
                    panel.reveal_match(hit);
                }
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.markdown_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                if !panel.is_markdown.get() {
                    return;
                }
                let rendered = toggle.is_active();
                if rendered {
                    panel.ensure_markdown_view();
                    panel.body.set_visible_child_name("markdown");
                    panel.source_tools.set_visible(false);
                    panel.find_tools.set_visible(false);
                    panel.wrap_toggle.set_visible(false);
                } else {
                    panel.body.set_visible_child_name("source");
                    let has_source = panel.text.buffer().char_count() > 0;
                    panel.source_tools.set_visible(has_source);
                    panel
                        .find_tools
                        .set_visible(has_source && panel.find.is_active());
                    panel.wrap_toggle.set_visible(has_source);
                    if panel.find_tools.is_visible() {
                        panel.update_match_tags();
                    }
                }
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.outline_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                panel.outline_scroll.set_visible(toggle.is_active());
                if toggle.is_active() {
                    panel.ensure_outline_view();
                }
            }
        });
        let image_click = gtk4::GestureClick::new();
        let weak_img_click = Rc::downgrade(&panel);
        image_click.connect_released(move |_, n_press, _, _| {
            if n_press != 2 {
                return;
            }
            if let Some(panel) = weak_img_click.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel
                    .zoom
                    .set_selected(current.toggle_fit_actual().index() as u32);
            }
        });
        panel.image_scroll.add_controller(image_click);
        let image_wheel =
            gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        let weak_wheel = Rc::downgrade(&panel);
        image_wheel.connect_scroll(move |ctrl, _, dy| {
            if !ctrl
                .current_event_state()
                .contains(gtk4::gdk::ModifierType::CONTROL_MASK)
            {
                return gtk4::glib::Propagation::Proceed;
            }
            if let Some(panel) = weak_wheel.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                let next = if dy < 0.0 {
                    current.zoom_in()
                } else {
                    current.zoom_out()
                };
                panel.zoom.set_selected(next.index() as u32);
                return gtk4::glib::Propagation::Stop;
            }
            gtk4::glib::Propagation::Proceed
        });
        panel.image_scroll.add_controller(image_wheel);
        let image_drag = gtk4::GestureDrag::new();
        let drag_origin = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        let drag_origin_begin = drag_origin.clone();
        let weak_drag_begin = Rc::downgrade(&panel);
        image_drag.connect_drag_begin(move |_, _, _| {
            if let Some(panel) = weak_drag_begin.upgrade() {
                drag_origin_begin.set((
                    panel.image_scroll.hadjustment().value(),
                    panel.image_scroll.vadjustment().value(),
                ));
            }
        });
        let weak_drag_update = Rc::downgrade(&panel);
        image_drag.connect_drag_update(move |_, dx, dy| {
            if let Some(panel) = weak_drag_update.upgrade() {
                let (ox, oy) = drag_origin.get();
                let hadj = panel.image_scroll.hadjustment();
                let vadj = panel.image_scroll.vadjustment();
                hadj.set_value(
                    (ox - dx).clamp(hadj.lower(), (hadj.upper() - hadj.page_size()).max(0.0)),
                );
                vadj.set_value(
                    (oy - dy).clamp(vadj.lower(), (vadj.upper() - vadj.page_size()).max(0.0)),
                );
            }
        });
        panel.image_scroll.add_controller(image_drag);

        let weak = Rc::downgrade(&panel);
        zoom_out.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel.zoom.set_selected(current.zoom_out().index() as u32);
            }
        });
        let weak = Rc::downgrade(&panel);
        zoom_in.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel.zoom.set_selected(current.zoom_in().index() as u32);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.checker_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                if toggle.is_active() {
                    panel
                        .image_scroll
                        .add_css_class("local-preview-checkerboard");
                } else {
                    panel
                        .image_scroll
                        .remove_css_class("local-preview-checkerboard");
                }
            }
        });
        if panel.codex {
            let focus = close.downgrade();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(button) = focus.upgrade().filter(|button| button.is_mapped()) {
                    button.grab_focus();
                }
            });
        } else if from_terminal {
            panel.focus_on_first_map(relative);
        }
        for button in [&panel.confirm, &panel.reload] {
            let weak = Rc::downgrade(&panel);
            let close = close.clone();
            button.connect_clicked(move |button| {
                if let Some(panel) = weak.upgrade() {
                    let had_focus = button.has_focus();
                    if button == &panel.confirm && button.is_mapped() && button.is_sensitive() {
                        panel.read_approved.set(true);
                    }
                    panel.read();
                    if had_focus && (!button.is_mapped() || !button.is_sensitive()) {
                        close.grab_focus();
                    }
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        jump.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.jump_from_entry();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.line.connect_activate(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.jump_from_entry();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.find.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                panel.find_tools.set_visible(toggle.is_active());
                panel.update_match_tags();
                if toggle.is_active() {
                    panel.find_query.grab_focus();
                }
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.find_query.connect_changed(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.matches.borrow_mut().clear_active();
                panel.update_matches();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.match_case.connect_toggled(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.matches.borrow_mut().clear_active();
                panel.update_matches();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.whole_word.connect_toggled(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.matches.borrow_mut().clear_active();
                panel.update_matches();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.find_query.connect_activate(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.find_step(false);
            }
        });
        for (button, previous) in [(&panel.find_next, false), (&panel.find_previous, true)] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.find_step(previous);
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        panel.copy_path.connect_clicked(move |button| {
            if let Some(panel) = weak.upgrade().filter(|panel| panel.loaded.get()) {
                button.clipboard().set_text(panel.path.text().as_str());
                flash_copied(button, "Copy path");
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.copy_text.connect_clicked(move |button| {
            if let Some(panel) = weak
                .upgrade()
                .filter(|panel| panel.loaded.get() && panel.text.buffer().char_count() > 0)
            {
                let buffer = panel.text.buffer();
                button.clipboard().set_text(
                    buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), true)
                        .as_str(),
                );
                flash_copied(button, "Copy text");
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.copy_line.connect_clicked(move |button| {
            if let Some(line) = weak
                .upgrade()
                .and_then(|panel| panel.selected_source_line())
            {
                button.clipboard().set_text(&line);
                flash_copied(button, "Copy line");
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.zoom.connect_selected_notify(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.resize_image(true);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.picture.connect_scale_factor_notify(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.resize_image(false);
            }
        });
        panel
    }

    fn show_path(&self, path: &Path) {
        let value = display_path(path);
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or(&value);
        self.filename.set_text(name);
        self.filename.set_tooltip_text(Some(&value));
        self.path.set_text(&value);
        self.path.set_tooltip_text(Some(&value));
    }

    fn set_meta_chips(&self, chips: &[(&str, bool)]) {
        while let Some(child) = self.meta.first_child() {
            self.meta.remove(&child);
        }
        for (text, accent) in chips {
            self.meta.append(&build_meta_chip(text, *accent));
        }
        self.meta.set_visible(!chips.is_empty());
    }

    fn queue_dense_paint(self: &Rc<Self>) {
        if self.paint_pending.get()
            || (self.dense_matches.borrow().is_empty() && self.dense_syntax.borrow().is_empty())
        {
            return;
        }
        self.paint_pending.set(true);
        let weak = Rc::downgrade(self);
        self.text.add_tick_callback(move |view, _| {
            if let Some(panel) = weak.upgrade() {
                let rect = view.visible_rect();
                let first = view.line_at_y(rect.y()).0.line();
                let last = view.line_at_y(rect.y() + rect.height() - 1).0.line();
                let visible = first..=last;
                for row in panel.dense_syntax.borrow_mut().iter_mut() {
                    row.refresh(view, &panel.syntax_tags, &visible);
                }
                for row in panel.dense_matches.borrow_mut().iter_mut() {
                    row.refresh(view, std::slice::from_ref(&panel.match_tag), &visible);
                }
                panel.paint_pending.set(false);
            }
            gtk4::glib::ControlFlow::Break
        });
    }

    fn apply_syntax_highlighting(self: &Rc<Self>, source: &str, lang: Language) {
        self.dense_syntax.borrow_mut().clear();
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        for tag in &self.syntax_tags {
            buffer.remove_tag(tag, &start, &end);
        }
        if matches!(lang, Language::Plain) || source.len() > 300_000 {
            return;
        }
        let mut state = LineLexState::default();
        for (row, line) in source.split('\n').enumerate() {
            let tokens = tokenize_line_stateful(line, lang, &mut state);
            let dense = tokens.len() > DENSE_ROW_THRESHOLD;
            let mut spans = Vec::with_capacity(if dense { tokens.len() } else { 0 });
            for token in tokens {
                let tag_idx = match token.kind {
                    TokenKind::Keyword => 0,
                    TokenKind::Type => 1,
                    TokenKind::String => 2,
                    TokenKind::Number => 3,
                    TokenKind::Comment => 4,
                    TokenKind::Meta => 5,
                    TokenKind::Deleted => 6,
                };
                if dense {
                    spans.push((token.range, tag_idx));
                } else if let (Some(s), Some(e)) = (
                    buffer.iter_at_line_index(row as i32, token.range.start as i32),
                    buffer.iter_at_line_index(row as i32, token.range.end as i32),
                ) {
                    buffer.apply_tag(&self.syntax_tags[tag_idx], &s, &e);
                }
            }
            if dense {
                self.dense_syntax.borrow_mut().push(DenseRow {
                    line: row as i32,
                    spans,
                    painted: 0..0,
                });
            }
        }
        self.queue_dense_paint();
    }

    fn update_gutter_numbers(&self, line_count: i32) {
        let count = line_count.max(1) as usize;
        let width = count.to_string().len().max(2);
        // A non-scrolling text view's minimum width alone can clip multi-digit lines.
        let digits = self.gutter.create_pango_layout(Some(&"9".repeat(width)));
        self.gutter.set_width_request(
            self.gutter.left_margin() + digits.pixel_size().0 + self.gutter.right_margin(),
        );
        let buffer = self.gutter.buffer();
        if buffer.char_count() > 0 && buffer.line_count() == line_count {
            return;
        }
        let mut buf = String::with_capacity(count * (width + 1));
        for n in 1..=count {
            if n > 1 {
                buf.push('\n');
            }
            use std::fmt::Write;
            let _ = write!(&mut buf, "{n:>width$}");
        }
        buffer.set_text(&buf);
    }

    // The outline and rendered Markdown belong to the same read-only
    // snapshot. Toggling either view can keep its selection and widgets.
    fn clear_document_views(&self) {
        for container in [&self.outline_box, &self.markdown_box] {
            while let Some(child) = container.first_child() {
                container.remove(&child);
            }
        }
    }

    fn ensure_outline_view(self: &Rc<Self>) {
        if self.outline_box.first_child().is_some() {
            return;
        }
        for item in self.cached_outline.borrow().iter() {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            let title = gtk4::Label::builder()
                .label(&item.label)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            let line_lbl = gtk4::Label::new(Some(&format!(":{}", item.line)));
            line_lbl.add_css_class("local-preview-outline-line");
            row.append(&title);
            row.append(&line_lbl);
            let btn = gtk4::Button::builder().child(&row).build();
            btn.add_css_class("local-preview-outline-item");
            if item.level > 1 {
                btn.set_margin_start(((item.level - 1).min(4) as i32) * 10);
            }
            let weak = Rc::downgrade(self);
            let target_line = item.line;
            btn.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    if panel.markdown_toggle.is_active() {
                        panel.markdown_toggle.set_active(false);
                    }
                    panel.select_source_line(target_line, true);
                }
            });
            self.outline_box.append(&btn);
        }
    }

    fn ensure_markdown_view(&self) {
        if self.markdown_box.first_child().is_some() {
            return;
        }
        let blocks = parse_markdown_blocks(&self.cached_source.borrow());
        for block in blocks {
            match block {
                MdBlock::Heading { level, text } => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class(match level {
                        1 => "local-preview-md-h1",
                        2 => "local-preview-md-h2",
                        _ => "local-preview-md-h3",
                    });
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Paragraph(text) => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Bullet(text) => {
                    let lbl = md_wrapped_label(&format!("•  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Task { checked, text } => {
                    let prefix = if checked { "☑" } else { "☐" };
                    let lbl = md_wrapped_label(&format!("{prefix}  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    if checked {
                        lbl.add_css_class("local-preview-md-task-done");
                    }
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Ordered { marker, text } => {
                    let lbl = md_wrapped_label(&format!("{marker}  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Quote(text) => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class("local-preview-md-quote");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Code { lang, code } => {
                    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                    card.add_css_class("local-preview-md-code");
                    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                    header.add_css_class("local-preview-md-code-header");
                    let lang_lbl = gtk4::Label::builder()
                        .label(if lang.is_empty() {
                            "code"
                        } else {
                            lang.as_str()
                        })
                        .xalign(0.0)
                        .hexpand(true)
                        .build();
                    lang_lbl.add_css_class("local-preview-md-code-lang");
                    let copy_btn = gtk4::Button::with_label("Copy");
                    copy_btn.add_css_class("local-preview-md-copy");
                    let code_lbl = highlighted_code_label(&code, &lang);
                    copy_btn.connect_clicked(move |btn| {
                        btn.clipboard().set_text(&code);
                        flash_copied(btn, "Copy");
                    });
                    header.append(&lang_lbl);
                    header.append(&copy_btn);
                    card.append(&header);
                    let code_scroll = gtk4::ScrolledWindow::builder()
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .hexpand(true)
                        .child(&code_lbl)
                        .build();
                    card.append(&code_scroll);
                    self.markdown_box.append(&card);
                }
                MdBlock::Table { headers, rows } => {
                    let grid = gtk4::Grid::builder()
                        .column_spacing(4)
                        .row_spacing(2)
                        .hexpand(true)
                        .build();
                    grid.add_css_class("local-preview-md-table");
                    for (c, head) in headers.iter().enumerate() {
                        let lbl = md_wrapped_label(head);
                        lbl.add_css_class("local-preview-md-th");
                        grid.attach(&lbl, c as i32, 0, 1, 1);
                    }
                    for (r, row) in rows.iter().enumerate() {
                        for (c, cell) in row.iter().enumerate() {
                            let lbl = md_wrapped_label(cell);
                            lbl.add_css_class("local-preview-md-td");
                            grid.attach(&lbl, c as i32, (r + 1) as i32, 1, 1);
                        }
                    }
                    let table_scroll = gtk4::ScrolledWindow::builder()
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .hexpand(true)
                        .child(&grid)
                        .build();
                    self.markdown_box.append(&table_scroll);
                }
                MdBlock::Rule => {
                    let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
                    self.markdown_box.append(&sep);
                }
            }
        }
    }

    fn show_status(&self, value: &str) {
        self.status.set_text(value);
        self.status.set_visible(!value.is_empty());
    }

    fn show_read_status(&self, value: &str) {
        self.show_read_banner(value, false);
    }

    fn show_read_banner(&self, value: &str, is_error: bool) {
        self.read_status.set_text(value);
        self.read_status.set_visible(!value.is_empty());
        if is_error {
            self.read_status.add_css_class("local-preview-banner-error");
        } else {
            self.read_status
                .remove_css_class("local-preview-banner-error");
        }
    }

    fn selected_line(&self) -> Option<usize> {
        self.seek.get().map(|(line, _)| line)
    }

    fn selected_source_line(&self) -> Option<gtk4::glib::GString> {
        if !self.source_tools.is_visible() {
            return None;
        }
        let buffer = self.text.buffer();
        let line = self.selected_line()?.checked_sub(1)?;
        let start = buffer.iter_at_line(line as i32)?;
        let mut end = start;
        if !start.ends_line() {
            end.forward_to_line_end();
        }
        Some(buffer.text(&start, &end, true))
    }

    fn update_matches(self: &Rc<Self>) {
        let query = self.find_query.text();
        let mut matches = self.matches.borrow_mut();
        // Reloading rendered Markdown still replaces its underlying source.
        // Keep the index current, even while its highlights are hidden.
        if query.is_empty() || self.cached_source.borrow().is_empty() {
            matches.update_with_options("", "", true, false);
        } else {
            let source = self.cached_source.borrow();
            matches.update_with_options(
                source.as_str(),
                query.as_str(),
                self.match_case.is_active(),
                self.whole_word.is_active(),
            );
        }
        drop(matches);
        self.update_match_tags();
    }

    fn tag_occurrence(&self, buffer: &gtk4::TextBuffer, tag: &gtk4::TextTag, hit: Occurrence) {
        let line = (hit.line - 1) as i32;
        if let (Some(start), Some(end)) = (
            buffer.iter_at_line_index(line, hit.start as i32),
            buffer.iter_at_line_index(line, hit.end as i32),
        ) {
            buffer.apply_tag(tag, &start, &end);
        }
    }

    fn update_match_tags(self: &Rc<Self>) {
        self.dense_matches.borrow_mut().clear();
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        buffer.remove_tag(&self.match_tag, &start, &end);
        if self.find_tools.is_visible() {
            let matches = self.matches.borrow();
            for row in matches.hits(None).chunk_by(|a, b| a.line == b.line) {
                // Adjacent matches share a background. Keep their individual
                // byte ranges in SourceMatches for F3 and the active tag.
                let runs = row.chunk_by(|a, b| a.end == b.start).map(|run| Occurrence {
                    end: run.last().unwrap().end,
                    ..run[0]
                });
                if row.len() > DENSE_ROW_THRESHOLD && runs.clone().count() > DENSE_ROW_THRESHOLD {
                    self.dense_matches.borrow_mut().push(DenseRow {
                        line: (row[0].line - 1) as i32,
                        spans: runs.map(|hit| (hit.start..hit.end, 0)).collect(),
                        painted: 0..0,
                    });
                } else {
                    for hit in runs {
                        self.tag_occurrence(&buffer, &self.match_tag, hit);
                    }
                }
            }
            self.queue_dense_paint();
        }
        self.update_active_match();
    }

    // The current line and active match each occupy at most one span.
    // Use GTK's tag index so F3 never requests a document-wide removal.
    // Replacing the buffer clears its tags and needs no cached offsets.
    fn remove_single_span(buffer: &gtk4::TextBuffer, tag: &gtk4::TextTag) {
        let mut start = buffer.start_iter();
        if !start.has_tag(tag) && !start.forward_to_tag_toggle(Some(tag)) {
            return;
        }
        let mut end = start;
        end.forward_to_tag_toggle(Some(tag));
        buffer.remove_tag(tag, &start, &end);
    }

    fn update_active_match(&self) {
        let buffer = self.text.buffer();
        Self::remove_single_span(&buffer, &self.active_match_tag);
        let matches = self.matches.borrow();
        if self.find_tools.is_visible() {
            if let Some(hit) = matches.active() {
                self.tag_occurrence(&buffer, &self.active_match_tag, hit);
            }
        }
        let has_query = !self.find_query.text().is_empty();
        self.find_previous.set_sensitive(!matches.is_empty());
        self.find_next.set_sensitive(!matches.is_empty());
        self.find_count.set_visible(has_query);
        if has_query {
            self.find_count.set_text(&matches.status());
        }
    }

    fn find_step(&self, previous: bool) {
        if !self.active.get() || !self.find_tools.is_visible() {
            return;
        }
        let hit = self
            .matches
            .borrow_mut()
            .step(self.selected_line(), previous);
        if let Some(hit) = hit {
            self.jump_to(hit.line, None, false);
            self.update_active_match();
            self.reveal_match(hit);
        }
    }

    fn reveal_match(&self, hit: Occurrence) {
        self.scroll_to_line(
            (hit.line - 1) as i32,
            HorizontalTarget::MatchStart(hit.start),
            None,
        );
    }

    fn source_is_current(&self) -> bool {
        self.remote
            .as_ref()
            .is_none_or(|source| (source.is_current)())
    }

    fn read(self: &Rc<Self>) {
        self.read_page(self.page.get());
    }

    fn read_page(self: &Rc<Self>, page: usize) {
        if !self.active.get()
            || !self.read_approved.get()
            || self.loading.get()
            || !self.source_is_current()
        {
            return;
        }
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        if READER_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            if self.codex && !self.loaded.get() {
                // A just-retired panel can still be finishing a bounded decode.
                // Retry only while this request owns the visible sidebar.
                self.loading.set(true);
                self.reload.set_sensitive(false);
                self.show_read_status("Waiting for the previous preview…");
                let weak = Rc::downgrade(self);
                gtk4::glib::timeout_add_local_once(Duration::from_millis(100), move || {
                    if let Some(panel) = weak.upgrade().filter(|p| p.active.get()) {
                        panel.loading.set(false);
                        panel.read_page(page);
                    }
                });
            } else {
                self.show_read_status("Another preview is still reading. Try again shortly.");
            }
            return;
        }
        self.loading.set(true);
        // A one-page reload can leave focus on Reload. Move it inside the
        // preview before GTK disables either action and drops its key events.
        if self.reload.is_focus() || self.open_default.is_focus() {
            self.close.grab_focus();
        }
        self.open_default.set_sensitive(false);
        let document = self.document;

        self.approval.set_visible(false);
        self.tools.set_visible(true);
        self.reload.set_sensitive(false);
        let remote_host = self.remote.as_ref().map(|source| source.host.clone());
        self.show_read_status(match (self.loaded.get(), remote_host.is_some()) {
            (true, true) => "Reloading remote file…",
            (false, true) => "Reading remote file…",
            (true, false) => "Reloading local file…",
            (false, false) => "Reading local file…",
        });

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("file-preview".into())
            .spawn(move || {
                struct ReleaseReader;
                impl Drop for ReleaseReader {
                    fn drop(&mut self) {
                        READER_BUSY.store(false, Ordering::Release);
                    }
                }
                let _reader = ReleaseReader;
                if document {
                    let result = load_document(target.path, page);
                    // The UI may start a coalesced follow-up as soon as it receives this.
                    drop(_reader);
                    let _ = tx.send(result);
                    return;
                }
                let result = if matches!(target.mode, ReadMode::LiteralFirst) {
                    reader::read_reference(&target.path)
                } else {
                    let content = match remote_host {
                        Some(host) => reader::read_remote(&host, &target.path),
                        None => read_exact(&target.path),
                    };
                    content.map(|content| LoadedPreview {
                        path: target.path,
                        content,
                        location: target.mode.location(),
                    })
                };
                let _ = tx.send(result.map(PreviewSnapshot::single));
            })
            .is_err()
        {
            READER_BUSY.store(false, Ordering::Release);
            self.finish(Err(std::io::Error::other(
                "Could not start the preview reader",
            )));
            return;
        }

        let weak = Rc::downgrade(self);
        gtk4::glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(panel) = weak
                .upgrade()
                .filter(|panel| panel.active.get() && panel.source_is_current())
            else {
                return gtk4::glib::ControlFlow::Break;
            };
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    return gtk4::glib::ControlFlow::Continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(std::io::Error::other("Preview reader stopped"))
                }
            };
            panel.finish(result);
            gtk4::glib::ControlFlow::Break
        });
    }

    fn launch_default(self: &Rc<Self>, path: &std::path::Path) {
        self.open_error.set_visible(false);
        let serial = self.open_serial.get().wrapping_add(1);
        self.open_serial.set(serial);
        let request = match crate::codex_document::open_default(path) {
            Ok(request) => request,
            Err(error) => {
                self.open_error.set_text(&error);
                self.open_error.set_visible(true);
                return;
            }
        };
        // Some desktops wait for the viewer to close. Don't keep a retired
        // panel alive or let a late result replace a newer launch.
        let weak = Rc::downgrade(self);
        gtk4::glib::spawn_future_local(async move {
            let mut ms = 100;
            loop {
                gtk4::glib::timeout_future(Duration::from_millis(ms)).await;
                let Some(panel) = weak
                    .upgrade()
                    .filter(|p| p.active.get() && p.open_serial.get() == serial)
                else {
                    break;
                };
                if let Some(result) = request.poll() {
                    if let Err(error) = result {
                        panel.open_error.set_text(&error);
                        panel.open_error.set_visible(true);
                    }
                    break;
                }
                ms = (ms * 2).min(2000);
            }
        });
    }

    fn editing_page(&self) -> bool {
        self.page_number
            .delegate()
            .and_downcast::<gtk4::Text>()
            .is_some_and(|text| text.is_focus())
    }

    fn navigation_page(&self) -> usize {
        self.requested_page.get().unwrap_or_else(|| self.page.get())
    }

    fn request_page(self: &Rc<Self>, page: usize) {
        if !self.active.get() || !self.read_approved.get() || page >= self.page_count.get() {
            return;
        }
        if !self.loading.get() {
            self.read_page(page);
        }
        if self.loading.get() {
            self.requested_page.set(Some(page));
            self.update_page_controls(page, self.page_count.get());
            self.show_read_status(&format!("Loading page {}…", page + 1));
        } else {
            // Another panel may have taken the reader between two requests.
            self.update_page_controls(self.page.get(), self.page_count.get());
            self.reset_page_number();
        }
    }

    fn reset_page_number(&self) {
        self.set_page_number(self.navigation_page());
    }

    fn set_page_number(&self, page: usize) {
        let value = (page + 1).to_string();
        // Replacing an unchanged value can clear the primary selection on X11.
        if self.page_number.text().as_str() != value {
            self.page_number.set_text(&value);
        }
        self.page_number.remove_css_class("error");
    }

    fn select_page_number(self: &Rc<Self>) {
        // Wait until GTK has placed the caret and finished the current redraw.
        let weak = Rc::downgrade(self);
        let value = self.page_number.text();
        gtk4::glib::idle_add_local_once(move || {
            if let Some(panel) = weak
                .upgrade()
                .filter(|p| p.active.get() && p.editing_page() && p.page_number.text() == value)
            {
                panel.page_number.select_region(0, -1);
            }
        });
    }

    fn page_shortcut(self: &Rc<Self>, key: gtk4::gdk::Key, mods: gtk4::gdk::ModifierType) -> bool {
        use gtk4::gdk::{Key, ModifierType};
        if !self.active.get() {
            return false;
        }
        let count = self.page_count.get();
        let mods = mods & gtk4::accelerator_get_default_mod_mask();
        let jump = mods == ModifierType::CONTROL_MASK && matches!(key, Key::j | Key::J);
        if jump && self.codex && self.document && self.loading.get() && !self.loaded.get() {
            // Close has the initial focus. Route a fast Ctrl+J, number and
            // Enter into the entry even before the decoder knows the total.
            self.page_label.set_text("/ …");
            self.previous_page.set_sensitive(false);
            self.next_page.set_sensitive(false);
            self.page_controls.set_visible(true);
        } else if count < 2 || !self.page_controls.is_mapped() {
            return false;
        }
        if jump {
            self.submit_on_load.set(false);
            self.page_number.grab_focus();
            self.page_number.select_region(0, -1);
            return true;
        }
        if mods != ModifierType::ALT_MASK {
            return false;
        }
        let page = self.navigation_page();
        let next = match key {
            Key::Home | Key::KP_Home => 0,
            Key::End | Key::KP_End => count - 1,
            Key::Page_Up | Key::KP_Page_Up => page.saturating_sub(1),
            Key::Page_Down | Key::KP_Page_Down => (page + 1).min(count - 1),
            _ => return false,
        };
        self.set_page_number(next);
        if page != next {
            self.request_page(next);
        }
        true
    }

    fn update_page_controls(self: &Rc<Self>, page: usize, pages: usize) {
        // GTK drops focus when the clicked button becomes insensitive at a
        // boundary. Keep Escape and Ctrl+O in this preview, but never steal
        // focus back if the user moved elsewhere during the asynchronous read.
        let at_start = page == 0;
        let at_end = page + 1 == pages;
        let move_focus =
            (at_start && self.previous_page.is_focus()) || (at_end && self.next_page.is_focus());
        let move_focus = move_focus || (pages == 1 && self.editing_page());
        self.page_count.set(pages);
        self.page_number
            .set_width_chars(pages.to_string().len().max(3) as i32);
        // A read can finish while the user is typing a new jump.
        if !self.editing_page() || self.page_number.text().is_empty() {
            self.set_page_number(page);
            if self.editing_page() {
                self.select_page_number();
            }
        }
        self.page_controls.set_visible(pages > 1);
        self.previous_page.set_sensitive(!at_start);
        self.next_page.set_sensitive(!at_end);
        self.page_label.set_text(&format!("/ {pages}"));
        if move_focus {
            if pages == 1 {
                self.reload.grab_focus();
            } else if at_end {
                self.previous_page.grab_focus();
            } else {
                self.next_page.grab_focus();
            }
        }
    }

    fn finish(self: &Rc<Self>, result: std::io::Result<PreviewSnapshot>) {
        let submit = self.submit_on_load.replace(false);
        let requested = self.requested_page.take();
        self.loading.set(false);
        self.reload.set_sensitive(true);
        self.open_default
            .set_sensitive(self.remote.is_none() && self.read_approved.get());
        let PreviewSnapshot {
            preview,
            label,
            page,
            pages,
        } = match result {
            Ok(preview) => preview,
            Err(error) => {
                if requested.is_some() {
                    self.update_page_controls(self.page.get(), self.page_count.get());
                } else if !self.loaded.get() && self.page_controls.is_visible() {
                    self.update_page_controls(0, 1);
                }
                self.reset_page_number();
                let description = match error.kind() {
                    std::io::ErrorKind::NotFound if self.remote.is_none() => {
                        "Local file not found".into()
                    }
                    std::io::ErrorKind::PermissionDenied if self.remote.is_none() => {
                        "Permission denied reading the local file".into()
                    }
                    _ => error.to_string(),
                };
                if self.loaded.get() {
                    self.show_read_banner(
                        &format!("Reload failed. Showing the last preview.\n{description}"),
                        true,
                    );
                } else {
                    self.reload.set_label("Retry");
                    self.show_read_banner(&description, true);
                }
                return;
            }
        };
        // Skip superseded frames. A shortened document may have fallen back
        // to its cover, in which case the old destination is no longer valid.
        if let Some(next) = requested.filter(|&n| n != page && pages >= self.page_count.get()) {
            drop(preview);
            self.request_page(next);
            return;
        }
        if pages < self.page_count.get() {
            self.set_page_number(page);
        }
        let changed_page = self.page.replace(page) != page;
        if changed_page {
            // A match at identical line and byte offsets on another page
            // must not inherit the old page's Find position.
            self.matches.borrow_mut().clear_active();
            self.seek.set(None);
            self.line.set_text("");
            self.image_scroll.vadjustment().set_value(0.0);
            self.image_scroll.hadjustment().set_value(0.0);
        }
        self.update_page_controls(page, pages);
        let previous = self
            .loaded
            .get()
            .then(|| self.body.visible_child_name())
            .flatten();
        self.show_read_status("");
        self.reload.set_label("Reload");
        self.show_path(&preview.path);
        let lang = Language::detect(&preview.path);
        let lang_label = lang.label(&preview.path);
        let ext_upper = preview
            .path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "IMAGE".into());
        self.loaded.set(true);
        self.copy_path.set_sensitive(true);
        self.target.replace(Some(ReadTarget::exact(preview.path)));
        self.body.set_visible(true);
        match preview.content {
            PreviewContent::Text(source) => {
                let same_kind =
                    !changed_page && matches!(previous.as_deref(), Some("source" | "markdown"));
                let buffer = self.text.buffer();
                // This is a read-only buffer. Compare its source directly to
                // avoid extracting another full copy from GTK on every reload.
                let changed = !same_kind || self.cached_source.borrow().as_str() != source;
                let empty = source.is_empty();
                let anchor = if same_kind && changed {
                    let y = self.text.visible_rect().y();
                    let (line, top) = self.text.line_at_y(y);
                    let x = self.text.hadjustment().map_or(0.0, |scroll| scroll.value());
                    // visible_rect uses integer buffer coordinates, excluding
                    // the top margin. Restore in adjustment coordinates so
                    // repeated reloads keep both the margin and subpixel offset.
                    let scroll_y = self.text.vadjustment().map_or(0.0, |scroll| scroll.value());
                    Some((line.line(), x, scroll_y - f64::from(top)))
                } else {
                    None
                };
                self.is_markdown.set(lang.is_markdown());
                self.markdown_toggle
                    .set_visible(lang.is_markdown() && !source.is_empty());
                if !lang.is_markdown() {
                    self.markdown_toggle.set_active(false);
                }
                let showing_md = self.markdown_toggle.is_active() && lang.is_markdown();
                self.body
                    .set_visible_child_name(if showing_md { "markdown" } else { "source" });
                self.zoom_bar.set_visible(false);
                self.texture.replace(None);
                self.picture.set_paintable(None::<&gtk4::gdk::Texture>);
                self.copy_text.set_visible(!source.is_empty());
                self.copy_line.set_visible(!source.is_empty());
                self.copy_line.set_sensitive(false);
                self.wrap_toggle
                    .set_visible(!source.is_empty() && !showing_md);
                self.source_tools
                    .set_visible(!source.is_empty() && !showing_md);
                self.find_tools
                    .set_visible(!source.is_empty() && !showing_md && self.find.is_active());
                let byte_size = format_byte_size(source.len());
                if changed {
                    self.cancel_scroll();
                    self.clear_document_views();
                    let outline = extract_outline(&source, lang);
                    let has_outline = !outline.is_empty();
                    *self.cached_outline.borrow_mut() = outline;
                    self.outline_toggle.set_visible(has_outline);
                    if !has_outline {
                        self.outline_toggle.set_active(false);
                        self.outline_scroll.set_visible(false);
                    } else if self.outline_toggle.is_active() {
                        self.ensure_outline_view();
                    }
                    buffer.set_text(&source);
                    self.apply_syntax_highlighting(&source, lang);
                    *self.cached_source.borrow_mut() = source;
                    self.update_gutter_numbers(buffer.line_count());
                    if showing_md {
                        self.ensure_markdown_view();
                    }
                }
                self.set_meta_chips(&[
                    (
                        if label.is_empty() || label == "Source" {
                            lang_label
                        } else {
                            &label
                        },
                        true,
                    ),
                    (&byte_size, false),
                ]);
                let target = preview
                    .location
                    .map(|location| (location.line, location.column))
                    .or(self.seek.get());
                if empty {
                    self.seek.set(None);
                    self.line.set_text("");
                    self.show_status("Empty file");
                } else if let Some((line, column)) = target {
                    self.jump_to(line, column, !same_kind);
                } else {
                    self.show_status(&format!("{} lines", buffer.line_count()));
                }
                if let Some((line, x, offset)) = anchor.filter(|_| !empty) {
                    self.scroll_to_line(
                        line.min(buffer.line_count() - 1),
                        HorizontalTarget::Offset(x),
                        Some(offset),
                    );
                }
                if changed {
                    self.update_matches();
                }
            }
            PreviewContent::Image(image) => {
                // Hiding the focused Find entry or text view drops GTK key events.
                // Move focus before hiding it, only if the user is still here.
                if matches!(previous.as_deref(), Some("source" | "markdown"))
                    && self.owns_focus()
                    && !self.editing_page()
                    && !self.previous_page.is_focus()
                    && !self.next_page.is_focus()
                {
                    self.close.grab_focus();
                }
                self.find.set_active(false);
                self.is_markdown.set(false);
                self.markdown_toggle.set_active(false);
                self.markdown_toggle.set_visible(false);
                self.outline_toggle.set_active(false);
                self.outline_toggle.set_visible(false);
                self.outline_scroll.set_visible(false);
                self.dense_syntax.borrow_mut().clear();
                self.cached_source.borrow_mut().clear();
                self.cached_outline.borrow_mut().clear();
                self.clear_document_views();
                self.wrap_toggle.set_visible(false);
                self.body.set_visible_child_name("image");
                self.cancel_scroll();
                self.text.buffer().set_text("");
                self.gutter.buffer().set_text("");
                self.copy_text.set_visible(false);
                self.copy_line.set_visible(false);
                self.source_tools.set_visible(false);
                self.find_tools.set_visible(false);
                self.update_matches();
                let dims = format!("{} × {} px", image.width, image.height);
                self.set_meta_chips(&[
                    (if label.is_empty() { &ext_upper } else { &label }, true),
                    (&dims, false),
                ]);
                let bytes = gtk4::glib::Bytes::from_owned(image.pixels);
                let texture = gtk4::gdk::MemoryTexture::new(
                    image.width as i32,
                    image.height as i32,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &bytes,
                    image.width as usize * 4,
                );
                self.texture.replace(Some(texture.upcast()));
                self.zoom_bar.set_visible(true);
                self.resize_image(previous.as_deref() != Some("image"));
                self.show_status(&format!("{} × {} pixels", image.width, image.height));
            }
        }
        if submit && pages > 1 && self.editing_page() {
            self.page_number.emit_activate();
        }
    }

    fn jump_from_entry(&self) {
        if !self.source_tools.is_visible() {
            return;
        }
        match self.line.text().trim().parse() {
            Ok(line) => self.select_source_line(line, true),
            Err(_) => self.show_status("Enter a line number."),
        }
    }

    fn select_source_line(&self, line: usize, reveal: bool) {
        if (1..=self.text.buffer().line_count() as usize).contains(&line) {
            self.cancel_scroll();
            if self.matches.borrow().active().is_some() {
                self.matches.borrow_mut().clear_active();
                self.update_active_match();
            }
        }
        self.jump_to(line, None, reveal);
    }

    fn jump_to(&self, line: usize, column: Option<usize>, reveal: bool) {
        let buffer = self.text.buffer();
        let count = buffer.line_count() as usize;
        let location = match column {
            Some(column) => format!("Line {line}, column {column} (reported)"),
            None => format!("Line {line}"),
        };
        if !(1..=count).contains(&line) {
            self.show_status(&format!(
                "{location} is outside this file. Choose 1–{count}."
            ));
            return;
        }

        if let Some(start) = buffer.iter_at_line((line - 1) as i32) {
            Self::remove_single_span(&buffer, &self.highlight);
            let mut end = start;
            if !end.ends_line() {
                end.forward_to_line_end();
            }
            if !end.is_end() {
                end.forward_char();
            }
            buffer.apply_tag(&self.highlight, &start, &end);
            if reveal {
                self.scroll_to_line(start.line(), HorizontalTarget::Offset(0.0), None);
            }
            self.seek.set(Some((line, column)));
            self.copy_line.set_sensitive(true);
            self.line.set_text(&line.to_string());
            self.show_status(&format!("{location} · {count} lines"));
        }
    }

    fn cancel_scroll(&self) {
        if let Some(callback) = self.pending_scroll.borrow_mut().take() {
            callback.remove();
        }
    }

    fn scroll_to_line(&self, line: i32, target: HorizontalTarget, offset: Option<f64>) {
        self.cancel_scroll();
        let layout = LayoutWait::default();
        let callback = self.text.add_tick_callback(move |view, _| {
            let Some(scroll) = view.vadjustment() else {
                return gtk4::glib::ControlFlow::Break;
            };
            let Some(iter) = view.buffer().iter_at_line(line) else {
                return gtk4::glib::ControlFlow::Break;
            };
            let (y, height) = view.line_yrange(&iter);
            match layout.step(y, height, scroll.upper(), scroll.page_size()) {
                LayoutStep::Retry => return gtk4::glib::ControlFlow::Continue,
                LayoutStep::Stalled => return gtk4::glib::ControlFlow::Break,
                LayoutStep::Ready => {}
            }
            let limit = (scroll.upper() - scroll.page_size()).max(0.0);
            let offset = offset.unwrap_or_else(|| -scroll.page_size() * 0.12);
            // A wrapped source line can be taller than the viewport. Reveal
            // the display row containing the match.
            let (y, x) = match target {
                HorizontalTarget::Offset(x) => (y, x),
                HorizontalTarget::MatchStart(index) => {
                    let Some(hit) = view.buffer().iter_at_line_index(line, index as i32) else {
                        return gtk4::glib::ControlFlow::Break;
                    };
                    let rect = view.iter_location(&hit);
                    (
                        rect.y(),
                        f64::from(rect.x()) - f64::from(view.visible_rect().width()) * 0.2,
                    )
                }
            };
            scroll.set_value((f64::from(y) + offset).clamp(0.0, limit));
            if let Some(horizontal) = view.hadjustment() {
                horizontal.set_value(x.max(0.0));
            }
            gtk4::glib::ControlFlow::Break
        });
        self.pending_scroll.replace(Some(callback));
    }

    fn resize_image(&self, reset_scroll: bool) {
        let texture = self.texture.borrow();
        let Some(texture) = texture.as_ref() else {
            return;
        };
        let zoom = ImageZoom::OPTIONS
            .get(self.zoom.selected() as usize)
            .copied()
            .unwrap_or_default();
        let policy = if zoom == ImageZoom::Fit {
            gtk4::PolicyType::Never
        } else {
            gtk4::PolicyType::Automatic
        };
        self.image_scroll.set_policy(policy, policy);
        self.picture.set_can_shrink(zoom == ImageZoom::Fit);
        let scale = zoom.scale().unwrap_or(1.0) / self.picture.scale_factor().max(1) as f32;
        let width = (texture.width() as f32 * scale).round().max(1.0);
        let height = (texture.height() as f32 * scale).round().max(1.0);
        // The snapshot draws the same texture into a paintable whose intrinsic
        // size is the zoomed size. This also lets GtkPicture shrink below 100%.
        let snapshot = gtk4::Snapshot::new();
        let rect = gtk4::graphene::Rect::new(0.0, 0.0, width, height);
        if zoom.is_pixelated() {
            snapshot.append_scaled_texture(texture, gtk4::gsk::ScalingFilter::Nearest, &rect);
        } else {
            snapshot.append_texture(texture, &rect);
        }
        let paintable = snapshot.to_paintable(Some(&gtk4::graphene::Size::new(width, height)));
        self.picture.set_paintable(paintable.as_ref());
        if reset_scroll {
            self.image_scroll.hadjustment().set_value(0.0);
            self.image_scroll.vadjustment().set_value(0.0);
        }
    }
}

fn display_path(path: &Path) -> String {
    let value = path
        .to_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{:?}", path.as_os_str()));
    jterm_core::review_input::safe_inline_display(&value, 32 * 1024)
}

impl PreviewState {
    fn observe_stack(self: &Rc<Self>, stack: &gtk4::Stack) {
        let state = Rc::downgrade(self);
        stack.connect_visible_child_name_notify(move |stack| {
            if stack.visible_child_name().as_deref() == Some(PAGE) {
                return;
            }
            if let Some(state) = state.upgrade() {
                let retired = state.current.borrow_mut().take();
                if let Some(retired) = retired {
                    retired.active.set(false);
                    retired.cancel_scroll();
                    stack.remove(&retired.root);
                }
            }
        });
    }
}

impl PreviewState {
    fn present(
        self: &Rc<Self>,
        stack: &gtk4::Stack,
        target: ReadTarget,
        remote: Option<RemotePreviewSource>,
    ) -> Rc<PreviewPanel> {
        let from_terminal = target.is_terminal_reference();
        if stack.visible_child_name().as_deref() != Some(PAGE) {
            *self.previous.borrow_mut() = stack
                .visible_child_name()
                .map(|name| name.to_string())
                .unwrap_or_else(|| "overview".into());
        }
        let retired = self.current.borrow_mut().take();
        if let Some(retired) = retired {
            retired.active.set(false);
            retired.cancel_scroll();
            stack.remove(&retired.root);
        }
        let weak_state = Rc::downgrade(self);
        let weak_stack = stack.downgrade();
        let panel = PreviewPanel::new(target, remote, move |panel| {
            if let (Some(state), Some(stack)) = (weak_state.upgrade(), weak_stack.upgrade()) {
                let still_current = state
                    .current
                    .borrow()
                    .as_ref()
                    .is_some_and(|current| Rc::ptr_eq(current, panel));
                if still_current {
                    state.close(&stack);
                }
            }
        });
        stack.add_named(&panel.root, Some(PAGE));
        self.current.replace(Some(panel.clone()));
        stack.set_visible_child_name(PAGE);
        if !from_terminal {
            panel.read();
        }
        panel
    }

    pub(super) fn retire_remote(&self, stack: &gtk4::Stack, force: bool) {
        let retire =
            self.current.borrow().as_ref().is_some_and(|panel| {
                panel.remote.is_some() && (force || !panel.source_is_current())
            });
        if retire {
            self.close(stack);
        }
    }

    fn close(&self, stack: &gtk4::Stack) {
        let retired = self.current.borrow_mut().take();
        if let Some(retired) = retired {
            let focus_origin = retired
                .owns_focus()
                .then(|| retired.focus_origin.upgrade())
                .flatten();
            let previous = self.previous.borrow();
            if stack.child_by_name(&previous).is_some() {
                stack.set_visible_child_name(&previous);
            }
            retired.active.set(false);
            retired.cancel_scroll();
            stack.remove(&retired.root);
            if let Some(restore) = retired.restore_inspector.take() {
                restore();
            }
            if let Some(origin) =
                focus_origin.filter(|origin| origin.is_mapped() && origin.root() == stack.root())
            {
                origin.grab_focus();
            }
        }
    }
}

impl UiState {
    fn show_terminal_file_preview(self: &Rc<Self>, origin: &gtk4::Widget, target: ReadTarget) {
        // Consecutive Codex files share the original pre-preview layout.
        let restore = if target.mode == ReadMode::Codex {
            self.local_preview
                .current
                .borrow()
                .as_ref()
                .and_then(|active| active.restore_inspector.take())
                .or_else(|| super::reference_shell::capture_inspector(self))
        } else {
            None
        };
        let panel = self.local_preview.present(&self.side_stack, target, None);
        panel.restore_inspector.replace(restore);
        panel.focus_origin.set(Some(origin));
        super::reference_shell::sync_inspector(self, true);
    }

    pub(crate) fn preview_file_tree_path(&self, path: PathBuf) {
        self.local_preview
            .present(&self.side_stack, ReadTarget::exact(path), None);
        super::reference_shell::sync_inspector(self, true);
    }

    pub(super) fn preview_remote_file_tree_path(
        &self,
        path: PathBuf,
        host: crate::config::RemoteHost,
        label: String,
        is_current: impl Fn() -> bool + 'static,
    ) {
        let remote = RemotePreviewSource {
            host,
            label,
            is_current: Box::new(is_current),
        };
        self.local_preview
            .present(&self.side_stack, ReadTarget::exact(path), Some(remote));
        super::reference_shell::sync_inspector(self, true);
    }

    pub(crate) fn install_local_source_preview(self: &Rc<Self>) {
        CONVERSATION_PREVIEWS.with(|owners| {
            let mut owners = owners.borrow_mut();
            owners.retain(|owner| owner.strong_count() > 0);
            owners.push(Rc::downgrade(self));
        });
        self.local_preview.observe_stack(&self.side_stack);
        let weak_ui = Rc::downgrade(self);
        let weak_owner = weak_ui.clone();
        crate::link_gesture::install(
            &self.window,
            move |x, y| hit(weak_ui.upgrade()?.window.upcast_ref(), x, y),
            move |(screen, target)| {
                if let Some(ui) = weak_owner.upgrade() {
                    ui.show_terminal_file_preview(&screen, target);
                }
            },
        );
        let weak_ui = Rc::downgrade(self);
        crate::link_gesture::install_ctrl_hover(&self.window, move |x, y| {
            hit(weak_ui.upgrade()?.window.upcast_ref(), x, y).map(|(screen, target)| {
                let label = jterm_core::review_input::safe_inline_display(
                    &target.path.display().to_string(),
                    160,
                );
                (screen, label)
            })
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversation_links_keep_terminal_confirmation_and_path_guards() {
        let path = candidate("/tmp/report.png", true).expect("explicit local reference");
        assert!(ReadTarget::terminal(path, None).is_terminal_reference());
        for raw in [
            "../secret.png",
            "$HOME/key.txt",
            "https://example.test/a.png",
            "a\nb.png",
        ] {
            assert!(candidate(raw, true).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn a_deep_jump_waits_for_progress_but_retires_a_stalled_layout() {
        let wait = LayoutWait::default();
        for y in (0..128_000).step_by(1000) {
            assert_eq!(wait.step(y, 0, f64::from(y), 420.0), LayoutStep::Retry);
        }
        for _ in 0..29 {
            assert_eq!(wait.step(127_000, 0, 127_000.0, 420.0), LayoutStep::Retry);
        }
        assert_eq!(wait.step(128_000, 0, 128_000.0, 420.0), LayoutStep::Retry);
        for _ in 0..29 {
            assert_eq!(wait.step(128_000, 0, 128_000.0, 420.0), LayoutStep::Retry);
        }
        assert_eq!(wait.step(128_000, 0, 128_000.0, 420.0), LayoutStep::Stalled);
    }

    #[test]
    fn first_map_waits_for_the_target_row_to_settle() {
        let wait = LayoutWait::default();
        assert_eq!(wait.step(27980, 20, 32032.0, 0.0), LayoutStep::Retry);
        assert_eq!(wait.step(25493, 20, 29545.0, 46.0), LayoutStep::Retry);
        assert_eq!(wait.step(23783, 17, 27229.0, 46.0), LayoutStep::Retry);
        assert_eq!(wait.step(23783, 17, 27300.0, 46.0), LayoutStep::Ready);
    }

    #[test]
    fn candidates_are_not_remote_uris_or_relative_cwd_guesses() {
        let candidate = |raw| super::candidate(raw, false);
        for name in ["Read Me.md:3:2", "O'Brien.rs:2:3"] {
            assert!(candidate(name).is_none());
            assert_eq!(super::candidate(name, true), Some(PathBuf::from(name)));
        }
        for value in [
            "$HOME.md",
            "../file.md",
            "https://example.test/a.md",
            "a\nb.md",
        ] {
            assert!(super::candidate(value, true).is_none(), "{value:?}");
        }
        for name in ["README.md", "package.json", "App.tsx:12:3"] {
            assert_eq!(
                candidate(name),
                Some(PathBuf::from(name)),
                "exact filename is preserved"
            );
        }
        for rejected in ["ordinary", "example.com", "README.md:notes", "mailto:a.md"] {
            assert!(candidate(rejected).is_none());
        }
        assert_eq!(candidate("src/App.tsx"), Some(PathBuf::from("src/App.tsx")));
        assert_eq!(candidate("./README.md"), Some(PathBuf::from("./README.md")));
        assert!(candidate("src/../secrets").is_none());
        assert!(candidate("~/notes.md").is_none());
        assert!(candidate("$HOME/src/App.tsx").is_none());
        assert!(candidate(r"C:\src/App.tsx").is_none());
        assert_eq!(
            candidate("日本語/src/App.tsx"),
            Some(PathBuf::from("日本語/src/App.tsx"))
        );
        assert_eq!(
            candidate("file:///tmp/source.tsx").unwrap(),
            PathBuf::from("/tmp/source.tsx")
        );
        assert_eq!(
            candidate("file://localhost/tmp/source%20file.md").unwrap(),
            PathBuf::from("/tmp/source file.md")
        );
        for value in [
            "file://remote/tmp/a.md",
            "https://example.com/a.md",
            "../a.md",
            "javascript:alert(1)",
            "file:///tmp/a%0ab.md",
        ] {
            assert!(candidate(value).is_none(), "{value}");
        }
    }
    #[test]
    #[ignore = "requires a GTK display"]
    fn mapped_preview_jumps_reloads_and_retires_the_page() {
        gtk4::init().expect("GTK display");
        let fixture =
            std::env::temp_dir().join(format!("sidebar-preview-mapped-{}", std::process::id()));
        std::fs::create_dir(&fixture).unwrap();
        let path = fixture.join("source.rs");
        let source = (1..=1600)
            .map(|line| match line {
                1399 => "row 1399\u{2029}inline\n".to_owned(),
                1600 => format!("row 1600 {} ROW 1600\n", "x".repeat(220)),
                _ => format!("row {line}\n"),
            })
            .collect::<String>();
        std::fs::write(&path, &source).unwrap();

        let stack = gtk4::Stack::new();
        stack.add_named(&gtk4::Label::new(Some("Files")), Some("files"));
        let state = Rc::new(PreviewState::default());
        state.observe_stack(&stack);
        let window = gtk4::Window::builder()
            .child(&stack)
            .default_width(280)
            .default_height(410)
            .build();
        window.present();
        let wait = |stage: &str, condition: &dyn Fn() -> bool| {
            for _ in 0..400 {
                while gtk4::glib::MainContext::default().iteration(false) {}
                if condition() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("preview did not settle during {stage}");
        };

        let reference = fixture.join("source.rs:1400:3");
        state.present(&stack, ReadTarget::terminal(reference.clone(), None), None);
        let panel = state.current.borrow().as_ref().unwrap().clone();
        assert!(panel.approval.is_visible() && !panel.loading.get());
        assert!(!panel.open_default.is_sensitive());
        assert!(!panel.reload.is_sensitive());
        panel.confirm.emit_clicked();
        let target_visible = || {
            let Some(scroll) = panel.text.vadjustment() else {
                return false;
            };
            let Some(iter) = panel.text.buffer().iter_at_line(1399) else {
                return false;
            };
            let (y, height) = panel.text.line_yrange(&iter);
            panel.loaded.get()
                && scroll.value() > 1000.0
                && f64::from(y) >= scroll.value()
                && f64::from(y + height) <= scroll.value() + scroll.page_size()
        };
        wait("source navigation", &target_visible);
        assert_eq!(panel.line.text(), "1400");
        let digits = panel.gutter.buffer().iter_at_line_offset(1399, 3).unwrap();
        let last_digit = panel.gutter.iter_location(&digits);
        assert!(last_digit.x() + last_digit.width() <= panel.gutter.visible_rect().width());
        // A wheel event over the line numbers scrolls their own viewport.
        // Both it and a subsequent source scroll must move the other side.
        let gutter = panel.gutter.vadjustment().unwrap();
        let source_scroll = panel.text.vadjustment().unwrap();
        wait("line numbers ready", &|| gutter.upper() > 1000.0);
        gutter.set_value(400.0);
        assert_eq!(source_scroll.value(), 400.0);
        source_scroll.set_value(600.0);
        assert_eq!(gutter.value(), 600.0);
        assert_eq!(panel.selected_source_line().unwrap().as_str(), "row 1400");
        let buffer = panel.text.buffer();
        let (start, end) = buffer.bounds();
        assert!(buffer
            .text(&start, &end, true)
            .contains("row 1399\\u{2029}inline"));
        assert_eq!(buffer.line_count(), 1601);
        assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
        assert!(panel.status.text().contains("column 3"));
        assert_eq!(panel.target.borrow().as_ref().unwrap().path, path);

        panel.find.set_active(true);
        panel.find_query.set_text("row 160");
        assert_eq!(panel.find_count.text(), "2 matches");
        panel.match_case.set_active(false);
        assert_eq!(panel.find_count.text(), "3 matches");
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(1600));
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(1600));
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        wait("horizontal match reveal", &|| {
            panel.text.hadjustment().unwrap().value() > 100.0
        });
        assert!(panel.selected_source_line().unwrap().ends_with("ROW 1600"));
        let hit = panel.matches.borrow().active().unwrap();
        assert!(panel
            .text
            .buffer()
            .iter_at_line_index(1599, hit.start as i32)
            .unwrap()
            .has_tag(&panel.active_match_tag));
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(160));
        panel.find_previous.emit_clicked();
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        panel.find.set_active(false);
        panel.jump_to(1400, Some(3), true);
        wait("source navigation after find", &target_visible);

        std::fs::write(&reference, "literal colon filename").unwrap();
        std::fs::remove_file(&path).unwrap();
        panel.reload.emit_clicked();
        assert!(panel.loaded.get() && panel.body.is_visible());
        assert_eq!(panel.text.buffer().line_count(), 1601);
        wait("failed reload", &|| !panel.loading.get());
        assert!(panel
            .read_status
            .text()
            .contains("Showing the last preview"));
        assert_eq!(panel.text.buffer().line_count(), 1601);
        std::fs::write(&path, format!("{source}updated\n")).unwrap();
        let before_reload = source_scroll.value();
        panel.reload.emit_clicked();
        wait("source reload", &|| {
            !panel.loading.get()
                && target_visible()
                && (source_scroll.value() - before_reload).abs() < 0.01
                && (gutter.value() - before_reload).abs() < 0.01
        });
        assert_eq!(panel.target.borrow().as_ref().unwrap().path, path);
        assert_eq!(panel.text.buffer().line_count(), 1602);

        state.present(&stack, ReadTarget::exact(reference), None);
        let exact = state.current.borrow().as_ref().unwrap().clone();
        wait("exact filename read", &|| exact.loaded.get());
        assert_eq!(exact.text.buffer().line_count(), 1);
        assert_eq!(exact.seek.get(), None);
        assert!(!panel.active.get());

        let image_path = fixture.join("sample.png");
        image::RgbaImage::from_pixel(640, 480, image::Rgba([24, 80, 130, 255]))
            .save(&image_path)
            .unwrap();
        state.present(&stack, ReadTarget::exact(image_path), None);
        let image = state.current.borrow().as_ref().unwrap().clone();
        wait("image read and allocation", &|| {
            image.loaded.get() && image.image_scroll.width() > 0
        });
        assert_eq!(window.width(), 280);
        assert_eq!(image.status.text(), "640 × 480 pixels");
        assert_eq!(
            image.image_scroll.hscrollbar_policy(),
            gtk4::PolicyType::Never
        );
        image.zoom.set_selected(1);
        let expected_width = (160.0 / f64::from(image.picture.scale_factor())).round() as i32;
        assert_eq!(
            image.picture.paintable().unwrap().intrinsic_width(),
            expected_width
        );
        image.zoom.set_selected(7);
        wait("image zoom", &|| {
            let scroll = image.image_scroll.hadjustment();
            scroll.upper() > scroll.page_size() + 100.0
        });
        assert_eq!(window.width(), 280);
        state.close(&stack);
        assert!(!image.active.get());
        assert_eq!(stack.visible_child_name().as_deref(), Some("files"));
        assert!(stack.child_by_name(PAGE).is_none());

        let csv = fixture.join("sample.csv");
        std::fs::write(&csv, "item,count\nApple,3").unwrap();
        let doc = state.present(
            &stack,
            ReadTarget {
                path: csv,
                mode: ReadMode::Codex,
            },
            None,
        );
        wait("verified Codex file", &|| {
            doc.loaded.get() && doc.open_default.is_mapped()
        });
        assert!(doc.open_default.is_sensitive());
        assert!(!doc.approval.is_visible());
        assert!(!doc.page_controls.is_visible());
        doc.update_page_controls(0, 2);
        wait("page buttons", &|| doc.next_page.is_mapped());
        let alt = gtk4::gdk::ModifierType::ALT_MASK;
        assert!(!doc.page_shortcut(
            gtk4::gdk::Key::Page_Down,
            alt | gtk4::gdk::ModifierType::SHIFT_MASK
        ));
        assert!(doc.page_shortcut(gtk4::gdk::Key::Page_Up, alt));
        assert!(!doc.loading.get());
        let ctrl = gtk4::gdk::ModifierType::CONTROL_MASK;
        assert!(!doc.page_shortcut(gtk4::gdk::Key::j, ctrl | alt));
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        assert!(doc.editing_page());
        assert_eq!(doc.page_number.selection_bounds(), Some((0, 1)));
        doc.page_number.set_text("0");
        doc.page_number.emit_activate();
        assert!(doc.page_number.has_css_class("error"));
        doc.page_number.set_text("1");
        assert!(!doc.page_number.has_css_class("error"));
        assert!(!doc.loading.get());
        assert!(doc.next_page.grab_focus());
        doc.update_page_controls(1, 2);
        assert!(doc.previous_page.is_focus());
        doc.update_page_controls(0, 2);
        assert!(doc.next_page.is_focus());
        assert!(doc.open_default.grab_focus());
        doc.update_page_controls(1, 2);
        assert!(doc.open_default.is_focus());
        assert!(doc.previous_page.grab_focus());
        doc.update_page_controls(0, 1);
        assert!(doc.reload.is_focus());
        doc.read();
        assert!(doc.close.is_focus());
        wait("reload after shrink", &|| !doc.loading.get());
        assert!(doc.close.is_focus());
        assert!(doc.open_default.grab_focus());
        doc.read();
        assert!(doc.close.is_focus());
        assert!(doc.copy_path.grab_focus());
        wait("reload with focus moved", &|| !doc.loading.get());
        assert!(doc.copy_path.is_focus());
        assert!(!doc.page_shortcut(gtk4::gdk::Key::End, alt));
        assert!(!doc.page_shortcut(gtk4::gdk::Key::j, ctrl));

        // Start the first read again without pumping GTK between the
        // keystrokes. Enter must never activate the focused Close button.
        std::fs::write(
            fixture.join("sample.csv"),
            "item,count\n".to_owned() + &"Apple,3\n".repeat(401),
        )
        .unwrap();
        doc.loaded.set(false);
        doc.close.grab_focus();
        doc.read();
        assert!(doc.loading.get());
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        assert!(doc.editing_page());
        doc.page_number.set_text("2");
        doc.page_number.emit_activate();
        assert!(doc.submit_on_load.get());
        doc.page_number.set_text("3");
        assert!(!doc.submit_on_load.get());
        doc.page_number.emit_activate();
        assert!(doc.close.grab_focus());
        assert!(!doc.submit_on_load.get());
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        doc.page_number.set_text("3");
        doc.page_number.emit_activate();
        wait("jump requested before loading", &|| {
            !doc.loading.get() && doc.page.get() == 2
        });
        assert_eq!(doc.page_number.text().as_str(), "3");
        assert_eq!(window.width(), 280);

        // Do not pump the main loop between gestures. The second request
        // must move relative to the pending destination, not the screen.
        assert_eq!(doc.page_count.get(), 3);
        assert!(doc.close.grab_focus());
        assert!(doc.page_shortcut(gtk4::gdk::Key::Page_Up, alt));
        doc.previous_page.emit_clicked();
        assert_eq!(doc.page.get(), 2);
        assert_eq!(doc.navigation_page(), 0);
        assert!(!doc.previous_page.is_sensitive());
        wait("two rapid previous pages", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 0);
        assert!(doc.requested_page.get().is_none());

        // The first two CSV pages have the same text and match positions.
        doc.find.set_active(true);
        doc.find_query.set_text("Apple");
        doc.find_next.emit_clicked();
        let first = doc.matches.borrow().active().unwrap();
        let first_is_active = || {
            doc.text
                .buffer()
                .iter_at_line_index((first.line - 1) as i32, first.start as i32)
                .unwrap()
                .has_tag(&doc.active_match_tag)
        };
        assert!(first_is_active());

        // A jump back to the visible page cancels queued forward movement.
        // Keep a new, unsubmitted draft intact while the read completes.
        doc.next_page.emit_clicked();
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        assert_eq!(doc.navigation_page(), 2);
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        doc.page_number.set_text("1");
        doc.page_number.emit_activate();
        assert_eq!(doc.navigation_page(), 0);
        doc.page_number.set_text("2");
        wait("reverse page jump", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 0);
        assert_eq!(doc.page_number.text().as_str(), "2");
        assert_eq!(doc.matches.borrow().active(), Some(first));
        assert!(first_is_active());
        doc.page_number.emit_activate();
        wait("submit preserved draft", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 1);
        assert_eq!(doc.matches.borrow().active(), None);
        assert!(!first_is_active());
        doc.find_next.emit_clicked();
        assert_eq!(doc.matches.borrow().active(), Some(first));
        assert!(first_is_active());
        doc.find.set_active(false);

        // A failed read cannot commit a queued page or replay it on retry.
        assert!(doc.close.grab_focus());
        let csv = fixture.join("sample.csv");
        std::fs::remove_file(&csv).unwrap();
        assert!(doc.page_shortcut(gtk4::gdk::Key::Home, alt));
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        wait("missing document", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 1);
        assert!(doc.requested_page.get().is_none());
        assert!(doc.next_page.is_sensitive() && doc.previous_page.is_sensitive());
        assert_eq!(doc.page_number.text().as_str(), "2");
        std::fs::write(&csv, "item,count\nNew,1\n").unwrap();
        doc.read();
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        wait("shrink during navigation", &|| !doc.loading.get());
        assert_eq!((doc.page.get(), doc.page_count.get()), (0, 1));
        assert!(!doc.page_controls.is_visible());
        assert!(doc.requested_page.get().is_none());

        // Going back from a searchable CBZ index must leave Escape in the panel.
        let comic_page = |page, content| {
            doc.finish(Ok(PreviewSnapshot {
                preview: LoadedPreview {
                    path: fixture.join("book.cbz"),
                    content,
                    location: None,
                },
                label: "CBZ".into(),
                page,
                pages: 2,
            }));
        };
        comic_page(1, PreviewContent::Text("sample.png".into()));
        doc.find.set_active(true);
        doc.find_query.set_text("sample");
        wait("CBZ index search", &|| doc.find_query.is_mapped());
        assert!(doc.find_query.grab_focus());
        comic_page(0, read_exact(&fixture.join("sample.png")).unwrap());
        wait("CBZ image", &|| doc.picture.is_mapped());
        assert!(doc.owns_focus() && doc.close.is_focus());
        assert!(!doc.find.is_active() && !doc.find_tools.is_visible());
        assert_eq!(doc.find_query.text().as_str(), "sample");

        let markdown = |source: &str| {
            doc.finish(Ok(PreviewSnapshot::single(LoadedPreview {
                path: fixture.join("notes.md"),
                content: PreviewContent::Text(source.into()),
                location: None,
            })));
        };
        markdown("# First\nsample A\nsample B\n# Last\nsample C");
        doc.find.set_active(true);
        doc.find_next.emit_clicked();
        assert_eq!(doc.selected_line(), Some(2));
        let tagged = |line: i32, tag: &gtk4::TextTag| {
            doc.text
                .buffer()
                .iter_at_line(line - 1)
                .unwrap()
                .has_tag(tag)
        };
        assert!(tagged(2, &doc.active_match_tag));
        doc.select_source_line(5, false);
        assert!(!tagged(2, &doc.active_match_tag));
        assert!(tagged(2, &doc.match_tag));
        assert!(doc.pending_scroll.borrow().is_none());
        doc.find_next.emit_clicked();
        assert_eq!(doc.selected_source_line().unwrap(), "sample C");

        doc.markdown_toggle.set_active(true);
        doc.outline_toggle.set_active(true);
        let heading = doc.markdown_box.first_child().unwrap();
        let first_link = doc.outline_box.first_child().unwrap();
        doc.outline_toggle.set_active(false);
        doc.outline_toggle.set_active(true);
        assert_eq!(doc.outline_box.first_child().as_ref(), Some(&first_link));
        doc.outline_box
            .first_child()
            .unwrap()
            .downcast::<gtk4::Button>()
            .unwrap()
            .emit_clicked();
        assert!(!doc.markdown_toggle.is_active());
        assert_eq!(doc.selected_line(), Some(1));
        assert!(!tagged(5, &doc.active_match_tag));
        doc.find_next.emit_clicked();
        assert_eq!(doc.selected_line(), Some(2));

        doc.markdown_toggle.set_active(true);
        assert_eq!(doc.markdown_box.first_child().as_ref(), Some(&heading));
        markdown("# New\nchanged\nsample D");
        assert!(heading.parent().is_none() && first_link.parent().is_none());
        assert_eq!(
            doc.markdown_box
                .first_child()
                .and_downcast::<gtk4::Label>()
                .unwrap()
                .text(),
            "New"
        );
        doc.markdown_toggle.set_active(false);
        assert_eq!(doc.find_count.text(), "1 match");
        assert!(doc.find_next.is_sensitive());
        assert!(!tagged(2, &doc.active_match_tag));
        assert!(tagged(3, &doc.match_tag));
        doc.find_next.emit_clicked();
        assert_eq!(doc.selected_source_line().unwrap(), "sample D");
        assert!(tagged(3, &doc.active_match_tag));

        // Exercise a span starting at offset zero and one at the very end.
        // The ordinary hit must survive clearing the active one.
        let numbers = doc.gutter.buffer();
        let updates = Rc::new(Cell::new(0));
        let observed = updates.clone();
        let signal = numbers.connect_changed(move |_| observed.set(observed.get() + 1));
        markdown("sample\nother\nsample");
        numbers.disconnect(signal);
        assert_eq!(updates.get(), 0, "the line count did not change");
        assert!(doc.markdown_box.first_child().is_none());
        assert!(doc.outline_box.first_child().is_none());
        doc.find_query.set_text("");
        doc.find_query.set_text("sample");
        doc.select_source_line(1, false);
        doc.find_next.emit_clicked();
        assert!(tagged(1, &doc.active_match_tag));
        assert!(tagged(1, &doc.highlight));
        let removed = Rc::new(Cell::new(0));
        let active = doc.active_match_tag.clone();
        let highlight = doc.highlight.clone();
        let observed = removed.clone();
        let buffer = doc.text.buffer();
        let signal = buffer.connect_remove_tag(move |_, tag, start, end| {
            if tag == &active || tag == &highlight {
                observed.set(observed.get().max(end.offset() - start.offset()));
            }
        });
        doc.find_next.emit_clicked();
        assert!(tagged(3, &doc.active_match_tag));
        assert!(!tagged(1, &doc.active_match_tag));
        assert!(!tagged(1, &doc.highlight));
        assert!(tagged(1, &doc.match_tag));
        doc.find_previous.emit_clicked();
        buffer.disconnect(signal);
        assert_eq!(removed.get(), 7);
        assert!(!tagged(3, &doc.active_match_tag));
        assert!(!tagged(3, &doc.highlight));
        assert!(tagged(1, &doc.active_match_tag));

        // A single logical line with more tags than fit in the viewport.
        // Navigation and copying must still cover the entire source.
        let show_dense = |source: String| {
            doc.finish(Ok(PreviewSnapshot::single(LoadedPreview {
                path: fixture.join("dense.rs"),
                content: PreviewContent::Text(source),
                location: None,
            })));
        };
        let dense = "0,".repeat(1536);
        show_dense(dense.clone());
        doc.find_query.set_text("0");
        let painted = |index| {
            let iter = buffer.iter_at_line_index(0, index).unwrap();
            let pos = doc.text.iter_location(&iter);
            doc.text.visible_rect().contains_point(pos.x(), pos.y())
                && iter.has_tag(&doc.match_tag)
                && iter.has_tag(&doc.syntax_tags[3])
        };
        wait("dense first match", &|| painted(0));
        assert_eq!(doc.find_count.text(), "1536 matches");
        let last = dense.len() as i32 - 2;
        assert!(!buffer
            .iter_at_line_index(0, last)
            .unwrap()
            .has_tag(&doc.match_tag));
        doc.find_previous.emit_clicked();
        wait("dense last match", &|| painted(last));
        assert_eq!(doc.selected_source_line().unwrap().as_str(), dense);
        assert!(!buffer.start_iter().has_tag(&doc.match_tag));
        doc.wrap_toggle.set_active(true);
        wait("wrapped long source", &|| {
            let adj = doc.text.vadjustment().unwrap();
            adj.upper() > 2.0 * adj.page_size()
        });
        doc.find_previous.emit_clicked();
        wait("wrapped match near end", &|| painted(last - 2));
        assert_eq!(doc.find_count.text(), "Match 1535 of 1536");

        // Replacing a page before its next frame must drop old dense ranges.
        doc.find.set_active(false);
        doc.find.set_active(true);
        show_dense("é".repeat(4097));
        assert!(doc.dense_syntax.borrow().is_empty());
        assert!(doc.dense_matches.borrow().is_empty());
        doc.find_query.set_text("é");
        assert_eq!(doc.find_count.text(), "4096+ matches");
        assert!(doc.dense_matches.borrow().is_empty());
        doc.find_next.emit_clicked();
        doc.find_next.emit_clicked();
        assert_eq!(doc.matches.borrow().active().unwrap().start, 2);
        assert!(buffer.start_iter().has_tag(&doc.match_tag));
        assert!(!buffer
            .iter_at_line_index(0, 8192)
            .unwrap()
            .has_tag(&doc.match_tag));

        // Reflow in either direction must use the new gutter width.
        // A hit in the middle cannot rely on clamping to the line end.
        let half = "0,".repeat(1024);
        show_dense(format!("{half}99,{half}"));
        doc.find_query.set_text("99");
        doc.find_next.emit_clicked();
        let middle = half.len() as i32;
        wait("wrapped middle match", &|| painted(middle));
        doc.wrap_toggle.set_active(false);
        wait("same match after unwrapping", &|| {
            doc.text.hadjustment().unwrap().value() > 100.0 && painted(middle)
        });
        doc.wrap_toggle.set_active(true);
        wait("same match after rewrapping", &|| {
            doc.text.vadjustment().unwrap().value() > 100.0 && painted(middle)
        });
        assert_eq!(doc.matches.borrow().active().unwrap().start, half.len());

        state.close(&stack);
        assert!(!doc.active.get());
        window.close();
        std::fs::remove_dir_all(fixture).unwrap();
    }
}
