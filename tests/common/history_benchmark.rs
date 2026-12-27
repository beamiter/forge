//! Measure a mapped Unified pane with real session files and a quiet shared PTY.
use super::{
    tests::{
        close_native_history_view, mount_native_history_view, write_native_zone_fixture, TestDir,
    },
    zone_history::{
        encode_session, PersistedZone, SessionPersistence, MAX_RESTORED_SNAPSHOT_BYTES,
    },
};
use gtk4::{glib, prelude::*};
use serde_json::json;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

#[path = "gtk_benchmark.rs"]
mod metrics;
use metrics::{p95, report};

#[test]
#[ignore = "run make benchmark-history on Linux with Xvfb"]
fn mapped_restore_and_close() {
    const RECORDS: usize = 64;
    const WARMUP: usize = 2;
    const SAMPLES: usize = 20;
    jterm_core::child_env::capture_inherited_environment().expect("test child environment");
    gtk4::init().unwrap();
    let context = glib::MainContext::default();
    let display = gtk4::gdk::Display::default().unwrap();
    let directory = TestDir::new("mapped-restore");
    let mut config = crate::config::Config::safe_defaults();
    config.block_history_path = Some(
        directory
            .path()
            .join("history.bin")
            .to_string_lossy()
            .into_owned(),
    );
    config.max_visible_blocks = 200;
    let marker = format!("output-{:02}", RECORDS - 1);
    let zones: Vec<PersistedZone> = (0..=RECORDS)
        .map(|id| {
            serde_json::from_value(json!({
                "cmd": format!("check-module {id:02}"),
                "output": format!("output-{id:02}\n检查完成 · 12 tests passed"),
                "exit_code": 0
            }))
            .unwrap()
        })
        .collect();
    let initial = encode_session(zones[..RECORDS].to_vec()).unwrap();
    let mut restore_us = Vec::new();
    let mut frame_us = Vec::new();
    let mut close_us = Vec::new();
    for iteration in 0..WARMUP + SAMPLES {
        let view = Rc::new(
            super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Unified,
                &["cat".to_owned()],
                None,
                Some("history-fixture"),
                &[],
                crate::pty::OwnedPty::spawn_shared,
            )
            .expect("shared Unified pane"),
        );
        let path = view.zone_history_path().unwrap();
        write_native_zone_fixture(&path, &initial);
        let window = mount_native_history_view(&view);
        assert!(window.is_mapped() && view.widget().is_mapped());
        let clock = window.frame_clock().unwrap();
        let painted = Rc::new(Cell::new(None));
        let observed = painted.clone();
        let screen = view
            .active
            .borrow()
            .shared_active()
            .expect("shared renderer")
            .screen()
            .clone();
        assert!(screen.is_mapped());
        let last_output = marker.clone();

        // Exclude pane construction and fixture setup. The synchronous
        // restore, subsequent layout and first paint are all on this clock.
        let start = Instant::now();
        view.start_history_load();
        let restored = start.elapsed();
        let handler = clock.connect_after_paint(move |_| {
            let now = Instant::now();
            let buffer = screen.buffer();
            if buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), true)
                .contains(&last_output)
            {
                observed.set(Some(now));
            }
        });
        view.widget().queue_draw();
        while painted.get().is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "missing restore frame"
            );
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        clock.disconnect(handler);
        let frame = painted.get().unwrap().duration_since(start);
        let snapshot = view
            .render_backend
            .zone_replay_snapshot(RECORDS, MAX_RESTORED_SNAPSHOT_BYTES)
            .unwrap();
        assert_eq!(snapshot, zones[..RECORDS]);
        assert!(view.notice_dock.first_child().is_none());

        // A skipped close-time write would otherwise leave the original
        // fixture looking correct. Append one record to rotate the suffix.
        assert_eq!(
            view.render_backend
                .replay_zone_snapshot(vec![zones[RECORDS].clone()]),
            1
        );
        let closing = Instant::now();
        close_native_history_view(window, view);
        let closed = closing.elapsed();
        let persisted = SessionPersistence::default().restore(&path).unwrap();
        assert_eq!(persisted, zones[1..]);
        if iteration >= WARMUP {
            restore_us.push(restored.as_micros() as u64);
            frame_us.push(frame.as_micros() as u64);
            close_us.push(closed.as_micros() as u64);
        }
    }
    report(
        "FORGE_HISTORY",
        &display,
        &frame_us,
        Some(&close_us),
        json!({
            "scenario": "gtk-unified-history-v1", "records": RECORDS, "snapshot_bytes": initial.len(),
            "restore_us": restore_us, "restore_p95_us": p95(&restore_us)
        }),
    );
}
