//! Inspect a ready window without replacing the current workspace.
use super::UiState;
use crate::state::{self, PaneShape, SavedWindow, SavedWindowId, WindowInspection};
use adw::prelude::*;
use gtk::{gio, glib};
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn summary(report: &WindowInspection) -> String {
    let mut text = format!(
        "Tabs {}   ·   Panes {}   ·   Conversation {}",
        report.tabs.len(),
        report.tabs.iter().map(PaneShape::count).sum::<usize>(),
        report.conversation
    );
    if let Some(tab) = report.selected_tab {
        text.push_str(&format!("\nSelected tab {tab}"));
    }
    if report.omitted_layouts {
        text.push_str("\nSome tab layouts could not be read.");
    }
    if !report.restorable {
        text.push_str("\nNothing in this snapshot can be restored.");
    }
    text
}

/// Split the unit rectangle by descendant pane counts. This keeps every
/// leaf visible even in a chain of 15 splits, unlike halving at each level.
fn pane_rectangles(shape: &PaneShape, bounds: [f64; 4], rects: &mut Vec<[f64; 4]>) {
    let (pair, axis) = match shape {
        PaneShape::Pane => {
            rects.push(bounds);
            return;
        }
        PaneShape::Columns(pair) => (pair, 0),
        PaneShape::Rows(pair) => (pair, 1),
    };
    let mut first = bounds;
    let mut second = bounds;
    let fraction = pair[0].count() as f64 / shape.count() as f64;
    let divider = bounds[axis] + (bounds[axis + 2] - bounds[axis]) * fraction;
    first[axis + 2] = divider;
    second[axis] = divider;
    pane_rectangles(&pair[0], first, rects);
    pane_rectangles(&pair[1], second, rects);
}

/// Rendering data for a single tab. The popup and the large diagram both
/// use the same surviving tab order and geometry, without holding a Picker.
struct PaneDiagram {
    description: String,
    rects: Vec<[f64; 4]>,
}

impl PaneDiagram {
    fn new(tab: u32, shape: &PaneShape) -> Self {
        let mut rects = Vec::with_capacity(shape.count());
        pane_rectangles(shape, [0., 0., 1., 1.], &mut rects);
        Self {
            description: format!("Tab {tab} · {shape}"),
            rects,
        }
    }

    fn show(&self, preview: &gtk::DrawingArea) {
        preview.set_tooltip_text(Some(&self.description));
        preview.update_property(&[gtk::accessible::Property::Label(&self.description)]);
        let rects = self.rects.clone();
        preview.set_draw_func(move |area, cr, width, height| {
            let color = area.color();
            let (r, g, b) = (
                color.red().into(),
                color.green().into(),
                color.blue().into(),
            );
            let (w, h) = (f64::from(width), f64::from(height));
            cr.set_line_width(1.0);
            for &[x, y, right, bottom] in &rects {
                // A 16-way split can leave only two pixels per pane in a
                // thumbnail. Keep a one-pixel gap between adjacent leaves.
                let x = (x * w).round();
                let y = (y * h).round();
                let width = (right * w).round() - x;
                let height = (bottom * h).round() - y;
                let inset = if width.min(height) < 4. { 0.5 } else { 1.5 };
                cr.rectangle(
                    x + inset,
                    y + inset,
                    (width - inset - 1.5).max(0.),
                    (height - inset - 1.5).max(0.),
                );
            }
            cr.set_source_rgba(r, g, b, 0.18);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(r, g, b, 0.92);
            let _ = cr.stroke();
        });
        preview.queue_draw();
    }
}

