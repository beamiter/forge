//! Shared reporting for isolated mapped GTK benchmarks.
use gtk4::{self as gtk, prelude::*};
use serde_json::{json, Value};
use std::{env, fs};

pub(super) fn p95(samples: &[u64]) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() * 95).div_ceil(100) - 1]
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

pub(super) fn report(
    prefix: &str,
    display: &gtk::gdk::Display,
    frame_us: &[u64],
    close_us: Option<&[u64]>,
    mut report: Value,
) {
    let max_frame = budget(&format!("{prefix}_P95_US"), 100_000);
    let max_rss = budget(&format!("{prefix}_RSS_KIB"), 262_144);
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
    let frame_p95 = p95(frame_us);
    report["gtk"] = json!([
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version()
    ]);
    report["backend"] = json!(display.type_().name());
    report["renderer"] = json!(env::var("GSK_RENDERER").ok());
    report["arch"] = json!(env::consts::ARCH);
    report["after_paint_us"] = json!(frame_us);
    report["after_paint_p95_us"] = json!(frame_p95);
    report["peak_rss_kib"] = json!(peak_kib);
    report["limits"] = json!({"after_paint_p95_us": max_frame, "peak_rss_kib": max_rss});
    let close = close_us.map(|samples| {
        assert_eq!(samples.len(), frame_us.len());
        let limit = budget(&format!("{prefix}_CLOSE_P95_US"), 100_000);
        let measured = p95(samples);
        report["close_us"] = json!(samples);
        report["close_p95_us"] = json!(measured);
        report["limits"]["close_p95_us"] = json!(limit);
        (measured, limit)
    });
    println!("{report}");
    if let Some(path) = env::var_os(format!("{prefix}_REPORT")) {
        fs::write(path, format!("{report}\n")).expect("write GTK benchmark JSON");
    }
    assert!(
        peak_kib <= max_rss,
        "peak RSS {peak_kib} KiB exceeded {max_rss} KiB"
    );
    assert!(
        frame_p95 <= max_frame,
        "after-paint p95 {frame_p95} us exceeded {max_frame} us"
    );
    if let Some((measured, limit)) = close {
        assert!(
            measured <= limit,
            "close p95 {measured} us exceeded {limit} us"
        );
    }
}
