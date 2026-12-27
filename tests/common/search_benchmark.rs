//! Opt-in mapped GTK benchmark. Run in its own process for meaningful VmHWM.
use super::document_highlights::DocumentMatches;
use gtk::{glib, prelude::*};
use gtk4 as gtk;
use std::{
    cell::Cell,
    env, fs,
    rc::Rc,
    time::{Duration, Instant},
};

fn pump_until(condition: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "GTK failed to finish a search frame"
        );
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_micros(250));
        }
    }
}

fn p95(samples: &[u64]) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() * 95).div_ceil(100) - 1]
}

#[test]
fn nearest_rank_includes_the_38th_of_40_samples() {
    assert_eq!(p95(&(1..=40).rev().collect::<Vec<_>>()), 38);
}

fn budget(name: &str, default: u64) -> u64 {
    env::var_os(name).map_or(default, |value| {
        value
            .to_str()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or_else(|| panic!("{name} must be a positive integer"))
    })
}

#[gtk::test]
#[ignore = "run make benchmark-search on Linux with Xvfb"]
fn mapped_find_navigation() {
    let max_frame = budget("FORGE_FIND_P95_US", 100_000);
    let max_rss = budget("FORGE_FIND_RSS_KIB", 262_144);
    let view = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .build();
    let settings = view.settings();
    let animations = settings.is_gtk_enable_animations();
    settings.set_gtk_enable_animations(false);
    let scroll = gtk::ScrolledWindow::builder().child(&view).build();
    let window = gtk::Window::builder()
        .default_width(800)
        .default_height(480)
        .child(&scroll)
        .build();
    let buffer = view.buffer();
    let line = "命令输出 error: example.rs:42:8\n";
    let text = line.repeat(10_000);
    buffer.set_text(&text);
    let ranges = text
        .match_indices("error")
        .map(|(i, s)| i..i + s.len())
        .collect();
    window.present();
    pump_until(|| view.is_mapped() && view.height() > 0);
    let index = DocumentMatches::install(&view, &text, ranges).expect("index the fixture");
    // Painting proceeds from the end in idle slices. Wait for the first hit
    // before timing navigation, so initial scans and painting are excluded.
    pump_until(|| {
        buffer
            .tag_table()
            .lookup("block-document-find")
            .is_some_and(|tag| buffer.iter_at_offset(5).has_tag(&tag))
    });

    let clock = window.frame_clock().unwrap();
    let painted = Rc::new(Cell::new(None));
    let observed = painted.clone();
    let frame_view = view.clone();
    let handler = clock.connect_after_paint(move |_| {
        let now = Instant::now();
        let Some((first, _)) = frame_view.buffer().selection_bounds() else {
            return;
        };
        if frame_view
            .visible_rect()
            .intersect(&frame_view.iter_location(&first))
            .is_some()
        {
            observed.set(Some(now));
        }
    });
    let mut selection_us = Vec::new();
    let mut frame_us = Vec::new();
    // Alternate between the first and last pages of an already indexed document.
    for i in 0..46 {
        let hit = if i % 2 == 0 { i / 2 } else { 9999 - i / 2 };
        painted.set(None);
        let start = Instant::now();
        assert!(index.select(&view, hit));
        let selected = start.elapsed();
        let (location, _) = buffer.selection_bounds().unwrap();
        assert_eq!(location.line() as usize, hit);
        view.queue_draw();
        pump_until(|| painted.get().is_some());
        if i >= 6 {
            selection_us.push(selected.as_micros() as u64);
            frame_us.push(painted.get().unwrap().duration_since(start).as_micros() as u64);
        }
    }
    clock.disconnect(handler);
    settings.set_gtk_enable_animations(animations);
    window.close();

    let peak_kib: u64 = fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|s| s.strip_prefix("VmHWM:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let frame_p95 = p95(&frame_us);
    let report = serde_json::json!({
        "scenario": "gtk-find-navigation-v1", "lines": 10000,
        "gtk": [gtk::major_version(), gtk::minor_version(), gtk::micro_version()],
        "backend": view.display().type_().name(),
        "renderer": env::var("GSK_RENDERER").ok(), "arch": env::consts::ARCH,
        "selection_us": selection_us, "selection_p95_us": p95(&selection_us),
        "after_paint_us": frame_us, "after_paint_p95_us": frame_p95,
        "peak_rss_kib": peak_kib, "limits": {"after_paint_p95_us": max_frame, "peak_rss_kib": max_rss}
    });
    println!("{report}");
    if let Some(path) = env::var_os("FORGE_FIND_REPORT") {
        fs::write(path, format!("{report}\n")).expect("write Find benchmark JSON");
    }
    assert!(
        peak_kib <= max_rss,
        "peak RSS {peak_kib} KiB exceeded {max_rss} KiB"
    );
    assert!(
        frame_p95 <= max_frame,
        "after-paint p95 {frame_p95} us exceeded {max_frame} us"
    );
}