fn tab_list_factory(report: &WindowInspection) -> gtk::SignalListItemFactory {
    let diagrams: Vec<_> = report
        .tabs
        .iter()
        .enumerate()
        .map(|(index, shape)| PaneDiagram::new(index as u32 + 1, shape))
        .collect();
    let saved = report.selected_tab;
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_bind(move |_, object| {
        let item = object.downcast_ref::<gtk::ListItem>().unwrap();
        let Some(text) = item.item().and_downcast::<gtk::StringObject>() else {
            return;
        };
        // Row zero means "Saved selection", even in an older snapshot
        // where the starting tab is unknown. Never invent a preview for it.
        let position = item.position();
        let index = if position == 0 { saved } else { Some(position) };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let area = gtk::DrawingArea::new();
        area.set_content_width(64);
        area.set_content_height(36);
        area.set_valign(gtk::Align::Center);
        if let Some(diagram) = index
            .and_then(|tab| tab.checked_sub(1))
            .and_then(|i| diagrams.get(i as usize))
        {
            area.set_accessible_role(gtk::AccessibleRole::Img);
            area.add_css_class("accent");
            diagram.show(&area);
        }
        row.append(&area);
        let label = gtk::Label::new(Some(&text.string()));
        if let (0, Some(tab)) = (position, saved) {
            label.set_text(&format!("{} · Tab {tab}", text.string()));
        }
        label.set_xalign(0.);
        label.set_hexpand(true);
        row.append(&label);
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        item.bind_property("selected", &check, "visible")
            .sync_create()
            .build();
        row.append(&check);
        item.set_child(Some(&row));
    });
    factory.connect_unbind(|_, object| {
        object
            .downcast_ref::<gtk::ListItem>()
            .unwrap()
            .set_child(None::<&gtk::Widget>);
    });
    factory
}

struct Picker {
    windows: RefCell<Vec<SavedWindow>>,
    reviewed: RefCell<Option<(SavedWindowId, WindowInspection)>>,
    preview: gtk::DrawingArea,
    busy: Cell<bool>,
    chooser: gtk::DropDown,
    tab_row: gtk::Box,
    tab: gtk::DropDown,
    refresh: gtk::Button,
    copy_id: gtk::Button,
    inspect: gtk::Button,
    open: gtk::Button,
    details: gtk::Label,
}

