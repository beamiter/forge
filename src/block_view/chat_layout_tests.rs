//! Native geometry checks for the conversation layout.
use super::blocks::FinishedBlock;
use gtk::{prelude::*, Orientation};
use gtk4 as gtk;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use vte4::TerminalExt;

fn normalize(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
#[ignore = "requires a GTK display"]
fn chat_bubbles_keep_alignment_through_resize_and_font_changes() {
    gtk::init().expect("GTK display");
    crate::ui::reference_shell::install_css();
    // The initial grid query can run before the compositor sizes the canvas.
    // Exercise the same overlay minimum with G_DEBUG=fatal-warnings.
    let canvas = gtk::Box::new(Orientation::Vertical, 0);
    canvas.add_css_class("chat-canvas");
    let history = gtk::Overlay::new();
    history.set_size_request(46, 38);
    let dock = gtk::Box::new(Orientation::Vertical, 0);
    let input = gtk::Label::new(Some("prompt"));
    dock.append(&input);
    canvas.append(&history);
    canvas.append(&dock);
    assert_eq!(super::chat::viewport_height_for(&input), None);

    let mut config = crate::config::Config::safe_defaults();
    config.terminal_mode = crate::config::TerminalMode::Chat;
    super::install_block_css(&config);
    let root = gtk::Box::new(Orientation::Vertical, 0);
    root.add_css_class("term-chat-root");
    let list = gtk::Box::new(Orientation::Vertical, 12);
    list.add_css_class("block-list");
    let long_command = format!("printf '%s\\n' {}", "some-long-value ".repeat(12));
    let mut cards = Vec::new();
    let commands = [(1, "pwd"), (2, long_command.as_str()), (3, "pwd\n")];
    for (id, command) in commands {
        let card = FinishedBlock::new(
            id,
            "$ ",
            command,
            None,
            "/home/user/projects\r\n",
            Some(0),
            &config,
            Some(3),
            Some(1_700_000_000_000),
            Some("/home/user/projects"),
            100,
        );
        card.set_chat_layout();
        list.append(card.widget());
        cards.push(card);
    }
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_child(Some(&list));
    scroll.set_vexpand(true);
    root.append(&scroll);
    let window = gtk::Window::builder()
        .default_width(900)
        .default_height(600)
        .child(&root)
        .build();
    window.add_css_class("reference-shell");
    window.add_css_class("forge-window");
    let short = cards[0].command_vte_for_test();
    let short_cols = short.column_count();
    assert_eq!(short.row_count(), 1);
    assert_eq!(
        cards[2].command_vte_for_test().row_count(),
        2,
        "the command grid must include the trailing break before map"
    );
    let mapped_cols = Rc::new(Cell::new(0));
    short.connect_map({
        let mapped_cols = mapped_cols.clone();
        move |terminal| mapped_cols.set(terminal.column_count())
    });
    window.present();
    // Mapping, VTE's queued feed and GTK allocation can land in different
    // frames. Check the result across two paints, even on a busy compositor.
    let clock = window.frame_clock().expect("presented Chat frame clock");
    let frames = Rc::new(Cell::new(0));
    let seen = frames.clone();
    let signal = clock.connect_after_paint(move |_| seen.set(seen.get() + 1));
    let wait_for = |phase: &str, ready: &dyn Fn() -> bool| {
        let context = gtk::glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut last = frames.get();
        let mut consecutive = 0;
        window.queue_draw();
        while Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(2));
            }
            if frames.get() == last {
                continue;
            }
            last = frames.get();
            consecutive = if ready() { consecutive + 1 } else { 0 };
            if consecutive == 2 {
                return;
            }
            window.queue_draw();
        }
        for card in &cards {
            let vte = card.command_vte_for_test();
            eprintln!(
                "command {:?} mapped={} grid={}x{} allocation={}x{} text={:?}",
                card.cmd_text,
                vte.is_mapped(),
                vte.column_count(),
                vte.row_count(),
                vte.width(),
                vte.height(),
                vte.text_format(vte4::Format::Text)
            );
        }
        panic!(
            "waiting for {phase}, requested {}px, allocated {}px, paints={last}",
            window.default_width(),
            window.width()
        );
    };
    let mut previous = None;
    for width in [900, 420, 760] {
        window.set_default_size(width, 600);
        wait_for("Chat resize and command grids", &|| {
            window.width() > 0
                && window.width() <= width + 1
                && previous != Some(window.width())
                && cards
                    .iter()
                    .all(|card| card.command_vte_for_test().is_mapped())
                && short.row_count() == 1
                && cards[2].command_vte_for_test().row_count() == 2
        });
        previous = Some(window.width());
        assert_eq!(
            mapped_cols.get(),
            short_cols,
            "first map must keep the short command grid"
        );
        assert_eq!(short.row_count(), 1, "one-line command grew a blank row");
        assert_eq!(
            cards[2].command_vte_for_test().row_count(),
            2,
            "a trailing line break needs a real second row"
        );
        assert!(
            window.width() <= width + 1,
            "chat content must allow the requested window width: requested {width}, got {}",
            window.width()
        );
        for card in &cards {
            card.refit_output_to_viewport();
        }
        wait_for("complete command feeds after refit", &|| {
            cards.iter().zip(commands).all(|(card, (_, command))| {
                let vte = card.command_vte_for_test();
                let rows = super::blocks::plain_visual_row_count(command, vte.column_count());
                i64::from(vte.height()) >= rows * vte.char_height()
                    && vte
                        .text_format(vte4::Format::Text)
                        .is_some_and(|text| normalize(&text).contains(&normalize(command)))
            })
        });
        for (i, card) in cards.iter().enumerate() {
            let command = card
                .command_vte_for_test()
                .ancestor(super::command_row::CommandRow::static_type())
                .expect("command capsule");
            let content = command.parent().expect("card content");
            let bounds = command.compute_bounds(&content).unwrap();
            let content_width = content.width() as f32;
            assert!(
                bounds.x().abs() <= 1.0,
                "command must share the output's left edge at {width}: {bounds:?}, content={content_width}"
            );
            assert!(
                bounds.x() + bounds.width() <= content_width + 1.0,
                "wrapped commands must stay inside the viewport at {width}: {bounds:?}"
            );
            if i == 0 {
                assert!(
                    bounds.width() < content_width * 0.5,
                    "short commands must shrink to content: {bounds:?}"
                );
            }
            let result = content.last_child().unwrap();
            let output = result.compute_bounds(&content).unwrap();
            assert!(
                output.x().abs() <= 1.0 && (output.width() - content_width).abs() <= 1.0,
                "result stays at the left edge and uses the reading width"
            );
            let collapse = card.header_row.last_child().unwrap();
            let control = collapse.compute_bounds(&card.header_row).unwrap();
            assert!(
                (control.x() + control.width() - card.header_row.width() as f32).abs() <= 1.0,
                "collapse control must stay at the far right: {control:?}"
            );
            let rendered = card
                .command_vte_for_test()
                .text_format(vte4::Format::Text)
                .unwrap();
            let expected = normalize(commands[i].1);
            assert!(
                normalize(rendered.as_str()).contains(&expected),
                "the complete command must survive wrapping at {width}px: {rendered:?}"
            );
            let rows = super::blocks::plain_visual_row_count(
                commands[i].1,
                card.command_vte_for_test().column_count(),
            );
            assert!(
                card.command_vte_for_test().height()
                    >= rows as i32 * card.command_vte_for_test().char_height() as i32,
                "wrapped command cannot clip: rows={rows}, height={}, cell={}",
                card.command_vte_for_test().height(),
                card.command_vte_for_test().char_height()
            );
        }
        if let Ok(dir) = std::env::var("CHAT_LAYOUT_SCREENSHOTS") {
            std::fs::create_dir_all(&dir).unwrap();
            let paintable = gtk::WidgetPaintable::new(Some(&root));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, root.width() as f64, root.height() as f64);
            let node = snapshot.to_node().unwrap();
            window
                .renderer()
                .unwrap()
                .render_texture(&node, None)
                .save_to_png(format!("{dir}/forge-chat-{width}.png"))
                .unwrap();
        }
    }
    let capsule = short
        .ancestor(super::command_row::CommandRow::static_type())
        .unwrap();
    // A later VTE fit can raise its minimum without changing the width.
    // The capsule must follow that request in both directions.
    let initial = capsule.height();
    let request = short.height_request();
    let taller = initial + short.char_height() as i32;
    short.set_height_request(taller);
    wait_for("larger minimum height", &|| capsule.height() >= taller);
    assert!(capsule.height() >= taller, "late command row would clip");
    short.set_height_request(request);
    wait_for("restored minimum height", &|| capsule.height() == initial);
    assert_eq!(
        capsule.height(),
        initial,
        "stale command row would leave a gap"
    );
    let before = capsule.width();
    config.default_font_scale *= 1.25;
    for card in &cards {
        super::alt_screen::apply_snapshot_theme_to_vte(card.command_vte_for_test(), &config);
        super::alt_screen::apply_snapshot_theme_to_vte(card.output_vte_for_test(), &config);
    }
    wait_for("changed font metrics", &|| capsule.width() > before);
    assert!(
        cards[0]
            .command_vte_for_test()
            .ancestor(super::command_row::CommandRow::static_type())
            .unwrap()
            .width()
            > before,
        "content-sized capsules must track live font changes"
    );
    clock.disconnect(signal);
    window.close();
}
