//! Measure mapped Unified and Block panes with real session files and a quiet shared PTY.
use super::{
    tests::{
        close_native_history_view, finish_test_block, mount_history_window,
        mount_native_history_view, sample_block, wait_for_disk_queue, write_native_zone_fixture,
        TestDir,
    },
    zone_history::{
        encode_session, PersistedZone, SessionPersistence, MAX_RESTORED_SNAPSHOT_BYTES,
    },
};
use crate::config::{Config, TerminalMode};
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

const WARMUP: usize = 2;
const SAMPLES: usize = 20;
const SESSION: &str = "history-fixture";

fn initialize() -> gtk4::gdk::Display {
    jterm_core::child_env::capture_inherited_environment().expect("test child environment");
    gtk4::init().unwrap();
    gtk4::gdk::Display::default().unwrap()
}

fn shared_pane(config: &Config, mode: TerminalMode) -> Rc<super::TermView> {
    Rc::new(
        super::TermView::new_with_spawner(
            config,
            &mode,
            &["cat".to_owned()],
            None,
            Some(SESSION),
            &[],
            crate::pty::OwnedPty::spawn_shared,
        )
        .expect("shared history pane"),
    )
}

struct RestoreTiming {
    submitted_us: u64,
    applied_us: u64,
    frame_us: u64,
}

// A GTK frame can precede the disk reply or contain only placeholder widgets.
// Timestamp at callback entry so inspecting the displayed text is outside the sample.
fn measure_restore(
    view: &Rc<super::TermView>,
    window: &gtk4::Window,
    ready: impl Fn(&super::TermView) -> bool + 'static,
) -> RestoreTiming {
    assert!(window.is_mapped() && view.widget().is_mapped());
    let context = glib::MainContext::default();
    let clock = window.frame_clock().unwrap();
    let painted = Rc::new(Cell::new(None));
    let observed = painted.clone();
    let weak = Rc::downgrade(view);
    let handler = clock.connect_after_paint(move |_| {
        let now = Instant::now();
        if weak.upgrade().is_some_and(|pane| ready(&pane)) {
            observed.set(Some(now));
        }
    });
    let start = Instant::now();
    view.start_history_load();
    let submitted = start.elapsed();
    // Unified replays synchronously. For Block, observe the end of the
    // dispatch that applies the loaded cards without adding a timer or
    // connecting to every child insertion in the measured path.
    let mut applied = view
        .history_apply_task
        .borrow()
        .is_none()
        .then_some(submitted);
    view.widget().queue_draw();
    while painted.get().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "missing restored history frame"
        );
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if applied.is_none() && view.history_apply_task.borrow().is_none() {
            applied = Some(start.elapsed());
        }
    }
    clock.disconnect(handler);
    let frame = painted.get().unwrap().duration_since(start);
    // The visible frame may have arrived in the same dispatch.
    let applied = applied
        .expect("history must be applied before its output is visible")
        .min(frame);
    assert!(submitted <= applied);
    RestoreTiming {
        submitted_us: submitted.as_micros() as u64,
        applied_us: applied.as_micros() as u64,
        frame_us: frame.as_micros() as u64,
    }
}

#[test]
#[ignore = "run make benchmark-history on Linux with Xvfb"]
fn mapped_restore_and_close() {
    const RECORDS: usize = 64;
    let display = initialize();
    let directory = TestDir::new("mapped-restore");
    let mut config = Config::safe_defaults();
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
        let view = shared_pane(&config, TerminalMode::Unified);
        let path = view.zone_history_path().unwrap();
        write_native_zone_fixture(&path, &initial);
        let window = mount_native_history_view(&view);
        let screen = view
            .active
            .borrow()
            .shared_active()
            .expect("shared renderer")
            .screen()
            .clone();
        assert!(screen.is_mapped());
        let last_output = marker.clone();

        let timing = measure_restore(&view, &window, move |_| {
            let buffer = screen.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), true)
                .contains(&last_output)
        });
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
            restore_us.push(timing.submitted_us);
            frame_us.push(timing.frame_us);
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