impl Picker {
    fn new(dialog: &adw::Dialog) -> Rc<Self> {
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh.set_tooltip_text(Some("Reload saved windows"));
        header.pack_start(&refresh);
        let copy_id = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy_id.set_tooltip_text(Some("Copy window ID"));
        copy_id.update_property(&[gtk::accessible::Property::Label("Copy window ID")]);
        header.pack_start(&copy_id);
        toolbar.add_top_bar(&header);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_start(18);
        body.set_margin_end(18);
        body.set_margin_bottom(16);
        let chooser = gtk::DropDown::from_strings(&[]);
        chooser.set_expression(Some(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        )));
        chooser.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
        chooser.set_enable_search(true);
        chooser.update_property(&[gtk::accessible::Property::Label("Saved window")]);
        // IDs can legally be much wider than the window. Bound both the
        // closed button and its popover, keeping the full search string.
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_max_width_chars(40);
            label.set_xalign(0.0);
            item.downcast_ref::<gtk::ListItem>()
                .unwrap()
                .set_child(Some(&label));
        });
        factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            if let (Some(label), Some(text)) = (
                item.child().and_downcast::<gtk::Label>(),
                item.item().and_downcast::<gtk::StringObject>(),
            ) {
                label.set_text(&text.string());
                label.set_tooltip_text(Some(&text.string()));
            }
        });
        chooser.set_factory(Some(&factory));
        body.append(&chooser);
        let summary_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let preview = gtk::DrawingArea::new();
        preview.set_content_width(112);
        preview.set_content_height(64);
        preview.set_valign(gtk::Align::Center);
        preview.set_accessible_role(gtk::AccessibleRole::Img);
        preview.add_css_class("accent");
        preview.set_visible(false);
        summary_row.append(&preview);
        let details = gtk::Label::new(None);
        details.set_hexpand(true);
        details.set_xalign(0.0);
        details.set_wrap(true);
        details.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        details.set_vexpand(true);
        details.set_selectable(true);
        // Keep copy feedback clear of Inspect, Open and the starting tab.
        // A toast over the whole dialog can intercept the next click.
        let toasts = adw::ToastOverlay::new();
        summary_row.append(&details);
        toasts.set_child(Some(&summary_row));
        body.append(&toasts);

        let tab_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        tab_row.set_visible(false);
        let tab = gtk::DropDown::from_strings(&[]);
        tab.set_hexpand(true);
        tab.update_property(&[gtk::accessible::Property::Label("Starting tab")]);
        tab_row.append(&gtk::Label::new(Some("Start on")));
        tab_row.append(&tab);
        body.append(&tab_row);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let inspect = gtk::Button::with_label("Inspect");
        let open = gtk::Button::with_label("Open in New Window");
        open.add_css_class("suggested-action");
        buttons.append(&inspect);
        buttons.append(&open);
        body.append(&buttons);
        toolbar.set_content(Some(&body));
        dialog.set_child(Some(&toolbar));
        let picker = Rc::new(Self {
            windows: RefCell::default(),
            reviewed: RefCell::default(),
            preview,
            busy: Cell::new(false),
            chooser,
            tab_row,
            tab,
            refresh,
            copy_id,
            inspect,
            open,
            details,
        });
        let weak = Rc::downgrade(&picker);
        picker.chooser.connect_selected_notify(move |_| {
            if let Some(picker) = weak.upgrade() {
                if !picker.busy.get() {
                    picker.selection_changed();
                }
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.tab.connect_selected_notify(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.refresh_preview();
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.refresh.connect_clicked(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.reload();
            }
        });
        let weak = Rc::downgrade(&picker);
        let toasts = toasts.downgrade();
        picker.copy_id.connect_clicked(move |button| {
            let Some(picker) = weak.upgrade() else { return };
            if picker.busy.get() {
                return;
            }
            if let Some(id) = picker.selected() {
                button.clipboard().set_text(id.as_str());
                if let Some(toasts) = toasts.upgrade() {
                    toasts.add_toast(
                        adw::Toast::builder()
                            .title("Window ID copied")
                            .timeout(1)
                            .build(),
                    );
                }
            }
        });
        let weak = Rc::downgrade(&picker);
        picker.inspect.connect_clicked(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.inspect_selected();
            }
        });
        picker
    }

    fn selected(&self) -> Option<SavedWindowId> {
        self.windows
            .borrow()
            .get(self.chooser.selected() as usize)
            .map(|w| w.id.clone())
    }

    fn ready(&self) -> Option<(SavedWindowId, String)> {
        let selected = self.selected()?;
        self.reviewed
            .borrow()
            .as_ref()
            .filter(|(id, _)| !self.busy.get() && *id == selected)
            .map(|(id, report)| (id.clone(), report.revision.clone()))
    }

    fn starting_tab(&self) -> Option<u32> {
        // Row zero leaves the snapshot's selection untouched. The remaining
        // rows already use the one-based index from inspection.
        let index = self.tab.selected();
        (self.tab_row.get_visible() && index != 0 && index != gtk::INVALID_LIST_POSITION)
            .then_some(index)
    }

    fn refresh_preview(&self) {
        let diagram = self.reviewed.borrow().as_ref().and_then(|(_, report)| {
            if !report.tabs.iter().any(|tab| tab.count() > 1) {
                return None;
            }
            let tab = self
                .starting_tab()
                .or(report.selected_tab)
                .or_else(|| (report.tabs.len() == 1).then_some(1))?;
            let shape = report.tabs.get(tab.checked_sub(1)? as usize)?;
            Some(PaneDiagram::new(tab, shape))
        });
        self.preview.set_visible(diagram.is_some());
        if let Some(diagram) = diagram {
            diagram.show(&self.preview);
        } else {
            self.preview.unset_draw_func();
            self.preview.set_tooltip_text(None);
        }
    }

    fn update(&self, busy: bool, text: &str) {
        self.busy.set(busy);
        self.details.set_text(text);
        self.refresh.set_sensitive(!busy);
        let selected = !busy && self.selected().is_some();
        self.chooser.set_sensitive(selected);
        self.copy_id.set_sensitive(selected);
        self.inspect.set_sensitive(selected);
        let ready = self.ready().is_some();
        self.open.set_sensitive(ready);
        self.tab.set_sensitive(ready);
        if !self.tab_row.get_visible() || self.reviewed.borrow().is_none() {
            self.tab_row.set_visible(false);
            self.tab
                .set_list_factory(None::<&gtk::SignalListItemFactory>);
        }
        self.refresh_preview();
    }

    fn selection_changed(&self) {
        self.reviewed.take();
        let windows = self.windows.borrow();
        if let Some(window) = windows.get(self.chooser.selected() as usize) {
            self.update(false, &format!(
                "Window {}  ·  {}\nInspect to check the layout before opening. Your current window will stay open.",
                window.id.as_str(), glib::format_size(window.size_bytes)
            ));
        } else {
            self.update(false, "No saved windows available.");
        }
    }

    fn set_inventory(&self, items: Option<Vec<SavedWindow>>) {
        let failed = items.is_none();
        let previous = self.selected();
        let items = items.unwrap_or_default();
        let retained = previous
            .as_ref()
            .and_then(|id| items.iter().position(|window| &window.id == id));
        let rows = gtk::StringList::new(&[]);
        for window in &items {
            let saved = glib::DateTime::from_unix_local(window.modified_unix_seconds)
                .and_then(|time| time.format("%Y-%m-%d %H:%M:%S"))
                .map(|time| time.to_string())
                .unwrap_or_else(|_| "Time unavailable".into());
            rows.append(&format!("{saved}  ·  {}", window.id.as_str()));
        }
        // The row index can move as other windows close. Keep the ID but
        // never carry an old inspection across a reload, even for that ID.
        self.busy.set(true);
        self.windows.replace(items);
        self.chooser.set_model(Some(&rows));
        if let Some(position) = retained {
            self.chooser.set_selected(position as u32);
        }
        self.selection_changed();
        if failed {
            self.update(false, "Could not list saved windows. Try reloading.");
        } else if previous.is_some() && retained.is_none() && self.selected().is_some() {
            self.update(false, "The selected window is no longer available. Showing the newest saved window. Inspect it before opening.");
        }
    }

    fn reload(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        self.reviewed.take();
        self.update(true, "Loading saved windows…");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(state::saved_windows).await;
            if let Some(picker) = weak.upgrade() {
                picker.set_inventory(result.ok().and_then(Result::ok));
            }
        });
    }

    fn inspect_selected(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let Some(id) = self.selected() else { return };
        self.reviewed.take();
        self.update(true, "Inspecting saved window…");
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let request = id.clone();
            let result = gio::spawn_blocking(move || state::inspect_saved_window(&request)).await;
            if let Some(picker) = weak.upgrade() {
                picker.inspected(id, result.ok().and_then(Result::ok));
            }
        });
    }

    fn inspected(&self, id: SavedWindowId, report: Option<WindowInspection>) {
        self.reviewed.take();
        if self.selected().as_ref() != Some(&id) {
            self.selection_changed();
            return;
        }
        let Some(report) = report else {
            self.update(false, "Cannot inspect this snapshot. It may have changed or been opened elsewhere. Reload the list.");
            return;
        };
        let text = summary(&report);
        if report.restorable && report.tabs.len() > 1 {
            let rows = gtk::StringList::new(&["Saved selection"]);
            for (index, shape) in report.tabs.iter().enumerate() {
                let panes = shape.count();
                let unit = if panes == 1 { "pane" } else { "panes" };
                rows.append(&format!("Tab {} · {panes} {unit}", index + 1));
            }
            // Only the popup needs thumbnails. Keep the collapsed control
            // compact and preserve its native keyboard navigation.
            let factory = report
                .tabs
                .iter()
                .any(|tab| tab.count() > 1)
                .then(|| tab_list_factory(&report));
            self.tab.set_list_factory(factory.as_ref());
            self.tab.set_model(Some(&rows));
            self.tab.set_selected(0);
            self.tab_row.set_visible(true);
        } else {
            self.tab_row.set_visible(false);
        }
        self.reviewed
            .replace(report.restorable.then_some((id, report)));
        self.update(false, &text);
    }

    fn confirm_open(&self, request: &(SavedWindowId, String), current: bool) -> bool {
        // Closing the dialog drops its review, including during the check.
        if !self
            .reviewed
            .borrow()
            .as_ref()
            .is_some_and(|(id, report)| *id == request.0 && report.revision == request.1)
        {
            return false;
        }
        if self.selected().as_ref() != Some(&request.0) {
            self.selection_changed();
            return false;
        }
        if !current {
            self.reviewed.take();
            self.update(false, "This saved window changed or is no longer available. Reload the list and inspect the window again.");
            return false;
        }
        true
    }
}

