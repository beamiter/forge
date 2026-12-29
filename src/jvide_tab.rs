//! Draw a compact title only when Pango would clip the public JVide label.
//! The label itself stays intact for search, tooltips and assistive technology.
use gtk::{glib, graphene, pango, prelude::*, subclass::prelude::*};
use gtk4 as gtk;
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

struct Compact {
    marker: pango::Layout,
    file: Option<(i32, pango::Layout)>,
}

// Keep the explanation out of the searchable label. Only the already
// visible title may supply text to the tooltip, never the log or a path.
fn status_tooltip(title: &str, custom: bool) -> Option<String> {
    if custom {
        return None;
    }
    if let Some(dirty) = crate::jvide_title::shell(title) {
        let hint = if dirty {
            "Embedded shell · Unsaved changes in a file"
        } else {
            "Embedded shell"
        };
        return Some(format!("{title}\n{hint}"));
    }
    let (mark, file) = crate::jvide_title::parts(title)?;
    let hint = match mark {
        "[+] " => "Unsaved changes in this file",
        "[*] " => "Unsaved changes in another file",
        "[RO] " => "Read-only file",
        "[E] " => "Terminal error in this file",
        "[W] " => "Terminal warning in this file",
        _ => return None,
    };
    if !crate::jvide_title::public_file(file) {
        return Some("JVide".into());
    }
    Some(format!("{title}\n{hint}"))
}

// Reserve enough space for a short extension when a smaller marker fits.
// At the smallest allocations, preserve the clearest marker that fits alone.
fn marker_for_width(
    mark: &str,
    width: i32,
    reserve: i32,
    measure: impl Fn(&str) -> i32,
) -> Option<(&'static str, i32)> {
    let choices: &[&str] = match mark {
        "[+] " => &["[+]", "+"],
        "[*] " => &["[*]", "*"],
        "[RO] " => &["[RO]", "RO", "R"],
        "[E] " => &["[E]", "E"],
        "[W] " => &["[W]", "W"],
        "[SH]" => &["[SH]", "SH", "S"],
        "[SH*]" => &["[SH*]", "SH*", "S*", "*"],
        _ => return None,
    };
    let mut best = None;
    for &choice in choices {
        let size = measure(choice);
        if size <= width {
            if size + reserve <= width {
                return Some((choice, size));
            }
            best.get_or_insert((choice, size));
        }
    }
    best
}

