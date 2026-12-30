//! Exercise the real picker on an isolated display, with a fixed local snapshot.
use super::*;
use std::time::{Duration, Instant};

#[track_caller]
pub(super) fn wait_for(description: &str, ready: impl Fn() -> bool) {
    let context = gtk::glib::MainContext::default();
    let until = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < until, "{description}");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

pub(super) fn descendants(root: &gtk::Widget, widgets: &mut Vec<gtk::Widget>) {
    widgets.push(root.clone());
    let mut child = root.first_child();
    while let Some(widget) = child {
        descendants(&widget, widgets);
        child = widget.next_sibling();
    }
}

fn snapshot() -> Snapshot {
    let mut picker = QuickSelect::new();
    let mut grid = String::new();
    let mut history = String::new();
    for index in 0..40 {
        grid.push_str(&format!("https://example.test/row/{index}\n"));
        history.push_str(&format!(
            "./历史/中文项目/very-long-directory/diagnostics-{index}.rs:123456:9876\n"
        ));
    }
    picker.scan(&grid);
    picker.scan_archive(&history, std::iter::empty());
    picker.into()
}

#[test]
fn interrupted_mark_shortcuts_accept_one_clean_tap_and_never_repeat() {
    let keys = MarkKeys::default();
    for key in [Key::Insert, Key::F2, Key::F3, Key::F4] {
        let action = mark_action(key, ModifierType::empty()).unwrap();
        let press = || keys.activate(key, keys.press(key), action);
        assert!(press().is_some());
        assert!(press().is_none());
        keys.blur();
        // Released in another window, then tapped once in the picker.
        assert!(press().is_none());
        assert!(keys.release(key).is_some());
        assert!(keys.release(key).is_none());

        for intervening in [key, Key::x] {
            assert!(press().is_some());
            keys.blur();
            assert!(press().is_none());
            keys.press(intervening);
            assert!(keys.release(key).is_none());
        }
        assert!(press().is_some());
        keys.blur();
        assert!(press().is_none());
        keys.blur();
        assert!(keys.release(key).is_none());
    }
    assert!(mark_action(Key::Insert, ModifierType::SHIFT_MASK).is_none());
    assert!(mark_action(Key::F5, ModifierType::empty()).is_none());
    assert!(matches!(keys.press(Key::F5), MarkPress::Up));
    keys.blur();
    assert!(matches!(keys.press(Key::F5), MarkPress::Interrupted));
    assert!(keys.release(Key::F5).is_none());
    assert!(matches!(keys.press(Key::F5), MarkPress::Up));
}

