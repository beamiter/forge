//! Inspect a ready window without replacing the current workspace.
use super::UiState;
use crate::state::{self, SavedWindow, SavedWindowId, WindowInspection};
use adw::prelude::*;
use gtk::{gio, glib};
use gtk4 as gtk;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn summary(report: &WindowInspection) -> String {
    let mut text = format!(
        "Tabs {}   ·   Panes {}   ·   Conversation {}",
        report.panes_per_tab.len(),
        report.panes_per_tab.iter().sum::<usize>(),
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

struct Picker {
    windows: RefCell<Vec<SavedWindow>>,
    reviewed: RefCell<Option<SavedWindowId>>,
    busy: Cell<bool>,
    chooser: gtk::DropDown,
    refresh: gtk::Button,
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
        let details = gtk::Label::new(None);
        details.set_xalign(0.0);
        details.set_wrap(true);
        details.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        details.set_vexpand(true);
        details.set_selectable(true);
        body.append(&details);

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
            busy: Cell::new(false),
            chooser,
            refresh,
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
        picker.refresh.connect_clicked(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.reload();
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

    fn ready(&self) -> Option<SavedWindowId> {
        self.selected()
            .filter(|id| !self.busy.get() && self.reviewed.borrow().as_ref() == Some(id))
    }

    fn update(&self, busy: bool, text: &str) {
        self.busy.set(busy);
        self.details.set_text(text);
        self.refresh.set_sensitive(!busy);
        let selected = !busy && self.selected().is_some();
        self.chooser.set_sensitive(selected);
        self.inspect.set_sensitive(selected);
        self.open.set_sensitive(self.ready().is_some());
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
        let rows = gtk::StringList::new(&[]);
        for window in items.iter().flatten() {
            let saved = glib::DateTime::from_unix_local(window.modified_unix_seconds)
                .and_then(|time| time.format("%Y-%m-%d %H:%M:%S"))
                .map(|time| time.to_string())
                .unwrap_or_else(|_| "Time unavailable".into());
            rows.append(&format!("{saved}  ·  {}", window.id.as_str()));
        }
        self.windows.replace(items.unwrap_or_default());
        self.chooser.set_model(Some(&rows));
        self.selection_changed();
        if failed {
            self.update(false, "Could not list saved windows. Try reloading.");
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
        self.reviewed.replace(report.restorable.then_some(id));
        self.update(false, &summary(&report));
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
            .content_height(260)
            .build();
        super::reference_shell::style_workspace_dialog(&dialog);
        let picker = Picker::new(&dialog);
        let weak = Rc::downgrade(&picker);
        let parent = dialog.downgrade();
        let overlay = self.toast_overlay.downgrade();
        picker.open.connect_clicked(move |_| {
            let (Some(picker), Some(dialog)) = (weak.upgrade(), parent.upgrade()) else { return };
            let Some(id) = picker.ready() else { return };
            // The parent owns a different active file. Only the new process
            // may revalidate and atomically claim this exact ID.
            let child = std::env::current_exe().ok().and_then(|exe| {
                gio::Subprocess::newv(
                    &[exe.as_os_str(), "--restore-window".as_ref(), id.as_str().as_ref()],
                    gio::SubprocessFlags::NONE,
                ).ok()
            });
            let Some(child) = child else {
                picker.update(false, "Could not start Forge. Try again or reload the list.");
                return;
            };
            picker.reviewed.take();
            picker.update(true, "Opening window…");
            let overlay = overlay.clone();
            child.wait_check_async(None::<&gio::Cancellable>, move |result| {
                if let (Err(_), Some(overlay)) = (result, overlay.upgrade()) {
                    overlay.add_toast(adw::Toast::new("The saved window process exited with an error. Reload Saved windows to check availability."));
                }
            });
            dialog.close();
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
            restorable: true,
            panes_per_tab: vec![2, 3],
            selected_tab: Some(2),
            omitted_layouts: true,
            conversation: "rejected",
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
        window.panes_per_tab.clear();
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
        let inventory = || {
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
        assert!(!picker.open.is_sensitive());
        picker.inspected(first.clone(), Some(report()));
        assert!(picker.open.is_sensitive());
        assert_eq!(picker.ready().as_ref(), Some(&first));
        picker.chooser.set_selected(1);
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
        picker.inspected(second.clone(), Some(report()));
        assert_eq!(picker.ready(), Some(second));
        picker.set_inventory(Some(inventory()));
        assert!(!picker.open.is_sensitive());
        picker.inspected(picker.selected().unwrap(), None);
        assert!(!picker.open.is_sensitive());
        assert!(picker.details.text().contains("Cannot inspect"));
        picker.set_inventory(Some(vec![]));
        assert!(!picker.inspect.is_sensitive());
        assert!(picker.refresh.is_sensitive());
        picker.set_inventory(None);
        assert!(!picker.open.is_sensitive());
        assert!(picker.details.text().contains("Could not list"));
    }
}
