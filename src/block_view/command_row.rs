//! Keep command width independent of VTE's last allocated grid.
use gtk::{glib, prelude::*, subclass::prelude::*};
use gtk4 as gtk;
use std::cell::{Cell, RefCell};
#[cfg(any(test, forge_legacy_renderer))]
use vte4::{Terminal, TerminalExt};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CommandRow {
        pub content: gtk::Box,
        #[cfg(any(test, forge_legacy_renderer))]
        pub terminal: glib::WeakRef<Terminal>,
        #[cfg(forge_shared_terminal)]
        pub document: RefCell<Option<jterm_gtk_view::FinishedTextView>>,
        #[cfg(forge_shared_terminal)]
        pub document_height: Cell<(i32, i32)>,
        #[cfg(forge_shared_terminal)]
        pub document_resize_pending: Cell<bool>,
        #[cfg(any(test, forge_legacy_renderer))]
        pub columns: Cell<i64>,
        #[cfg(any(test, forge_legacy_renderer))]
        pub command: RefCell<String>,
        pub allocated_width: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CommandRow {
        const NAME: &'static str = "ForgeChatCommandRow";
        type Type = super::CommandRow;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_css_name("box");
        }
    }

    impl ObjectImpl for CommandRow {
        fn constructed(&self) {
            self.parent_constructed();
            self.content.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            if self.content.parent().is_some() {
                self.content.unparent();
            }
        }
    }

    // This outer widget deliberately has no layout manager: GtkBoxLayout
    // would bypass measure() and request VTE's previous full-pane grid again.
    // The inner box still owns native child allocation, focus and hit testing.
    impl WidgetImpl for CommandRow {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            // VTE is a fixed-grid child. Advertising HFW while it still has
            // the preceding grid makes GTK reverse-solve a window minimum
            // from that stale height. Use the last real allocation instead.
            self.content.request_mode()
        }

        // GTK still exposes native terminal padding/borders through this API.
        #[allow(deprecated)]
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let measured = self.content.measure(orientation, for_size);
            #[cfg(any(test, forge_legacy_renderer))]
            if let Some(terminal) = self.terminal.upgrade() {
                if self.columns.get() == 0 {
                    return measured;
                }
                if orientation == gtk::Orientation::Vertical {
                    let cell = terminal.char_width().max(1) as i32;
                    let allocated = self.allocated_width.get();
                    let width = if allocated > 0 { allocated } else { for_size };
                    let other = self
                        .content
                        .measure(gtk::Orientation::Horizontal, -1)
                        .0
                        .saturating_sub(terminal.measure(gtk::Orientation::Horizontal, -1).0);
                    let columns = if width > 0 {
                        self.columns
                            .get()
                            .min(i64::from(((width - other).max(0) / cell).max(2)))
                    } else {
                        self.columns.get()
                    };
                    let rows = super::super::blocks::output_visual_row_count(
                        &self.command.borrow(),
                        columns,
                    );
                    let height = super::super::alt_screen::finished_vte_height_px(
                        rows,
                        terminal.char_height().max(1) as i32,
                    ) + super::super::blocks::terminal_vertical_insets(&terminal);
                    // The asynchronous VTE fit may discover more rows than
                    // the text estimate. The inner box needs its current
                    // minimum before we can measure it at the assigned height.
                    let height = height.max(measured.0);
                    return (height, height, -1, -1);
                }
                // Preserve the prompt chevron and CSS insets, replacing only the
                // terminal's grid-dependent width with the command's text width.
                let (minimum, natural, ..) = terminal.measure(orientation, for_size);
                let style = terminal.style_context();
                let padding = style.padding();
                let border = style.border();
                let insets =
                    i32::from(padding.left() + padding.right() + border.left() + border.right())
                        + terminal.margin_start()
                        + terminal.margin_end();
                let cell = terminal.char_width().max(1) as i32;
                let target = (self.columns.get().min(i32::MAX as i64) as i32)
                    .saturating_mul(cell)
                    .saturating_add(insets);
                let min = measured.0.saturating_sub(minimum) + cell.saturating_mul(2) + insets;
                let nat = measured.1.saturating_sub(natural).saturating_add(target);
                return (min, nat.max(min), -1, -1);
            }
            #[cfg(forge_shared_terminal)]
            if let Some(document) = self.document.borrow().as_ref() {
                if orientation == gtk::Orientation::Horizontal {
                    return (
                        measured.0,
                        // GtkTextView reserves caret space even for read-only
                        // text. Leave room for that pixel and glyph rounding
                        // without increasing the minimum width of a split.
                        measured.1.max(document.natural_width().saturating_add(2)),
                        measured.2,
                        measured.3,
                    );
                }
                // A wrapped TextView can report zero before its first
                // allocation. A heading aligned inside a fixed header
                // needs one measured font row to acquire that allocation.
                let width = if for_size > 0 {
                    for_size
                } else {
                    self.allocated_width.get()
                };
                let (measured_width, measured_height) = self.document_height.get();
                let height = if width == measured_width {
                    measured_height.max(document.line_height())
                } else {
                    document.line_height()
                };
                return (
                    measured.0.max(height),
                    measured.1.max(height),
                    measured.2,
                    measured.3,
                );
            }
            measured
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let width_changed = self.allocated_width.replace(width) != width;
            #[cfg(any(test, forge_legacy_renderer))]
            if width_changed {
                if let Some(terminal) = self.terminal.upgrade() {
                    let cell = terminal.char_width().max(1) as i32;
                    let other = self
                        .content
                        .measure(gtk::Orientation::Horizontal, -1)
                        .0
                        .saturating_sub(terminal.measure(gtk::Orientation::Horizontal, -1).0);
                    let columns = self
                        .columns
                        .get()
                        .min(i64::from(((width - other).max(0) / cell).max(2)));
                    let rows = super::super::blocks::output_visual_row_count(
                        &self.command.borrow(),
                        columns,
                    );
                    // This is a read-only snapshot. Reflow its native grid
                    // before the child box queries the preceding narrow grid.
                    terminal.set_size(columns, rows.max(1));
                }
            }
            // Native snapshot updates also invalidate this cache without a
            // width change. Both dimensions must be measured before allocate.
            self.content.measure(gtk::Orientation::Horizontal, height);
            self.content.measure(gtk::Orientation::Vertical, width);
            self.content.allocate(width, height, baseline, None);
            #[cfg(forge_shared_terminal)]
            if let Some(document) = self.document.borrow().as_ref() {
                let text = document.widget();
                let last = text.iter_location(&text.buffer().end_iter());
                let (_, y) =
                    text.buffer_to_window_coords(gtk::TextWindowType::Widget, last.x(), last.y());
                // GtkTextView may validate wrapping only after allocation.
                // Carry its real final display row into the next HFW request,
                // including the row's existing non-text vertical allocation.
                let required = height
                    .saturating_add(
                        y.saturating_add(last.height())
                            .saturating_sub(text.height()),
                    )
                    .max(document.line_height());
                let next = (width, required);
                if self.document_height.replace(next) != next
                    && !self.document_resize_pending.replace(true)
                {
                    // GTK ignores queue_resize inside size_allocate. Request
                    // renegotiation after this allocation has actually ended.
                    let weak = self.obj().downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(row) = weak.upgrade() {
                            row.imp().document_resize_pending.set(false);
                            row.queue_resize();
                        }
                    });
                }
            }
            if width_changed {
                self.obj().queue_resize();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().snapshot_child(&self.content, snapshot);
        }

        fn focus(&self, direction: gtk::DirectionType) -> bool {
            self.content.child_focus(direction)
        }
    }
}

glib::wrapper! {
    pub struct CommandRow(ObjectSubclass<imp::CommandRow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl CommandRow {
    pub(super) fn new() -> Self {
        glib::Object::new()
    }

    pub(super) fn append(&self, child: &impl IsA<gtk::Widget>) {
        self.imp().content.append(child);
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn append_document(&self, document: &jterm_gtk_view::FinishedTextView) {
        self.imp().document_height.set((0, 0));
        self.imp().document.replace(Some(document.clone()));
        self.append(document.widget());
    }
}

#[cfg(any(test, forge_legacy_renderer))]
pub(super) fn fit(row: &CommandRow, terminal: &Terminal, columns: i64, command: &str) {
    row.imp().terminal.set(Some(terminal));
    row.imp().columns.set(columns.max(2));
    *row.imp().command.borrow_mut() = command.to_owned();
    row.set_halign(gtk::Align::Start);
    row.set_hexpand(false);
    row.set_overflow(gtk::Overflow::Hidden);
    terminal.set_hexpand(false);
    let weak = row.downgrade();
    terminal.connect_char_size_changed(move |_, _, _| {
        if let Some(row) = weak.upgrade() {
            row.queue_resize();
        }
    });
    row.queue_resize();
}
