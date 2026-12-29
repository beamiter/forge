//! Follow terminal titles without rebuilding a menu under a pending click.
use gtk4::prelude::*;
use gtk4::{Button, Label, Notebook, Popover, Widget};

/// Preserve the distinguishing filename suffix and the edit marker. Pango
/// fits the public label to the available pixels, including after a resize.
pub(crate) fn title_ellipsis(public: &str) -> gtk4::pango::EllipsizeMode {
    use gtk4::pango::EllipsizeMode;
    if crate::jvide_title::parts(public).is_some() || crate::jvide_title::shell(public).is_some() {
        EllipsizeMode::Middle
    } else {
        EllipsizeMode::End
    }
}

/// A changed page list or a different selected tab invalidates the row
/// targets or check mark. OSC and privacy updates leave both intact.
pub(super) fn dismiss_on_page_change(notebook: &Notebook, popup: &Popover) {
    let popup = popup.downgrade();
    let dismiss = move |_: &Notebook, _: &Widget, _: u32| {
        if let Some(popup) = popup.upgrade().filter(|popup| popup.is_visible()) {
            popup.popdown();
        }
    };
    notebook.connect_page_added(dismiss.clone());
    notebook.connect_page_removed(dismiss.clone());
    notebook.connect_page_reordered(dismiss.clone());
    notebook.connect_switch_page(dismiss);
}

/// Bind only to the public strip label. Never fall back to the raw notebook
/// title, which can still hold a private filename. GTK releases the bindings
/// when the transient button is dropped.
pub(super) fn title_button(source: Option<&Label>, index: u32, selected: bool) -> Button {
    let button = Button::new();
    let title = Label::new(None);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    title.set_max_width_chars(36);
    title.set_xalign(0.0);
    button.set_child(Some(&title));

    let prefix = if selected { "✓  " } else { "" };
    if let Some(source) = source {
        source
            .bind_property("label", &title, "ellipsize")
            .transform_to(|_, text: &str| Some(title_ellipsis(text)))
            .sync_create()
            .build();
        for (target, property, mark) in [
            (title.upcast_ref::<Widget>(), "label", prefix),
            (button.upcast_ref::<Widget>(), "tooltip-text", ""),
        ] {
            source
                .bind_property("label", target, property)
                .transform_to(move |_, text: &str| {
                    let safe = jterm_core::review_input::safe_inline_display(text, 160);
                    Some(format!("{mark}{safe}"))
                })
                .sync_create()
                .build();
        }
    } else {
        let fallback = format!("Terminal {}", index + 1);
        title.set_text(&format!("{prefix}{fallback}"));
        button.set_tooltip_text(Some(&fallback));
    }
    button
}