#[test]
#[ignore = "requires an isolated GTK display and clipboard"]
fn filtered_navigation_and_preedit_keep_the_current_row() {
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("org.example.QuickSelectFixture")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = adw::ApplicationWindow::builder()
        .application(&app)
        // Some libadwaita versions request a 360 px minimum by default.
        // Let the fixture actually reach the compact width tested below.
        .width_request(320)
        .default_width(850)
        .default_height(610)
        .build();
    let owner = gtk::Entry::new();
    window.set_content(Some(&owner));
    window.present();
    wait_for("mapped owner", || owner.is_mapped());
    assert!(owner.grab_focus());
    owner.clipboard().set_text("untouched");
    let reloads = Rc::new(Cell::new(0));
    let calls = reloads.clone();
    let mut initial = snapshot();
    initial.ready.mark_limited();
    let bindings = Rc::new(RefCell::new(
        crate::keybindings::KeybindingMap::from_defaults(),
    ));
    present(
        &window,
        owner.upcast_ref(),
        Source {
            initial,
            reload: Box::new(move || {
                calls.set(calls.get() + 1);
                match calls.get() {
                    1 => Some(snapshot()),
                    2 => {
                        let mut empty = QuickSelect::new();
                        empty.mark_limited();
                        Some(empty.into())
                    }
                    _ => None,
                }
            }),
        },
        bindings.clone(),
    );
    wait_for("mapped picker", || {
        window
            .visible_dialog()
            .is_some_and(|dialog| dialog.is_mapped())
    });
    let dialog = window.visible_dialog().unwrap();
    let mut widgets = Vec::new();
    descendants(dialog.upcast_ref(), &mut widgets);
    let query = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::Entry>())
        .unwrap();
    let text = query.delegate().and_downcast::<gtk::Text>().unwrap();
    let list = widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::ListBox>())
        .unwrap();
    let status = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Label>())
        .find(|label| label.text().contains("Limited snapshot"))
        .unwrap();
    assert_eq!(status.tooltip_text().as_deref(), Some(LIMITED_HELP));
    let scroll = list
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let copy = widgets
        .iter()
        .find_map(|w| {
            w.downcast_ref::<gtk::Button>()
                .filter(|button| button.label().as_deref() == Some("Copy"))
        })
        .unwrap();
    let button = |label| {
        widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk::Button>())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap()
    };
    let all = button("Copy matches");
    let json = button("Copy JSON");
    let args = button("Copy args");
    let mark_matches = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Button>())
        .find(|button| button.icon_name().as_deref() == Some("edit-select-all-symbolic"))
        .unwrap();
    let invert = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
    assert!(mark_matches
        .tooltip_text()
        .unwrap()
        .contains("Ctrl+Shift+F2"));
    let clear = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Button>())
        .find(|button| button.icon_name().as_deref() == Some("edit-clear-symbolic"))
        .unwrap();
    let mark = |id| {
        list.row_at_index(id)
            .unwrap()
            .child()
            .unwrap()
            .first_child()
            .and_downcast::<gtk::CheckButton>()
            .unwrap()
    };
    let gesture = |key: Key, mods: ModifierType, repeat: Option<ModifierType>| {
        let controllers = window.visible_dialog().unwrap().observe_controllers();
        for i in 0..controllers.n_items() {
            if let Some(keys) = controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
            {
                if keys.propagation_phase() == gtk::PropagationPhase::Capture
                    && keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods])
                {
                    if let Some(repeat) = repeat {
                        assert!(keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &repeat]));
                    }
                    keys.emit_by_name::<()>("key-released", &[&key, &0u32, &mods]);
                    // Signal emission has no GDK KeyRelease event. End the
                    // synthetic press explicitly between independent gestures.
                    // The native keyboard fixture exercises physical repeats.
                    crate::enter_ownership::reset_for_test();
                    return;
                }
            }
        }
        panic!("unhandled picker key {key:?}");
    };
    let press = |key, mods| gesture(key, mods, None);
    let filters = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::MenuButton>())
        .find(|menu| menu.icon_name().as_deref() == Some("list-add-symbolic"))
        .expect("filter menu");
    let popup = filters.popover().unwrap();
    let marks = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::MenuButton>())
        .find(|menu| menu.icon_name().as_deref() == Some("pan-down-symbolic"))
        .expect("mark actions menu");
    let marks_popup = marks.popover().unwrap();
    let open_marks = || {
        marks.popup();
        wait_for("mark actions are mapped", || marks_popup.is_mapped());
    };
    let menu_item = |popup: &gtk::Popover, name: &str| {
        let mut controls = Vec::new();
        descendants(popup.upcast_ref(), &mut controls);
        controls
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk::Label>())
            .find(|label| label.text() == name)
            .unwrap()
            .ancestor(gtk::Button::static_type())
            .and_downcast::<gtk::Button>()
            .unwrap()
    };
    let mark_action = |name: &str| menu_item(&marks_popup, name);
    let back_from_marks = || {
        wait_for("return to filter after a mark action", || {
            !marks.is_active() && !marks_popup.is_mapped() && text.is_focus()
        });
    };
    let add_filter = |example: &str| {
        press(Key::F1, ModifierType::empty());
        wait_for("filter menu is mapped", || popup.is_mapped());
        menu_item(&popup, example).emit_clicked();
        wait_for("returned from filter menu", || {
            !filters.is_active() && text.is_focus()
        });
    };
    let assert_visible = |index| {
        let row = list.selected_row().unwrap();
        assert_eq!(row.index(), index);
        let description = format!(
            "selected row {index} should be visible with {:?} at {}px after {} refreshes",
            query.text(),
            window.width(),
            reloads.get()
        );
        wait_for(&description, || {
            row.is_mapped()
                && row.compute_bounds(&scroll).is_some_and(|bounds| {
                    bounds.height() > 0.0
                        && bounds.y() >= -0.5
                        && bounds.y() + bounds.height() <= scroll.height() as f32 + 0.5
                })
        });
    };
    // Wait for the actual layout and reveal callbacks, then compare the
    // selected row to the number of uniform rows that fit in this window.
    assert_visible(0);
    let frame = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = frame.clone();
    list.add_tick_callback(move |_, _| {
        count.set(count.get() + 1);
        if count.get() == 3 {
            gtk::glib::ControlFlow::Break
        } else {
            gtk::glib::ControlFlow::Continue
        }
    });
    wait_for("three layout ticks", || frame.get() >= 3);
    let first = list.row_at_index(0).unwrap();
    let row_height = first.compute_bounds(list).unwrap().height() as f64;
    let page = scroll.vadjustment().page_size();
    press(Key::KP_Page_Down, ModifierType::empty());
    let paged = list.selected_row().unwrap().index();
    assert!(paged > 0);
    if page > row_height * 2. {
        assert!((paged as f64 * row_height - (page - row_height)).abs() <= row_height * 2.);
    }
    press(Key::Home, ModifierType::CONTROL_MASK);
    assert_visible(0);
    press(Key::n, ModifierType::CONTROL_MASK);
    assert_visible(1);
    press(Key::p, ModifierType::CONTROL_MASK);
    assert_visible(0);
    query.set_text("has:line");
    press(Key::f, ModifierType::CONTROL_MASK);
    assert_eq!(query.selection_bounds(), Some((0, 8)));
    query.set_text("");
    // A narrower filter can still explain zero matches in a limited snapshot.
    query.set_text("no-such-match");
    let empty = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Label>())
        .find(|label| label.text() == "No matches. Try a shorter filter.")
        .unwrap();
    assert!(!copy.is_sensitive());
    // Editing an exclusion must clear all copy targets, including keyboard
    // shortcuts, until the whole condition is valid again.
    for invalid in [
        "dir:历史 -col:2-",
        "col:9876 -目录：",
        "tree:./历史 -parent:",
        "-目录树：./历史//中文项目",
        "-port:443,65536",
        "-scheme:https,unknown",
    ] {
        query.set_text(invalid);
        assert!(empty.text().starts_with("Try "));
        assert!(!copy.is_sensitive());
        assert!(!args.is_sensitive());
        assert!(!mark_matches.is_sensitive());
        assert!(!marks.is_sensitive());
        press(Key::F2, ModifierType::empty());
        press(Key::F2, invert);
        assert!(!clear.is_visible());
        press(Key::_1, ModifierType::ALT_MASK);
        press(Key::n, ModifierType::ALT_MASK);
        press(Key::a, ModifierType::ALT_MASK);
        press(Key::Return, ModifierType::CONTROL_MASK);
        press(Key::Return, ModifierType::SHIFT_MASK);
        press(
            Key::Return,
            ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
        );
        assert!(owns_keyboard(&window));
    }
    // GTK truncates a paste to the entry's character limit. At 2048 the
    // prefix ends in a different, but still valid, exclusion: -scheme:http.
    let padding = " ".repeat(MAX_QUERY_CHARS - "-scheme:http".len());
    owner
        .clipboard()
        .set_text(&format!("{padding}-scheme:https extra"));
    query.set_text("");
    text.emit_paste_clipboard();
    wait_for("overlong paste reaches the entry", || {
        query.text().chars().count() == MAX_QUERY_CHARS + 1
    });
    assert!(query.text().ends_with("-scheme:https"));
    assert!(status.text().starts_with("Filter too long"));
    assert!(!copy.is_sensitive() && !all.is_sensitive() && !json.is_sensitive());
    press(Key::F2, ModifierType::empty());
    press(Key::F2, invert);
    assert!(!clear.is_visible());
    press(Key::Return, ModifierType::CONTROL_MASK);
    assert!(owns_keyboard(&window));
    owner.clipboard().set_text("untouched");
    query.set_text("目录：历史/中文项目 col:9876");
    assert!(copy.is_sensitive());
    assert_visible(40);
    press(Key::Insert, ModifierType::empty());
    assert!(mark(40).is_active());
    assert!(clear.is_visible());
    assert_eq!(all.label().as_deref(), Some("Copy marked"));
    assert!(status.text().contains("1/1 marked · Limited snapshot"));
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_visible(48);
    // A repeated F3 after releasing Shift must not switch into review.
    gesture(
        Key::F3,
        ModifierType::SHIFT_MASK,
        Some(ModifierType::empty()),
    );
    assert!(status.text().contains("9/9 marked"));
    assert!((40..=48).all(|id| mark(id).is_active()));
    assert!(!mark(49).is_active());
    assert_visible(48);
    press(Key::F4, ModifierType::empty());
    assert!(mark(40).is_active() && !mark(41).is_active());
    assert!(status.text().contains("1/1 marked"));
    open_marks();
    assert!(mark_action("Mark range").is_sensitive());
    mark_action("Mark range").emit_clicked();
    back_from_marks();
    assert!(status.text().contains("9/9 marked"));
    assert_visible(48);
    press(Key::F4, ModifierType::empty());
    mark(42).set_active(true);
    assert_visible(42);
    assert!(status.text().contains("2/2 marked"));
    query.set_text("source:grid");
    assert!(copy.is_sensitive());
    assert!(!all.is_sensitive() && !json.is_sensitive());
    press(Key::F3, ModifierType::SHIFT_MASK);
    press(Key::F3, ModifierType::CONTROL_MASK);
    assert!(status.text().contains("0/2 marked"));
    // No batch is visible, but a plain Enter would copy the selected URL.
    // Releasing modifiers during repeat must not turn into a row copy.
    for key in [Key::Return, Key::KP_Enter] {
        for mods in [ModifierType::CONTROL_MASK, ModifierType::SHIFT_MASK, invert] {
            gesture(key, mods, Some(ModifierType::empty()));
        }
    }
    assert!(owns_keyboard(&window));
    // Review bypasses a valid filter without erasing its selection or
    // caret. A second F3 restores the same grid row and hidden-only batch.
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    query.select_region(2, 6);
    press(Key::F3, ModifierType::empty());
    assert_eq!(query.text(), "source:grid");
    assert!(status.text().starts_with("Showing 2 marked"));
    assert!(status.text().contains("Limited snapshot"));
    assert!(all.is_sensitive() && json.is_sensitive());
    assert_visible(40);
    open_marks();
    assert!(!mark_action("Mark range").is_sensitive());
    assert!(!mark_action("Keep visible marks").is_sensitive());
    press(Key::Escape, ModifierType::empty());
    back_from_marks();
    press(Key::Down, ModifierType::empty());
    assert_visible(42);
    press(Key::F3, ModifierType::empty());
    assert_visible(8);
    assert_eq!(query.selection_bounds(), Some((2, 6)));
    assert!(status.text().contains("0/2 marked"));
    assert!(!all.is_sensitive() && !json.is_sensitive());

    // Replacing the query with an equivalent one must not briefly expose
    // hidden marks. An incremental edit still returns to the first match.
    let hidden = list.row_at_index(40).unwrap();
    let toggled = Rc::new(Cell::new(false));
    let watch = hidden.connect_visible_notify({
        let toggled = toggled.clone();
        move |_| toggled.set(true)
    });
    query.set_text("exampl");
    assert_visible(0);
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_visible(8);
    query.insert_text("e", &mut 6);
    assert_visible(0);
    hidden.disconnect(watch);
    assert!(!toggled.get());
    assert!(text.is_focus() && mark(40).is_active() && mark(42).is_active());
    assert!(status.text().contains("0/2 marked"));
    assert!(!all.is_sensitive() && !json.is_sensitive());

    query.set_text("-“中文项目");
    assert!(status.text().starts_with("Invalid phrase"));
    assert!(!copy.is_sensitive() && !marks.is_sensitive());
    press(Key::F3, ModifierType::empty());
    press(Key::Return, invert);
    assert!(owns_keyboard(&window) && list.selected_row().is_none());
    query.set_text("-“中文项目”");
    assert_visible(0);
    assert!(status.text().contains("40 of 80 · 0/2 marked"));
    assert!(copy.is_sensitive() && !all.is_sensitive() && !json.is_sensitive());
    press(Key::F3, ModifierType::empty());
    assert_visible(40);
    press(Key::F3, ModifierType::empty());
    assert_visible(0);

    query.set_text("-port:443-");
    press(Key::F3, ModifierType::empty());
    press(Key::F3, ModifierType::CONTROL_MASK);
    press(Key::F4, ModifierType::empty());
    assert!(!marks.is_sensitive() && !copy.is_sensitive());
    assert!(mark(40).is_active() && mark(42).is_active());
    assert!(status.text().starts_with("Invalid port"));
    query.set_text("no-such-result");
    assert!(marks.is_sensitive() && !mark_matches.is_sensitive());
    open_marks();
    assert!(!mark_action("Invert matches").is_sensitive());
    assert!(!mark_action("Keep visible marks").is_sensitive());
    assert!(!mark_action("Copy paths").is_sensitive());
    assert!(!mark_action("Copy directories").is_sensitive());
    assert!(!mark_action("Copy file names").is_sensitive());
    mark_action("Show marked").emit_clicked();
    back_from_marks();
    assert_visible(40);
    open_marks();
    let directories = mark_action("Copy directories");
    assert!(directories.is_sensitive());
    assert!(directories
        .tooltip_text()
        .unwrap()
        .contains("1 unique parent directory from visible marks"));
    let names = mark_action("Copy file names");
    assert!(names.is_sensitive());
    assert!(names
        .tooltip_text()
        .unwrap()
        .contains("2 unique file names from visible marks"));
    press(Key::Escape, ModifierType::empty());
    back_from_marks();
    press(Key::Insert, ModifierType::empty());
    assert_visible(42);
    assert!(status.text().starts_with("Showing 1 marked"));
    press(Key::Insert, ModifierType::empty());
    assert!(!copy.is_sensitive() && !all.is_sensitive() && !json.is_sensitive());
    assert!(empty.text().starts_with("No marks left."));
    // A review can recover its last row without exposing the filter's
    // matches. Redo also returns focus from the now-disabled copy button.
    gesture(Key::F4, ModifierType::empty(), Some(ModifierType::empty()));
    assert_visible(42);
    assert!(mark(42).is_active() && !mark(40).is_active());
    assert!(mark_matches.grab_focus());
    // Releasing Shift during a held redo must not undo the change again.
    gesture(
        Key::F4,
        ModifierType::SHIFT_MASK,
        Some(ModifierType::empty()),
    );
    assert!(text.is_focus() && !mark(42).is_active());
    press(Key::F4, ModifierType::empty());
    assert!(copy.grab_focus());
    press(Key::F4, ModifierType::SHIFT_MASK);
    assert!(text.is_focus());
    assert!(!copy.is_sensitive() && !all.is_sensitive() && !json.is_sensitive());
    press(Key::n, ModifierType::ALT_MASK);
    press(Key::Return, ModifierType::CONTROL_MASK);
    press(Key::Return, ModifierType::SHIFT_MASK);
    assert!(owns_keyboard(&window));
    open_marks();
    mark_action("Back to filter").emit_clicked();
    back_from_marks();
    assert_eq!(query.text(), "no-such-result");
    // No matches and no marks, but undo remains reachable by pointer.
    assert!(marks.is_sensitive());
    open_marks();
    assert!(!mark_action("Redo marks").is_sensitive());
    assert!(mark_action("Undo marks").is_sensitive());
    mark_action("Undo marks").emit_clicked();
    back_from_marks();
    assert!(mark(42).is_active());
    assert!(!copy.is_sensitive() && !all.is_sensitive() && !json.is_sensitive());
    query.set_text("line:9-");
    press(Key::F4, ModifierType::SHIFT_MASK);
    assert!(!marks.is_sensitive() && mark(42).is_active());
    query.set_text("no-such-result");
    open_marks();
    assert!(mark_action("Redo marks").is_sensitive());
    mark_action("Redo marks").emit_clicked();
    back_from_marks();
    assert!(!mark(42).is_active());

    query.set_text("source:history");
    mark(40).set_active(true);
    mark(42).set_active(true);
    press(Key::F3, ModifierType::empty());
    assert_visible(42);
    query.set_text("source:grid");
    assert!(status.text().contains("0/2 marked"));
    open_marks();
    assert!(!mark_action("Unmark matches").is_sensitive());
    assert!(!mark_action("Keep visible marks").is_sensitive());
    mark_action("Invert matches").emit_clicked();
    back_from_marks();
    assert!(status.text().contains("40/42 marked"));
    assert_eq!(query.text(), "source:grid");
    open_marks();
    let unmark = mark_action("Unmark matches");
    assert!(unmark.is_sensitive());
    assert!(!mark_action("Copy file names").is_sensitive());
    unmark.emit_clicked();
    back_from_marks();
    assert!(status.text().contains("0/2 marked"));
    assert!(mark(40).is_active() && mark(42).is_active());
    assert!(!all.is_sensitive() && !json.is_sensitive());
    // Invert a partially marked result set without touching the hidden
    // history marks or moving the selected grid row.
    press(Key::Down, ModifierType::empty());
    press(Key::Insert, ModifierType::empty());
    press(Key::F2, invert);
    assert_eq!(list.selected_row().unwrap().index(), 1);
    assert!(mark(0).is_active() && !mark(1).is_active() && mark(39).is_active());
    assert!(mark(40).is_active() && mark(42).is_active());
    assert!(status.text().contains("39/41 marked"));
    assert!(all.is_sensitive() && json.is_sensitive());
    press(Key::F2, invert);
    assert!(mark(1).is_active());
    assert!(status.text().contains("1/3 marked"));
    // Keep the checked grid row without adding the other grid matches.
    // Releasing Ctrl on a held F3 must not also open review.
    gesture(
        Key::F3,
        ModifierType::CONTROL_MASK,
        Some(ModifierType::empty()),
    );
    assert!(status.text().contains("1/1 marked"));
    assert!(mark(1).is_active() && !mark(40).is_active() && !mark(42).is_active());
    assert_eq!(list.selected_row().unwrap().index(), 1);
    press(Key::F4, ModifierType::empty());
    assert!(status.text().contains("1/3 marked"));
    open_marks();
    let keep = mark_action("Keep visible marks");
    assert!(keep.is_sensitive());
    assert!(keep
        .tooltip_text()
        .unwrap()
        .contains("Keep 1 visible and unmark 2 hidden"));
    keep.emit_clicked();
    back_from_marks();
    assert_eq!(query.text(), "source:grid");
    assert_visible(1);
    assert!(status.text().contains("1/1 marked"));
    press(Key::F4, ModifierType::empty());
    assert!(mark(1).is_active() && mark(40).is_active() && mark(42).is_active());
    press(Key::Insert, ModifierType::empty());
    assert!(status.text().contains("0/2 marked"));
    assert!(!all.is_sensitive() && !json.is_sensitive());
    press(Key::Return, ModifierType::CONTROL_MASK);
    press(Key::Return, ModifierType::SHIFT_MASK);
    assert!(owns_keyboard(&window));
    query.set_text("source:history");
    assert!(mark(40).is_active() && mark(42).is_active());
    assert!(all.is_sensitive() && json.is_sensitive());
    query.set_text("source:grid");
    assert!(clear.grab_focus());
    clear.emit_clicked();
    assert!(text.is_focus());
    assert!(!mark(40).is_active() && !mark(42).is_active());
    assert!(!clear.is_visible());
    assert_eq!(all.label().as_deref(), Some("Copy matches"));
    assert!(all.is_sensitive() && json.is_sensitive());
    assert!(all.grab_focus());
    press(Key::F4, ModifierType::empty());
    assert!(text.is_focus());
    assert_eq!(query.text(), "source:grid");
    assert!(mark(40).is_active() && mark(42).is_active());
    assert!(!all.is_sensitive() && !json.is_sensitive());
    press(Key::F4, ModifierType::SHIFT_MASK);
    assert!(all.is_sensitive() && json.is_sensitive());
    assert!(!clear.is_visible());

    // Build a batch across multiple filters without moving the active row.
    query.set_text("协议：https");
    press(Key::Down, ModifierType::empty());
    press(Key::F2, ModifierType::empty());
    assert_eq!(list.selected_row().unwrap().index(), 1);
    assert!(status.text().contains("40/40 marked"));
    // Editing leaves review even when the same marks remain visible.
    press(Key::F3, ModifierType::empty());
    assert!(status.text().starts_with("Showing 40 marked"));
    query.set_text("source:grid");
    assert!(status.text().contains("40/40 marked"));
    assert_visible(0);
    query.set_text("source:history");
    assert!(status.text().contains("0/40 marked"));
    assert!(!args.is_sensitive());
    press(Key::a, ModifierType::ALT_MASK);
    assert!(owns_keyboard(&window));
    assert!(mark_matches.is_sensitive());
    mark_matches.emit_clicked();
    assert!(status.text().contains("40/80 marked"));
    assert!(mark(0).is_active() && mark(79).is_active());
    press(Key::Down, ModifierType::empty());
    assert!(args.grab_focus());
    press(Key::F2, ModifierType::CONTROL_MASK);
    assert!(!args.is_sensitive() && text.is_focus());
    assert_eq!(list.selected_row().unwrap().index(), 41);
    assert!(mark(0).is_active() && !mark(79).is_active());
    assert!(clear.is_visible() && copy.is_sensitive());
    assert!(status.text().contains("0/40 marked"));
    assert!(!all.is_sensitive() && !json.is_sensitive());
    press(Key::Return, ModifierType::CONTROL_MASK);
    press(Key::Return, ModifierType::SHIFT_MASK);
    assert!(owns_keyboard(&window));
    query.set_text("source:grid");
    assert!(status.text().contains("40/40 marked"));
    assert!(all.is_sensitive() && json.is_sensitive());
    query.set_text("source:history");
    press(Key::F2, ModifierType::SHIFT_MASK);
    assert!(!mark(0).is_active() && !mark(79).is_active());
    assert!(!clear.is_visible());

    // A rapid key can arrive before GTK reallocates a changed filter.
    // These two filters keep exactly the same number of rows.
    query.set_text("source:grid");
    let last = list.row_at_index(39).unwrap();
    wait_for("grid filter has been allocated", || {
        last.compute_bounds(list).is_some_and(|bounds| {
            bounds.height() > 0.0
                && (f64::from(bounds.y() + bounds.height()) - scroll.vadjustment().upper()).abs()
                    < 1.0
        })
    });
    query.set_text("source:history");
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_visible(48);
    let keyboard = widgets
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::MenuButton>())
        .find(|menu| menu.icon_name().as_deref() == Some("input-keyboard-symbolic"))
        .expect("keyboard shortcuts");
    let status_line = widgets
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
        .find(|label| label.accessible_role() == gtk::AccessibleRole::Status)
        .expect("Quick Select status");
    let check_layout = |compact: bool| {
        wait_for("result area and actions fit", || {
            let Some(status_bounds) = status_line.compute_bounds(&window) else {
                return false;
            };
            let Some(copy_bounds) = copy.compute_bounds(&window) else {
                return false;
            };
            let Some(json_bounds) = json.compute_bounds(&window) else {
                return false;
            };
            let actions_fit = if compact {
                json_bounds.y() + json_bounds.height() <= copy_bounds.y() + 0.5
            } else {
                (json_bounds.y() - copy_bounds.y()).abs() <= 0.5
            };
            let Some(list_bounds) = scroll.compute_bounds(&window) else {
                return false;
            };
            // GtkWidget::width excludes button padding/borders. GTK's
            // height-for-width measurement takes the full allocation.
            let expected = copy
                .measure(gtk::Orientation::Vertical, copy_bounds.width() as i32)
                .1;
            status_line.layout().line_count() <= 2
                && status_bounds.width() > 100.0
                && status_bounds.y() + status_bounds.height() <= list_bounds.y() + 0.5
                && list_bounds.height() >= 80.0
                && actions_fit
                && json_bounds.height() > 0.0
                && copy_bounds.height() > 0.0
                && copy_bounds.height() <= expected as f32 + 2.0
                && copy_bounds.y() + copy_bounds.height() <= window.height() as f32 + 0.5
        });
    };
    check_layout(false);
    press(Key::F1, ModifierType::CONTROL_MASK);
    wait_for("keyboard guide mapped", || {
        keyboard.popover().is_some_and(|p| p.is_mapped())
    });
    press(Key::Escape, ModifierType::empty());
    wait_for("keyboard guide returned to query", || {
        !keyboard.is_active() && text.is_focus()
    });
    assert_visible(48);
    // GtkPaned may briefly hide the same terminal when both sidebars
    // collapse in one resize. Validate the idle check after remapping.
    owner.set_visible(false);
    assert!(!owner.is_mapped());
    owner.set_visible(true);
    let redraw = Rc::new(Cell::new(false));
    let idle = redraw.clone();
    gtk::glib::idle_add_local_once(move || idle.set(true));
    wait_for("transiently hidden owner remapped", || {
        redraw.get() && owner.is_mapped()
    });
    assert!(owns_keyboard(&window));
    assert_visible(48);
    text.select_region(12, 5);
    let backwards = (text.selection_bound(), text.position());
    assert_eq!(backwards, (12, 5));
    window.set_default_size(320, 410);
    wait_for("compact dialog", || {
        window.width() <= 340 && copy.width() > 0
    });
    wait_for("mapped compact query", || {
        text.is_mapped() && text.is_focus()
    });
    assert_eq!((text.selection_bound(), text.position()), backwards);
    // A delayed X11 SelectionClear from the first sheet can otherwise
    // collapse the next selection, even after it has already been mapped.
    text.select_region(5, 12);
    // The floating sheet has less room for buttons than the outer window
    // near the breakpoint, even when all four would fit the window itself.
    for (width, height) in [
        (1000, 610),
        (320, 410),
        (1000, 610),
        (550, 470),
        (1000, 610),
        (550, 470),
        (320, 410),
    ] {
        window.set_default_size(width, height);
        wait_for("remapped query selection", || {
            (window.width() - width).abs() <= 20 && text.is_mapped() && text.is_focus()
        });
        check_layout(width < 1000);
        let primary = gtk::glib::MainContext::default()
            .block_on(text.primary_clipboard().read_text_future())
            .unwrap_or_else(|error| panic!("PRIMARY after resize to {width}×{height}: {error}"));
        assert_eq!(primary.as_deref(), Some("e:histo"));
        assert_eq!((text.selection_bound(), text.position()), (5, 12));
    }
    text.set_position(-1);
    check_layout(true);
    assert_visible(48);
    press(Key::F1, ModifierType::empty());
    wait_for("compact filter menu", || popup.is_mapped());
    press(Key::Escape, ModifierType::empty());
    wait_for("Escape closes only the filter menu", || {
        !filters.is_active() && text.is_focus()
    });
    assert_eq!(query.text(), "source:history");
    assert_visible(48);
    press(Key::Insert, ModifierType::empty());
    open_marks();
    press(Key::Escape, ModifierType::empty());
    back_from_marks();
    assert!(mark(48).is_active());
    press(Key::F3, ModifierType::empty());
    assert!(status.text().starts_with("Showing 1 marked"));
    assert_visible(48);
    assert_eq!(all.label().as_deref(), Some("Marked"));
    // The buttons can fit even if the toolbar overflows by a side margin.
    let toolbar = dialog.child().unwrap();
    let minimum = toolbar.measure(gtk::Orientation::Horizontal, -1).0;
    assert!(
        minimum <= dialog.width(),
        "Quick Select needs {minimum} px in a {} px dialog",
        dialog.width()
    );
    assert_eq!(args.label().as_deref(), Some("Args"));
    assert!(args.is_sensitive());
    for widget in [
        query.upcast_ref::<gtk::Widget>(),
        json.upcast_ref(),
        all.upcast_ref(),
        args.upcast_ref(),
        copy.upcast_ref(),
        marks.upcast_ref(),
        mark_matches.upcast_ref(),
        clear.upcast_ref(),
    ] {
        let b = widget.compute_bounds(&window).unwrap();
        assert!(
            b.width() > 0.0 && b.x() >= 0.0 && b.x() + b.width() <= window.width() as f32 + 0.5
        );
    }
    press(Key::F3, ModifierType::empty());
    assert_visible(48);
    press(Key::Insert, ModifierType::empty());
    let value = list
        .selected_row()
        .unwrap()
        .child()
        .unwrap()
        .last_child()
        .unwrap()
        .first_child()
        .and_downcast::<gtk::Label>()
        .unwrap();
    let start = value.text().rfind(":123456:9876").unwrap();
    for offset in start..value.text().len() {
        assert!(value.layout().index_to_pos(offset as i32).width() > 0);
    }

    // Always append a complete token. Select only its editable value,
    // using character offsets even when the existing query is non-ASCII.
    for (title, field) in [("Parent directory", "parent"), ("Directory tree", "tree")] {
        query.set_text("来源：历史");
        add_filter(title);
        let prefix = format!("来源：历史 {field}:");
        assert_eq!(query.text(), format!("{prefix}src"));
        let start = prefix.chars().count() as i32;
        assert_eq!(query.selection_bounds(), Some((start, start + 3)));
        query.set_text(&format!("{prefix}./历史/中文项目"));
        assert_eq!(copy.is_sensitive(), field == "tree");
    }
    query.set_text("父目录：./历史/中文项目/very-long-directory");
    assert_visible(40);
    assert!(copy.is_sensitive());
    query.set_text("类型：网址");
    add_filter("Exclude text");
    assert_eq!(query.text(), "类型：网址 -\"generated\"");
    assert_eq!(query.selection_bounds(), Some((8, 17)));
    assert!(copy.is_sensitive());
    query.set_text("类型：网址");
    add_filter("host:example.org");
    assert_eq!(query.text(), "类型：网址 host:example.org");
    assert_eq!(query.selection_bounds(), Some((11, 22)));
    assert!(!copy.is_sensitive());
    query.set_text("类型：网址 host:example.test");
    assert!(copy.is_sensitive());
    let prefix = "中".repeat(MAX_QUERY_CHARS - " host:example.org".len());
    query.set_text(&prefix);
    add_filter("host:example.org");
    assert_eq!(query.text(), format!("{prefix} host:example.org"));
    let full = format!("{prefix}中");
    query.set_text(&full);
    add_filter("host:example.org");
    assert_eq!(query.text(), full);
    query.set_text("中");
    press(Key::Down, ModifierType::empty());
    assert_visible(41);
    text.emit_by_name::<()>("preedit-changed", &[&"wen"]);
    // A focus transfer may leave the preedit alive in GtkText.
    for (key, mods) in [
        (Key::F5, ModifierType::empty()),
        (Key::F1, ModifierType::empty()),
        (Key::F3, ModifierType::empty()),
        (Key::F3, ModifierType::SHIFT_MASK),
        (Key::F3, ModifierType::CONTROL_MASK),
        (Key::F4, ModifierType::empty()),
        (Key::F4, ModifierType::SHIFT_MASK),
        (Key::F2, ModifierType::empty()),
        (Key::F2, ModifierType::CONTROL_MASK),
        (Key::F2, ModifierType::SHIFT_MASK),
        (Key::F2, invert),
        (Key::Insert, ModifierType::empty()),
        (Key::_1, ModifierType::ALT_MASK),
        (Key::n, ModifierType::ALT_MASK),
        (Key::a, ModifierType::ALT_MASK),
        (Key::Return, ModifierType::CONTROL_MASK),
        (
            Key::Return,
            ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
        ),
    ] {
        assert!(copy.grab_focus());
        press(key, mods);
        assert!(text.is_focus());
    }
    mark(41).set_active(true);
    assert!(!mark(41).is_active());
    list.selected_row().unwrap().emit_activate();
    copy.emit_clicked();
    assert_eq!(reloads.get(), 0);
    assert!(owns_keyboard(&window));
    let clipboard = gtk::glib::MainContext::default()
        .block_on(owner.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(clipboard, "untouched");
    text.emit_by_name::<()>("preedit-changed", &[&""]);
    assert_visible(41);
    let old = mark(41);
    press(Key::Insert, ModifierType::empty());
    assert!(old.is_active());
    assert_eq!(all.label().as_deref(), Some("Marked"));
    press(Key::F3, ModifierType::empty());
    assert!(status.text().starts_with("Showing 1 marked"));
    press(Key::F5, ModifierType::empty());
    old.set_active(false);
    old.set_active(true);
    press(Key::F4, ModifierType::empty());
    press(Key::F4, ModifierType::SHIFT_MASK);
    assert!(!mark(41).is_active() && !clear.is_visible());
    open_marks();
    assert!(!mark_action("Undo marks").is_sensitive());
    assert!(!mark_action("Redo marks").is_sensitive());
    assert!(!mark_action("Mark range").is_sensitive());
    press(Key::Escape, ModifierType::empty());
    back_from_marks();
    assert_eq!(all.label().as_deref(), Some("All"));
    // Fixed row identities below exercise copy/mark behavior independently of paging.
    for _ in 0..8 {
        press(Key::Down, ModifierType::empty());
    }
    assert_eq!(reloads.get(), 1);
    assert_visible(48);
    assert!(status.tooltip_text().is_none());
    query.set_text("no-such-match");
    assert_eq!(empty.text(), "No matches. Try a shorter filter.");
    press(Key::F5, ModifierType::empty());
    assert_eq!(status.tooltip_text().as_deref(), Some(LIMITED_HELP));
    assert!(empty.text().contains("below the top row"));
    assert!(!copy.is_sensitive());
    press(Key::F5, ModifierType::empty());
    assert!(status.tooltip_text().is_none());
    assert!(empty.text().contains("Press F5 to retry"));
    press(Key::Escape, ModifierType::empty());
    wait_for("return focus to the opener", || {
        !owns_keyboard(&window)
            && gtk::prelude::RootExt::focus(&window).is_some_and(|w| w.is_ancestor(&owner))
    });

    // All projections share the real clipboard submission and dismissal path.
    let paths = "./one.rs\n./two.rs\nsrc/three.rs";
    for (action, filter, expected) in [
        (None, "", paths),
        (Some("Copy paths"), "", paths),
        (Some("Copy args"), "tree:.", "'./one.rs' './two.rs'"),
        (Some("Copy directories"), "", ".\nsrc"),
        (Some("Copy file names"), "", "one.rs\ntwo.rs\nthree.rs"),
        (Some("Copy file names"), "parent:src", "three.rs"),
        (Some("Copy paths"), "parent:src", "src/three.rs"),
        (Some("Copy directories"), "tree:.", "."),
    ] {
        let mut picker = QuickSelect::new();
        picker
            .scan("./one.rs:2 ./one.rs#L7 https://example.org/a.rs#L3 ./two.rs:4:1 src/three.rs:5");
        owner.clipboard().set_text("untouched");
        present(
            &window,
            owner.upcast_ref(),
            Source {
                initial: picker.into(),
                reload: Box::new(|| None),
            },
            bindings.clone(),
        );
        // X11 can briefly deactivate the window as the previous popover
        // closes. Real key events require an active window, even before
        // Adwaita maps the entry. Synthetic presses must respect that too.
        wait_for("mapped path picker in the active window", || {
            window.is_active()
                && window
                    .visible_dialog()
                    .is_some_and(|dialog| dialog.is_mapped())
        });
        if let Some("Copy directories" | "Copy args") = action {
            let mut controls = Vec::new();
            descendants(window.visible_dialog().unwrap().upcast_ref(), &mut controls);
            let entry = controls
                .iter()
                .find_map(|w| w.downcast_ref::<gtk::Entry>())
                .unwrap();
            entry.set_text(filter);
            let shortcut = if action == Some("Copy args") {
                Key::a
            } else {
                Key::d
            };
            press(shortcut, ModifierType::ALT_MASK);
        } else if let Some(name) = action {
            let mut controls = Vec::new();
            descendants(window.visible_dialog().unwrap().upcast_ref(), &mut controls);
            let menu = controls
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::MenuButton>())
                .find(|menu| menu.icon_name().as_deref() == Some("pan-down-symbolic"))
                .unwrap();
            // A mapped dialog may still have a zero-size sheet. Wait for
            // an actual clickable menu and its target entry. The keyboard
            // shortcut deliberately allows immediate activation.
            let entry = controls
                .iter()
                .find_map(|w| w.downcast_ref::<gtk::Entry>())
                .unwrap();
            wait_for("path menu and entry ready", || {
                menu.is_mapped() && menu.width() > 0 && entry.is_mapped() && entry.width() > 0
            });
            entry.set_text(filter);
            menu.popup();
            let popup = menu.popover().unwrap();
            let button = menu_item(&popup, name);
            wait_for("mapped path copy button in the active window", || {
                window.is_active() && button.is_mapped() && button.width() > 0
            });
            assert!(button.is_sensitive());
            let (path_count, directory_count) = match filter {
                "parent:src" => ("1 unique path", "1 unique parent directory"),
                "tree:." => ("2 unique paths", "1 unique parent directory"),
                _ => ("3 unique paths", "2 unique parent directories"),
            };
            assert!(menu_item(&popup, "Copy paths")
                .tooltip_text()
                .unwrap()
                .contains(path_count));
            assert!(menu_item(&popup, "Copy directories")
                .tooltip_text()
                .unwrap()
                .contains(directory_count));
            let name_count = match filter {
                "parent:src" => "1 unique file name from matches",
                "tree:." => "2 unique file names from matches",
                _ => "3 unique file names from matches",
            };
            assert!(menu_item(&popup, "Copy file names")
                .tooltip_text()
                .unwrap()
                .contains(name_count));
            button.emit_clicked();
        } else {
            press(
                Key::Return,
                ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
            );
        }
        let copied = gtk::glib::MainContext::default()
            .block_on(owner.clipboard().read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied, expected, "action={action:?}");
        wait_for("path copy closes picker", || !owns_keyboard(&window));
    }
    let mut picker = QuickSelect::new();
    picker.scan("./src/one.rs:2 ./src/two.rs:3 ./tests/one.rs:7");
    owner.clipboard().set_text("untouched");
    present(
        &window,
        owner.upcast_ref(),
        Source {
            initial: picker.into(),
            reload: Box::new(|| None),
        },
        bindings,
    );
    wait_for("file names picker in the active window", || {
        window.is_active()
            && window
                .visible_dialog()
                .is_some_and(|dialog| dialog.is_mapped())
    });
    press(Key::Down, ModifierType::empty());
    press(Key::Insert, ModifierType::empty());
    press(Key::n, ModifierType::ALT_MASK);
    wait_for("Alt+N closes picker", || !owns_keyboard(&window));
    let copied = gtk::glib::MainContext::default()
        .block_on(owner.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(copied, "two.rs");
    window.close();
}

