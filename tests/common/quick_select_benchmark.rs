//! Opt-in GTK measurement. Run alone for a meaningful process peak RSS.
use super::{
    interaction_tests::{descendants, wait_for},
    *,
};
use std::{fmt::Write, time::Instant};

#[path = "gtk_benchmark.rs"]
mod metrics;
use metrics::{p95, report};

#[test]
#[ignore = "run make benchmark-quick-select on Linux with Xvfb"]
fn mapped_filter_latency() {
    let (mut grid, mut history) = (String::new(), String::new());
    let prefix = "module/".repeat(134);
    // The scanner visits newest lines first. Keep the row IDs predictable
    // without deriving the expected hits from the filter under measurement.
    for n in (0..64).rev() {
        let host = n % 2;
        writeln!(
            grid,
            "https://api{host}.example.org/{prefix}src/ui/{n}.rs#L7C2-L9C4"
        )
        .unwrap();
        writeln!(history, "./{prefix}历史/module-{n}.rs:7:{}", 2 + n % 2).unwrap();
    }
    let mut picker = QuickSelect::new();
    picker.scan(&grid);
    picker.scan_archive(&history, std::iter::empty());
    assert_eq!(picker.len(), 128);
    assert!(!picker.is_limited());
    let filters: [(&str, Vec<i32>); 4] = [
        ("host:api1.example.org", (1..64).step_by(2).collect()),
        ("dir:历史 line:7 col:2", (64..128).step_by(2).collect()),
        ("host:*.example.org line:9 col:4", (0..64).collect()),
        ("source:history ext:rs", (64..128).collect()),
    ];

    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("org.example.QuickSelectBenchmark")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = adw::ApplicationWindow::builder()
        .application(&app)
        .default_width(850)
        .default_height(610)
        .build();
    let owner = gtk::Entry::new();
    let settings = owner.settings();
    let animations = settings.is_gtk_enable_animations();
    settings.set_gtk_enable_animations(false);
    window.set_content(Some(&owner));
    window.present();
    wait_for("map the opener", || owner.is_mapped());
    assert!(owner.grab_focus());
    present(
        &window,
        owner.upcast_ref(),
        Source {
            initial: picker.into(),
            reload: Box::new(|| None),
        },
        Rc::new(RefCell::new(
            crate::keybindings::KeybindingMap::from_defaults(),
        )),
    );
    wait_for("map Quick Select", || {
        window.visible_dialog().is_some_and(|d| d.is_mapped())
    });
    let dialog = window.visible_dialog().unwrap();
    let mut widgets = Vec::new();
    descendants(dialog.upcast_ref(), &mut widgets);
    let query = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::Entry>())
        .unwrap();
    let list = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::ListBox>())
        .unwrap();
    let scroll = list.ancestor(gtk::ScrolledWindow::static_type()).unwrap();
    wait_for("allocate the list and focus the filter", || {
        list.is_mapped()
            && list.height() > 0
            && owns_keyboard(&window)
            && gtk::prelude::RootExt::focus(&window).is_some_and(|w| w.is_ancestor(query))
    });
    let rows: Vec<_> = (0..128).map(|i| list.row_at_index(i).unwrap()).collect();
    let clock = list.frame_clock().unwrap();
    let painted = Rc::new(Cell::new(None));
    let observed = painted.clone();
    let handler = clock.connect_after_paint(move |_| observed.set(Some(Instant::now())));
    let (mut filter_us, mut frame_us) = (Vec::new(), Vec::new());
    // Warm the layout and caches for two cycles, then measure ten cycles.
    for (i, (text, expected)) in filters.iter().cycle().take(48).enumerate() {
        painted.set(None);
        let start = Instant::now();
        query.set_text(text);
        let filtered = start.elapsed();
        list.queue_draw();
        wait_for("paint filtered results", || painted.get().is_some());
        let frame = painted.get().unwrap().duration_since(start);
        let visible: Vec<_> = rows
            .iter()
            .filter(|r| r.is_visible())
            .map(|r| r.index())
            .collect();
        assert_eq!(&visible, expected, "{text}");
        let selected = list.selected_row().unwrap();
        assert_eq!(selected.index(), expected[0], "{text}");
        assert!(
            selected.is_mapped()
                && selected.compute_bounds(&scroll).is_some_and(|b| {
                    b.height() > 0.0
                        && b.y() >= -0.5
                        && b.y() + b.height() <= scroll.height() as f32 + 0.5
                }),
            "{text}"
        );
        if i >= 8 {
            filter_us.push(filtered.as_micros() as u64);
            frame_us.push(frame.as_micros() as u64);
        }
    }
    clock.disconnect(handler);
    assert!(dialog.close());
    wait_for("return focus to the opener", || {
        !owns_keyboard(&window)
            && gtk::prelude::RootExt::focus(&window).is_some_and(|w| w.is_ancestor(&owner))
    });
    settings.set_gtk_enable_animations(animations);
    window.close();

    report(
        "FORGE_PICKER",
        &owner.display(),
        &frame_us,
        None,
        serde_json::json!({
            "scenario": "gtk-quick-select-filter-v1", "items": rows.len(), "snapshot_bytes": grid.len() + history.len(),
            "filters": filters.each_ref().map(|(text, _)| *text),
            "filter_us": filter_us, "filter_p95_us": p95(&filter_us)
        }),
    );
}