#[test]
#[ignore = "run make benchmark-block-history on Linux with Xvfb"]
fn mapped_block_restore_and_close() {
    const RECORDS: usize = 8;
    let display = initialize();
    let mut config = Config::safe_defaults();
    config.block_history_compress = true;
    config.max_visible_blocks = 200;
    let blocks: Vec<_> = (0..=RECORDS)
        .map(|id| {
            let mut block = sample_block(id as u64 + 1, &format!("check-module {id:02}"));
            block.output = format!("output-{id:02} · 检查完成");
            block
        })
        .collect();
    let mut frame_us = Vec::new();
    let mut enqueue_us = Vec::new();
    let mut applied_us = Vec::new();
    let mut paint_wait_us = Vec::new();
    let mut ui_close_us = Vec::new();
    let mut close_us = Vec::new();
    let mut snapshot_bytes = 0;
    for iteration in 0..WARMUP + SAMPLES {
        let directory = TestDir::new("block-benchmark");
        let base = directory.path().join("history.bin");
        config.block_history_path = Some(base.to_string_lossy().into_owned());
        let path = super::block_history_path(&base, SESSION);
        let compress = config.block_history_compress;
        super::write_history_snapshot(&path, &blocks[..RECORDS], compress, None).unwrap();
        snapshot_bytes = std::fs::metadata(&path).unwrap().len();

        let view = shared_pane(&config, TerminalMode::Block);
        let window = mount_history_window(&view, 800, 560);
        let last_output = blocks[RECORDS - 1].output.clone();
        let timing = measure_restore(&view, &window, move |pane| {
            let cards = pane.finished_blocks.borrow();
            let Some(card) = cards.get(RECORDS - 1) else {
                return false;
            };
            let output = card.output_surface();
            let Some(text) = output.document() else {
                return false;
            };
            let viewport = &pane.block_scroll;
            text.is_mapped()
                && text.width() > 0
                && text.height() > 0
                && text.compute_bounds(viewport).is_some_and(|rect| {
                    rect.y() < viewport.height() as f32
                        && rect.y() + rect.height() > 0.0
                        && rect.x() < viewport.width() as f32
                        && rect.x() + rect.width() > 0.0
                })
                && output
                    .document_text()
                    .is_some_and(|value| value.contains(&last_output))
        });
        assert_eq!(view.finished_blocks.borrow().len(), RECORDS);
        assert_eq!(view.block_data.borrow().len(), RECORDS);
        for ((card, data), source) in view
            .finished_blocks
            .borrow()
            .iter()
            .zip(view.block_data.borrow().iter())
            .zip(&blocks)
        {
            assert_eq!(card.id, data.id);
            assert_eq!(card.cmd_text, source.cmd);
            assert_eq!(data.cmd, source.cmd);
            assert_eq!(data.output, source.output);
        }

        // Finalize a real card without triggering the shell checkpoint.
        // Only the pane's Drop can persist the extra record.
        finish_test_block(&view, &blocks[RECORDS]);
        assert_eq!(view.finished_blocks.borrow().len(), RECORDS + 1);
        let closing = Instant::now();
        close_native_history_view(window, view);
        let ui_closed = closing.elapsed();
        wait_for_disk_queue();
        let saved = closing.elapsed();
        assert!(crate::persistence::drain_failures().is_empty());
        let disk = super::read_history_snapshot(&path, compress, RECORDS + 1).unwrap();
        assert!(disk.target_revision.is_some());
        assert_eq!(disk.total_loaded, RECORDS + 1);
        assert_eq!(disk.blocks.len(), blocks.len());
        assert!(disk
            .blocks
            .iter()
            .zip(&blocks)
            .all(|(a, b)| a.cmd == b.cmd && a.output == b.output));
        if iteration >= WARMUP {
            enqueue_us.push(timing.submitted_us);
            applied_us.push(timing.applied_us);
            paint_wait_us.push(timing.frame_us - timing.applied_us);
            frame_us.push(timing.frame_us);
            ui_close_us.push(ui_closed.as_micros() as u64);
            close_us.push(saved.as_micros() as u64);
        }
    }
    report(
        "FORGE_BLOCK_HISTORY",
        &display,
        &frame_us,
        Some(&close_us),
        json!({
            "scenario": "gtk-block-history-v1", "records": RECORDS, "snapshot_bytes": snapshot_bytes,
            "compressed": config.block_history_compress,
            "enqueue_us": enqueue_us, "enqueue_p95_us": p95(&enqueue_us),
            "applied_us": applied_us, "applied_p95_us": p95(&applied_us),
            "paint_wait_us": paint_wait_us, "paint_wait_p95_us": p95(&paint_wait_us),
            "ui_close_us": ui_close_us, "ui_close_p95_us": p95(&ui_close_us)
        }),
    );
}