#[cfg(all(forge_shared_terminal, target_os = "linux"))]
#[test]
#[ignore = "requires an isolated GTK display and a runtime PTY"]
fn history_snapshot_excludes_overscan_and_wrapped_tails() {
    use jterm_gtk_view::{LinkActions, RuntimeShell, TerminalPane, Theme};

    gtk::init().unwrap();
    let argv = [
        "/bin/sh",
        "-c",
        "stty raw -echo && printf ready && exec cat",
    ]
    .map(String::from);
    let mut path = std::ffi::OsString::from("PATH=");
    path.push(std::env::var_os("PATH").expect("test PATH for stty and cat"));
    let environment = vec![
        std::ffi::CString::new("TERM=xterm-256color").unwrap(),
        std::ffi::CString::new(path.as_encoded_bytes()).unwrap(),
    ];
    let runtime = RuntimeShell::spawn_program(&argv, &std::env::temp_dir(), environment).unwrap();
    let (widget, pane) = TerminalPane::with_runtime(
        runtime,
        Theme {
            font: gtk::pango::FontDescription::from_string("Monospace 10"),
            foreground: gtk::gdk::RGBA::WHITE,
            background: gtk::gdk::RGBA::BLACK,
            palette: jterm_gtk_view::default_ansi_palette(),
            cursor: None,
        },
        |s, _| s.to_owned(),
        LinkActions {
            admit: |_, _| false,
            find_plain: None,
            attach_opener: |_| Box::new(|_| {}),
        },
        |_| {},
    )
    .unwrap();
    pane.set_history_row_limit(500);
    let window = gtk::Window::builder()
        .default_width(500)
        .default_height(290)
        .child(&widget)
        .build();
    window.present();
    let text = || {
        let buffer = pane.screen().buffer();
        let (start, end) = buffer.bounds();
        buffer.text(&start, &end, false)
    };
    wait_for("PTY ready at the allocated grid size", || {
        pane.grid_matches_allocation() && text().contains("ready")
    });
    let (cols, rows) = pane.grid_size();
    let width = usize::from(cols);
    let height = usize::from(rows);
    let head = format!("./{}", "x".repeat(width * 2 - 2));
    // One hard newline exactly at the margin, then a path wrapping
    // through that same margin. Its head spans two physical rows.
    let edge = format!("{:>width$}", "./edge.rs");
    let data = format!(
        "\x1b[H\x1b[2Jstart\r\n./visible.rs\r\n\x1b[8m./secret.rs\x1b[0m\r\n{}{edge}\r\n./outside.rs\r\n{head}-tail.rs\r\n{}done",
        "line\r\n".repeat(height - 4),
        "more\r\n".repeat(height * 2),
    );
    pane.write_input(data.into_bytes()).unwrap();
    wait_for("history collected", || text().contains("done"));
    pane.scroll(i64::MIN);
    wait_for("first history window", || text().starts_with("start"));
    let snapshot = || capture_screen(&pane).unwrap().ready;
    // Check the backing buffer really has the extra paragraph in each case.
    assert_eq!(text().lines().nth(height), Some("./outside.rs"));
    assert_eq!(
        snapshot().copy_all().as_deref(),
        Some("./edge.rs\n./visible.rs")
    );
    pane.scroll(3);
    wait_for("wrapped tail in overscan", || {
        text().lines().nth(height) == Some("-tail.rs")
    });
    assert_eq!(
        snapshot().copy_all().as_deref(),
        Some("./outside.rs\n./edge.rs")
    );
    pane.scroll(1);
    wait_for("whole wrapped path visible", || {
        text().lines().nth(height - 1) == Some("-tail.rs")
    });
    assert_eq!(snapshot().copy_at(0), Some(format!("{head}-tail.rs")));
    pane.stop();
    window.close();
}
