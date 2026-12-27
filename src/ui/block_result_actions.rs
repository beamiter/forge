//! Keep keyboard and accessibility activation in order with other actions.
//! GtkButton normally schedules clicked after an animation, before ordinary
//! activate handlers run. A changing selection can then retarget a copy. Pointer clicks are unchanged.

use adw::prelude::*;
use gtk::glib;
use gtk4 as gtk;
use libadwaita as adw;

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;

    fn activate_now(button: &gtk::Button) {
        if button.is_mapped() && button.is_sensitive() {
            button.emit_clicked();
        }
    }

    #[derive(Default)]
    pub struct ImmediateButton;

    #[glib::object_subclass]
    impl ObjectSubclass for ImmediateButton {
        const NAME: &'static str = "ForgeBlockResultButton";
        type Type = super::ImmediateButton;
        type ParentType = gtk::Button;
    }

    impl ObjectImpl for ImmediateButton {}
    impl WidgetImpl for ImmediateButton {}
    impl ButtonImpl for ImmediateButton {
        fn activate(&self) {
            activate_now(self.obj().upcast_ref());
        }
    }
}

glib::wrapper! {
    pub struct ImmediateButton(ObjectSubclass<imp::ImmediateButton>)
        @extends gtk::Button, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
}

fn with_label(label: &str) -> gtk::Button {
    let button = glib::Object::new::<ImmediateButton>();
    button.set_label(label);
    button.upcast()
}

pub(super) fn result_action(label: &str, hint: &str, shortcut: Option<&str>) -> gtk::Button {
    let button = with_label(label);
    button.set_sensitive(false);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(hint));
    button.update_property(&[gtk::accessible::Property::Description(hint)]);
    if let Some(shortcut) = shortcut {
        button.update_property(&[gtk::accessible::Property::KeyShortcuts(shortcut)]);
    }
    button
}

pub(super) fn search_is_frontmost(dialog: &adw::Dialog) -> bool {
    let Some(root) = dialog.root() else {
        return false;
    };
    // Libadwaita can leave the underlying dialog mapped, sensitive and
    // focused for the first frame of a stacked review.
    if let Some(window) = root.downcast_ref::<adw::ApplicationWindow>() {
        return window.visible_dialog().as_ref() == Some(dialog);
    }
    if let Some(window) = root.downcast_ref::<adw::Window>() {
        return window.visible_dialog().as_ref() == Some(dialog);
    }
    root.focus().is_some_and(|focus| focus.is_ancestor(dialog))
}

pub(super) fn copied_matches_status(count: usize) -> String {
    match count {
        1 => "Copied 1 displayed match.".to_string(),
        super::CROSS_BLOCK_SEARCH_LIMIT => {
            format!("Copied {count} displayed matches (display limit reached).")
        }
        _ => format!("Copied {count} displayed matches."),
    }
}

pub(super) fn set_announced_status(label: &gtk::Label, message: &str) {
    label.set_text(message);
    label.announce(message, gtk::AccessibleAnnouncementPriority::Medium);
}