impl UiState {
    pub(super) fn show_saved_windows(&self) {
        if crate::cli::launch_options().safe_mode || std::env::var_os("FORGE_SAFE_MODE").is_some() {
            self.toast_overlay
                .add_toast(adw::Toast::new("Saved windows are disabled in safe mode."));
            return;
        }
        let dialog = adw::Dialog::builder()
            .title("Saved windows")
            .content_width(460)
            .content_height(310)
            .build();
        super::reference_shell::style_workspace_dialog(&dialog);
        let picker = Picker::new(&dialog);
        let weak = Rc::downgrade(&picker);
        let parent = dialog.downgrade();
        let overlay = self.toast_overlay.downgrade();
        picker.open.connect_clicked(move |_| {
            let Some(picker) = weak.upgrade() else { return };
            let Some(request) = picker.ready() else { return };
            let tab = picker.starting_tab().map(|n| n.to_string());
            picker.update(true, "Checking saved window…");
            let weak = weak.clone();
            let parent = parent.clone();
            let overlay = overlay.clone();
            glib::spawn_future_local(async move {
                let (id, revision) = request.clone();
                let current = gio::spawn_blocking(move || state::check_window_revision(&id, &revision))
                    .await;
                let (Some(picker), Some(dialog)) = (weak.upgrade(), parent.upgrade()) else { return };
                if !picker.confirm_open(&request, matches!(current, Ok(Ok(())))) {
                    return;
                }
                let (id, revision) = request;
                // The parent owns a different active file. Only the new process
                // may revalidate and atomically claim this exact ID.
                let child = std::env::current_exe().ok().and_then(|exe| {
                    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
                    launcher.setenv(state::WINDOW_REVIEW_ENV, revision, true);
                    let mut argv = vec![exe.as_os_str(), "--restore-window".as_ref(), id.as_str().as_ref()];
                    if let Some(tab) = tab.as_deref() {
                        argv.push("--restore-tab".as_ref());
                        argv.push(tab.as_ref());
                    }
                    launcher.spawn(&argv).ok()
                });
                let Some(child) = child else {
                    picker.update(false, "Could not start Forge. Try again or reload the list.");
                    return;
                };
                picker.reviewed.take();
                picker.update(true, "Opening window…");
                child.wait_check_async(None::<&gio::Cancellable>, move |result| {
                    if let (Err(_), Some(overlay)) = (result, overlay.upgrade()) {
                        overlay.add_toast(adw::Toast::new("The saved window process exited with an error. Reload Saved windows to check availability."));
                    }
                });
                dialog.close();
            });
        });
        picker.reload();
        dialog.set_focus(Some(&picker.chooser));
        // The dialog is the sole long-lived owner. Tasks and controls keep
        // only weak references so closing never launches a restore.
        dialog.connect_closed(move |_| {
            picker.reviewed.take();
        });
        dialog.present(Some(&self.window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> WindowInspection {
        WindowInspection {
            revision: "fixture".into(),
            restorable: true,
            tabs: vec![
                PaneShape::Rows(Box::new([PaneShape::Pane, PaneShape::Pane])),
                PaneShape::Columns(Box::new([
                    PaneShape::Pane,
                    PaneShape::Rows(Box::new([PaneShape::Pane, PaneShape::Pane])),
                ])),
            ],
            selected_tab: Some(2),
            omitted_layouts: true,
            conversation: "rejected",
        }
    }

    #[test]
    fn preview_preserves_nested_axes_and_each_leaf_of_a_deep_split() {
        let mut rects = Vec::new();
        pane_rectangles(&report().tabs[1], [0., 0., 1., 1.], &mut rects);
        let divider = 1. / 3.;
        assert_eq!(
            rects,
            [
                [0., 0., divider, 1.],
                [divider, 0., 1., 0.5],
                [divider, 0.5, 1., 1.],
            ]
        );
        let mut stack = PaneShape::Pane;
        for _ in 1..16 {
            stack = PaneShape::Rows(Box::new([stack, PaneShape::Pane]));
        }
        rects.clear();
        pane_rectangles(&stack, [0., 0., 112., 64.], &mut rects);
        assert_eq!(rects.len(), 16);
        for (index, rect) in rects.iter().enumerate() {
            let top = (index * 4) as f64;
            assert_eq!(*rect, [0., top, 112., top + 4.]);
        }
    }

    #[test]
    fn summary_includes_partial_layouts_and_conversation_only_windows() {
        let mut window = report();
        let text = summary(&window);
        for expected in [
            "Tabs 2",
            "Panes 5",
            "Selected tab 2",
            "rejected",
            "could not be read",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        window.tabs.clear();
        window.selected_tab = None;
        window.omitted_layouts = false;
        window.conversation = "ready";
        assert_eq!(
            summary(&window),
            "Tabs 0   ·   Panes 0   ·   Conversation ready"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn only_the_inspected_selection_can_be_restored() {
        adw::init().unwrap();
        let dialog = adw::Dialog::new();
        let picker = Picker::new(&dialog);
        assert_eq!(
            picker.chooser.search_match_mode(),
            gtk::StringFilterMatchMode::Substring
        );
        assert!(picker.chooser.expression().is_some());
        let inventory = || -> Vec<SavedWindow> {
            ["1-2-3", "4-5"]
                .map(|id| SavedWindow {
                    id: SavedWindowId::parse(id).unwrap(),
                    modified_unix_seconds: 0,
                    size_bytes: 305,
                })
                .into()
        };
        picker.set_inventory(Some(inventory()));
        let first = picker.selected().unwrap();
        assert_eq!(first.as_str(), "1-2-3");
        assert!(picker.inspect.is_sensitive());
        assert!(picker.copy_id.is_sensitive());
        picker.copy_id.emit_clicked();
        let copied = glib::MainContext::default()
            .block_on(picker.copy_id.clipboard().read_text_future())
            .unwrap();
        assert_eq!(copied.as_deref(), Some("1-2-3"));
        assert!(!picker.open.is_sensitive());
        picker.inspected(first.clone(), Some(report()));
        assert!(picker.open.is_sensitive());
        assert_eq!(picker.ready(), Some((first.clone(), "fixture".into())));
        assert!(picker.tab_row.get_visible());
        let list_factory = picker.tab.list_factory().unwrap().downgrade();
        assert_eq!(picker.starting_tab(), None);
        let description = || picker.preview.tooltip_text();
        assert!(picker.preview.get_visible());
        assert_eq!(
            description().as_deref(),
            Some("Tab 2 · columns(pane, rows(pane, pane))")
        );
        picker.tab.set_selected(1);
        assert_eq!(description().as_deref(), Some("Tab 1 · rows(pane, pane)"));
        picker.tab.set_selected(0);
        assert_eq!(
            description().as_deref(),
            Some("Tab 2 · columns(pane, rows(pane, pane))")
        );
        picker.tab.set_selected(2);
        assert_eq!(picker.starting_tab(), Some(2));
        picker.chooser.set_selected(1);
        assert!(!picker.preview.get_visible() && description().is_none());
        assert!(picker.tab.list_factory().is_none());
        assert!(list_factory.upgrade().is_none());
        assert!(!picker.tab_row.get_visible());
        assert_eq!(picker.starting_tab(), None);
        assert!(picker.ready().is_none());
        assert!(!picker.open.is_sensitive());
        assert!(!picker.details.text().contains("Selected tab"));
        picker.inspected(first, Some(report()));
        assert!(!picker.open.is_sensitive());
        let second = picker.selected().unwrap();
        picker.inspected(
            second.clone(),
            Some(WindowInspection {
                restorable: false,
                ..report()
            }),
        );
        assert!(!picker.open.is_sensitive());
        picker.inspected(
            second.clone(),
            Some(WindowInspection {
                selected_tab: None,
                ..report()
            }),
        );
        assert!(!picker.preview.get_visible());
        picker.tab.set_selected(1);
        assert!(picker.preview.get_visible());
        picker.inspected(second.clone(), Some(report()));
        assert_eq!(picker.ready(), Some((second.clone(), "fixture".into())));
        assert_eq!(picker.starting_tab(), None);
        picker.inspected(
            second.clone(),
            Some(WindowInspection {
                tabs: vec![PaneShape::Columns(Box::new([
                    PaneShape::Pane,
                    PaneShape::Pane,
                ]))],
                selected_tab: None,
                ..report()
            }),
        );
        assert!(!picker.tab_row.get_visible());
        assert_eq!(
            description().as_deref(),
            Some("Tab 1 · columns(pane, pane)")
        );
        picker.inspected(
            second,
            Some(WindowInspection {
                tabs: vec![PaneShape::Pane],
                selected_tab: Some(1),
                ..report()
            }),
        );
        assert!(!picker.tab_row.get_visible());
        assert!(!picker.preview.get_visible());
        assert!(picker.open.is_sensitive());
        picker.set_inventory(Some(inventory()));
        assert!(!picker.open.is_sensitive());
        assert_eq!(picker.selected().unwrap().as_str(), "4-5");
        let mut reordered = inventory();
        reordered.reverse();
        picker.set_inventory(Some(reordered));
        assert_eq!(picker.chooser.selected(), 0);
        assert_eq!(picker.selected().unwrap().as_str(), "4-5");
        picker.inspected(picker.selected().unwrap(), Some(report()));
        let request = picker.ready().unwrap();
        picker.update(true, "Checking…");
        assert!(!picker.copy_id.is_sensitive());
        assert!(!picker.open.is_sensitive());
        assert!(picker.confirm_open(&request, true));
        assert!(!picker.confirm_open(&request, false));
        assert!(!picker.preview.get_visible());
        assert!(picker.refresh.is_sensitive());
        assert!(picker.inspect.is_sensitive());
        assert!(!picker.open.is_sensitive());
        assert!(picker.details.text().contains("changed"));
        // A late success after invalidation cannot launch anything.
        assert!(!picker.confirm_open(&request, true));
        picker.set_inventory(Some(inventory().into_iter().take(1).collect()));
        assert_eq!(picker.selected().unwrap().as_str(), "1-2-3");
        assert!(picker.details.text().contains("no longer available"));
        assert!(!picker.open.is_sensitive());
        picker.inspected(picker.selected().unwrap(), None);
        assert!(!picker.open.is_sensitive());
        assert!(picker.details.text().contains("Cannot inspect"));
        picker.set_inventory(Some(vec![]));
        assert!(!picker.copy_id.is_sensitive());
        assert!(!picker.inspect.is_sensitive());
        assert!(picker.refresh.is_sensitive());
        picker.set_inventory(None);
        assert!(!picker.open.is_sensitive());
        assert!(picker.details.text().contains("Could not list"));
    }
}