fn compact(label: &gtk::Label) -> Option<Compact> {
    if !label.get_visible() || label.ellipsize() != pango::EllipsizeMode::Middle {
        return None;
    }
    let full = label.layout();
    if !full.is_ellipsized() {
        return None;
    }
    let title = label.text();
    let (mark, file) = match crate::jvide_title::shell(&title) {
        Some(true) => ("[SH*]", None),
        Some(false) => ("[SH]", None),
        None => {
            let (mark, file) = crate::jvide_title::parts(&title)?;
            if mark.is_empty() || !crate::jvide_title::public_file(file) {
                return None;
            }
            (mark, Some(file))
        }
    };
    let width = full.width();
    let marker = label.create_pango_layout(None);
    let measure = |text: &str| {
        marker.set_text(text);
        marker.size().0
    };
    let Some(file) = file else {
        // Shell titles never carry a filename. Keep the star even at one glyph.
        let (text, _) = marker_for_width(mark, width, 0, measure)?;
        marker.set_text(text);
        return Some(Compact { marker, file: None });
    };
    let gap = measure(" ");
    let ellipsis = measure("…");
    let tail = label.create_pango_layout(Some(file));
    let suffix = file
        .rfind('.')
        .map_or(ellipsis, |i| measure(&format!("…{}", &file[i..])));
    let reserve = gap + suffix.min(tail.size().0);
    let (text, size) = marker_for_width(mark, width, reserve, measure)?;
    marker.set_text(text);
    let offset = size + gap;
    // Give only the basename to Pango. Its leading ellipsis keeps the
    // suffix and never splits a grapheme or consumes the status marker.
    let file = (width - offset >= ellipsis.min(tail.size().0)).then(|| {
        tail.set_width(width - offset);
        tail.set_ellipsize(pango::EllipsizeMode::Start);
        (offset, tail)
    });
    Some(Compact { marker, file })
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TabTitle {
        pub(super) custom: OnceCell<Rc<Cell<bool>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TabTitle {
        const NAME: &'static str = "ForgeJVideTabTitle";
        type Type = super::TabTitle;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for TabTitle {}
    impl BoxImpl for TabTitle {}
    impl WidgetImpl for TabTitle {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let Some(label) = widget.first_child().and_downcast::<gtk::Label>() else {
                return self.parent_snapshot(snapshot);
            };
            let Some(short) = widget.compact_title(&label) else {
                return self.parent_snapshot(snapshot);
            };
            let (x, y) = label.layout_offsets();
            let Some(origin) =
                label.compute_point(&*widget, &graphene::Point::new(x as f32, y as f32))
            else {
                return self.parent_snapshot(snapshot);
            };
            let baseline = label.layout().baseline();
            let paint = |offset: i32, layout: &pango::Layout| {
                let scale = pango::SCALE as f32;
                snapshot.save();
                snapshot.translate(&graphene::Point::new(
                    origin.x() + offset as f32 / scale,
                    origin.y() + (baseline - layout.baseline()) as f32 / scale,
                ));
                snapshot.append_layout(layout, &label.color());
                snapshot.restore();
            };
            paint(0, &short.marker);
            if let Some((offset, tail)) = short.file {
                paint(offset, &tail);
            }
        }
    }
}

glib::wrapper! {
    pub struct TabTitle(ObjectSubclass<imp::TabTitle>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl TabTitle {
    pub(crate) fn new(label: &gtk::Label, custom: &Rc<Cell<bool>>) -> Self {
        let widget: Self = glib::Object::new();
        widget.imp().custom.set(custom.clone()).unwrap();
        // The strip and its sidebar mirror may outlive a rename. Read the
        // shared flag when hovering, even if the user kept the same text.
        let custom = custom.clone();
        label.connect_query_tooltip(move |label, _, _, _, tooltip| {
            let Some(text) = status_tooltip(&label.text(), custom.get()) else {
                return false;
            };
            tooltip.set_text(Some(&text));
            true
        });
        widget.append(label);
        widget
    }

    pub(crate) fn mirror(source: &gtk::Label, label: &gtk::Label) -> gtk::Widget {
        if let Some(title) = source.parent().and_downcast::<Self>() {
            if let Some(custom) = title.imp().custom.get() {
                return Self::new(label, custom).upcast();
            }
        }
        label.clone().upcast()
    }

    fn compact_title(&self, label: &gtk::Label) -> Option<Compact> {
        if self.imp().custom.get().is_some_and(|flag| flag.get()) {
            return None;
        }
        compact(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_help_follows_only_public_automatic_titles() {
        for (marker, hint) in [
            ("[+]", "Unsaved changes in this file"),
            ("[*]", "Unsaved changes in another file"),
            ("[RO]", "Read-only file"),
            ("[E]", "Terminal error in this file"),
            ("[W]", "Terminal warning in this file"),
        ] {
            let title = format!("JVide {marker} · 源码.rs");
            assert_eq!(
                status_tooltip(&title, false),
                Some(format!("{title}\n{hint}"))
            );
            assert_eq!(status_tooltip(&title, true), None);
        }
        for (title, hint) in [
            ("JVide [SH]", "Embedded shell"),
            ("JVide [SH*]", "Embedded shell · Unsaved changes in a file"),
        ] {
            assert_eq!(
                status_tooltip(title, false),
                Some(format!("{title}\n{hint}"))
            );
            assert_eq!(status_tooltip(title, true), None);
        }
        for title in [
            "Private",
            "JVide [SH] · src/file.rs",
            "JVide [sh]",
            "JVide · file",
            "JVide [E] [W] · file",
            "Shell [E] · file",
        ] {
            assert_eq!(status_tooltip(title, false), None);
        }
        for title in ["JVide [E] · .env", "JVide [W] · dir/file"] {
            assert_eq!(status_tooltip(title, false).as_deref(), Some("JVide"));
        }
    }

    #[test]
    fn preserves_extension_before_falling_back_to_marker_only() {
        let fit = |mark, width, reserve| {
            marker_for_width(mark, width, reserve, |text| text.len() as i32).map(|(text, _)| text)
        };
        assert_eq!(fit("[RO] ", 9, 5), Some("[RO]"));
        assert_eq!(fit("[RO] ", 7, 5), Some("RO"));
        assert_eq!(fit("[RO] ", 6, 5), Some("R"));
        assert_eq!(fit("[RO] ", 4, 5), Some("[RO]"));
        assert_eq!(fit("[RO] ", 2, 5), Some("RO"));
        assert_eq!(fit("[RO] ", 1, 5), Some("R"));
        assert_eq!(fit("[+] ", 1, 5), Some("+"));
        assert_eq!(fit("[*] ", 1, 5), Some("*"));
        assert_eq!(fit("[E] ", 8, 5), Some("[E]"));
        assert_eq!(fit("[W] ", 6, 5), Some("W"));
        assert_eq!(fit("[E] ", 1, 5), Some("E"));
        assert_eq!(fit("[W] ", 1, 5), Some("W"));
        assert_eq!(fit("[SH]", 1, 0), Some("S"));
        assert_eq!(fit("[SH*]", 0, 0), None);
        assert_eq!(fit("[SH*]", 1, 0), Some("*"));
        assert_eq!(fit("[SH*]", 2, 0), Some("S*"));
        assert_eq!(fit("[SH*]", 3, 0), Some("SH*"));
        assert_eq!(fit("[+] ", 0, 5), None);
        assert_eq!(fit("", 8, 5), None);
    }

    #[gtk4::test]
    #[ignore = "requires a GTK display"]
    fn narrow_jvide_tabs_preserve_status_and_the_public_label() {
        let label = gtk::Label::new(None);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_hexpand(true);
        label.set_xalign(0.0);
        let custom = Rc::new(Cell::new(false));
        let slot = TabTitle::new(&label, &custom);
        let mirror = gtk::Label::new(None);
        mirror.set_ellipsize(pango::EllipsizeMode::Middle);
        label
            .bind_property("label", &mirror, "label")
            .sync_create()
            .build();
        let sidebar = TabTitle::mirror(&label, &mirror)
            .downcast::<TabTitle>()
            .unwrap();
        // No fallback tooltip in this fixture, so only a status hint handles the query.
        let annotates = |target: &gtk::Label| {
            let tooltip: gtk::Tooltip = glib::Object::new();
            target.emit_by_name::<bool>("query-tooltip", &[&0i32, &0i32, &false, &tooltip])
        };
        let fit = |width| {
            slot.allocate(width, 40, -1, None);
            slot.compact_title(&label)
        };
        let pixels = |text: &str| label.create_pango_layout(Some(text)).pixel_size().0;
        for marker in ["[+]", "[*]", "[RO]", "[E]", "[W]"] {
            let title = format!("JVide {marker} · 订单明细归档记录长文件名.rs");
            label.set_text(&title);
            assert!(annotates(&label) && annotates(&mirror));
            let width = pixels(&format!("{marker} …WW.rs"));
            let short = fit(width).unwrap();
            assert_eq!(short.marker.text(), marker);
            let snapshot = gtk::Snapshot::new();
            slot.imp().snapshot(&snapshot);
            assert!(snapshot.to_node().is_some());
            let (offset, file) = short.file.unwrap();
            assert!(file.is_ellipsized());
            assert!(offset + file.size().0 <= width * pango::SCALE);
            // Pango reports the removed byte range on the ellipsis run.
            let end = file
                .line_readonly(0)
                .unwrap()
                .runs()
                .iter()
                .map(|run| run.item())
                .find(|i| i32::from(i.analysis().flags()) & pango::ANALYSIS_FLAG_IS_ELLIPSIS != 0)
                .map(|i| (i.offset() + i.length()) as usize)
                .unwrap();
            assert!(file.text()[end..].ends_with(".rs"));
            if matches!(marker, "[E]" | "[W]") {
                let letter = &marker[1..2];
                let tiny = fit(pixels(letter)).unwrap();
                assert_eq!(tiny.marker.text(), letter);
                assert!(tiny.file.is_none());
            }
            assert_eq!(label.text(), title);
            assert!(fit(pixels(&title) + 2).is_none());
        }
        for (title, forms) in [
            ("JVide [SH]", &["[SH]", "SH", "S"][..]),
            ("JVide [SH*]", &["[SH*]", "SH*", "S*", "*"][..]),
        ] {
            label.set_text(title);
            assert!(annotates(&label) && annotates(&mirror));
            for &form in forms {
                let short = fit(pixels(form)).unwrap();
                assert_eq!(short.marker.text(), form);
                assert!(short.file.is_none());
            }
            assert_eq!(label.text(), title);
            assert!(fit(pixels(title) + 2).is_none());
        }
        sidebar.allocate(pixels("SH*"), 40, -1, None);
        assert!(sidebar.compact_title(&mirror).is_some());
        custom.set(true);
        assert!(!annotates(&label) && !annotates(&mirror));
        assert!(fit(pixels("SH*")).is_none());
        assert!(sidebar.compact_title(&mirror).is_none());
        custom.set(false);
        assert!(annotates(&label) && annotates(&mirror));
        assert!(fit(pixels("SH*")).is_some());
        label.set_text("Private");
        assert!(!annotates(&label) && !annotates(&mirror));
        assert_eq!(mirror.text(), "Private");
        assert!(fit(20).is_none());
        label.set_text("Shell · something else");
        assert!(fit(20).is_none());
    }
}
