//! Quick Select menus for editing filters and marking their matches.
use super::*;
use crate::find_input::FindInput;

const EXAMPLES: &[(&str, &str)] = &[
    ("Type", "type:path"),
    ("Source", "source:history"),
    ("Scheme", "scheme:https"),
    ("Host", "host:example.org"),
    ("Port", "port:443"),
    ("Directory", "dir:src"),
    ("Parent directory", "parent:src"),
    ("Directory tree", "tree:src"),
    ("File name", "name:main.rs"),
    ("Extension", "ext:rs,md"),
    ("Line range", "line:7-20"),
    ("Column", "col:2"),
    ("Exclude", "-dir:target"),
    ("Exclude text", "-\"generated\""),
];

fn insert_example(entry: &gtk::Entry, example: &str) {
    let text = entry.text();
    let space = if text.is_empty() || text.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let mut end = text.chars().count() as i32;
    let addition = format!("{space}{example}");
    // GtkEntry would otherwise accept just the prefix that still fits.
    // A truncated exclusion could silently broaden the clipboard contents.
    if end + addition.chars().count() as i32 > MAX_QUERY_CHARS as i32 {
        entry.error_bell();
        return;
    }
    entry.insert_text(&addition, &mut end);
    // Leave the exclusion prefix and both quote marks in the entry.
    let (value, end) = match example
        .strip_prefix("-\"")
        .and_then(|s| s.strip_suffix('"'))
    {
        Some(phrase) => (phrase, end - 1),
        None => (example.split_once(':').unwrap().1, end),
    };
    entry.select_region(end - value.chars().count() as i32, end);
}

fn popup_for(menu: &gtk::MenuButton, query: &gtk::Entry) -> gtk::Popover {
    let popup = gtk::Popover::new();
    crate::enter_ownership::install_widget(&popup);
    popup.add_css_class("forge-popup");
    popup.connect_closed({
        let query = query.downgrade();
        let menu = menu.downgrade();
        move |_| {
            // GTK restores the toggle's focus after ::closed. Only reclaim it
            // from that button, never from a new focus owner or reopened menu.
            let query = query.clone();
            let menu = menu.clone();
            gtk::glib::idle_add_local_once(move || {
                let (Some(entry), Some(menu)) = (query.upgrade(), menu.upgrade()) else {
                    return;
                };
                if entry.is_mapped()
                    && !menu.is_active()
                    && menu
                        .root()
                        .and_then(|root| root.focus())
                        .is_some_and(|widget| widget.is_ancestor(&menu))
                {
                    entry.grab_focus_without_selecting();
                }
            });
        }
    });
    menu.set_popover(Some(&popup));
    popup
}

fn item(name: &str, detail: &str, monospace: bool) -> gtk::Button {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let value = gtk::Label::new(Some(detail));
    if monospace {
        value.add_css_class("monospace");
    }
    value.add_css_class("dim-label");
    value.set_hexpand(true);
    value.set_xalign(1.0);
    row.append(&gtk::Label::new(Some(name)));
    row.append(&value);
    let button = gtk::Button::builder().child(&row).build();
    button.add_css_class("flat");
    button
}

fn on_choice(
    button: &gtk::Button,
    popup: &gtk::Popover,
    query: &gtk::Entry,
    input: &FindInput,
    apply: impl Fn(&gtk::Entry) + 'static,
) {
    button.connect_clicked({
        let popup = popup.downgrade();
        let query = query.downgrade();
        let input = input.clone();
        move |_| {
            let (Some(popup), Some(query)) = (popup.upgrade(), query.upgrade()) else {
                return;
            };
            // A held Return must not repeat into the entry, which would
            // immediately copy a matching row and dismiss the picker.
            crate::enter_ownership::claim_pressed();
            // GtkButton can emit clicked during KeyRelease. Popping down
            // immediately can briefly deactivate the window and invalidate
            // that release. Let it settle first, but apply the choice now.
            if crate::enter_ownership::claimed_release_pending() {
                gtk::glib::idle_add_local_once(move || popup.popdown());
            } else {
                popup.popdown();
            }
            if query.is_mapped() && !input.resume_preedit() {
                query.grab_focus_without_selecting();
                apply(&query);
            }
        }
    });
}

pub(super) fn menu(query: &gtk::Entry, input: &FindInput) -> gtk::MenuButton {
    let menu = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add a filter (F1)")
        .build();
    menu.update_property(&[gtk::accessible::Property::Label("Add a filter")]);
    let popup = popup_for(&menu, query);
    let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title = gtk::Label::new(Some("Add a filter"));
    title.add_css_class("heading");
    title.set_margin_top(6);
    title.set_margin_bottom(6);
    items.append(&title);
    for &(name, example) in EXAMPLES {
        let button = item(name, example, true);
        button.update_property(&[gtk::accessible::Property::Label(&format!(
            "{name}, {example}"
        ))]);
        on_choice(&button, &popup, query, input, move |query| {
            insert_example(query, example)
        });
        items.append(&button);
    }
    set_menu_items(&popup, &items);
    menu
}

fn set_menu_items(popup: &gtk::Popover, items: &gtk::Box) {
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(360)
        .child(items)
        .build();
    popup.set_child(Some(&scroll));
}

pub(super) fn install_mark_menu(
    query: &gtk::Entry,
    results: &Rc<Results>,
    copy_paths: impl Fn() + 'static,
    copy_directories: impl Fn() + 'static,
    copy_file_names: impl Fn() + 'static,
) {
    let menu = &results.mark_menu;
    menu.set_icon_name("pan-down-symbolic");
    menu.set_tooltip_text(Some("More mark actions"));
    menu.update_property(&[gtk::accessible::Property::Label("More mark actions")]);
    let popup = popup_for(menu, query);
    let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let choice = |name: &str, shortcut: &str| {
        let button = item(name, &shortcut.replace("Control", "Ctrl"), false);
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        if !shortcut.is_empty() {
            button.update_property(&[gtk::accessible::Property::KeyShortcuts(shortcut)]);
        }
        items.append(&button);
        button
    };
    let action = |name: &str, shortcut: &str, update: fn(&Rc<Results>)| {
        let button = choice(name, shortcut);
        let weak_results = Rc::downgrade(results);
        on_choice(&button, &popup, query, &results.input, move |_| {
            if let Some(results) = weak_results.upgrade() {
                update(&results);
            }
        });
        button
    };
    let invert = action("Invert matches", "Control+Shift+F2", |results| {
        results.update_marks(QuickSelect::invert_matches)
    });
    let unmark = action("Unmark matches", "Control+F2", |results| {
        results.update_marks(QuickSelect::unmark_matches)
    });
    let keep = action("Keep visible marks", "Control+F3", |results| {
        results.update_marks(QuickSelect::keep_visible_marks)
    });
    let show = action("Show marked", "F3", Results::toggle_review);
    let back = action("Back to filter", "F3", Results::toggle_review);
    let range = action("Mark range", "Shift+F3", Results::mark_range);
    let range_help = "Mark visible rows from the last manually checked row to the selected row";
    range.set_tooltip_text(Some(range_help));
    range.update_property(&[gtk::accessible::Property::Description(range_help)]);
    let undo = action("Undo marks", "F4", |results| {
        results.update_marks(QuickSelect::undo_marks)
    });
    let redo = action("Redo marks", "Shift+F4", |results| {
        results.update_marks(QuickSelect::redo_marks)
    });
    let paths = choice("Copy paths", "Control+Shift+Enter");
    on_choice(&paths, &popup, query, &results.input, move |_| copy_paths());
    let directories = choice("Copy directories", "");
    on_choice(&directories, &popup, query, &results.input, move |_| {
        copy_directories()
    });
    let names = choice("Copy file names", "");
    on_choice(&names, &popup, query, &results.input, move |_| {
        copy_file_names()
    });
    popup.connect_show({
        let results = Rc::downgrade(results);
        move |_| {
            if let Some(results) = results.upgrade() {
                let snapshot = results.snapshot.borrow();
                let reviewing = results.return_row.get().is_some();
                show.set_visible(!reviewing);
                show.set_sensitive(snapshot.marked_len() != 0 && snapshot.filter_error().is_none());
                back.set_visible(reviewing);
                range.set_sensitive(
                    results
                        .range_target()
                        .is_some_and(|target| snapshot.can_mark_range(target)),
                );
                invert.set_sensitive(snapshot.len() != 0);
                let visible = snapshot.visible_marked_len();
                let hidden = snapshot.marked_len() - visible;
                unmark.set_sensitive(visible != 0);
                keep.set_sensitive(visible != 0 && hidden != 0);
                let help = if visible != 0 && hidden != 0 {
                    format!("Keep {visible} visible and unmark {hidden} hidden. Press F4 to undo.")
                } else {
                    "Requires both visible and hidden marks.".to_owned()
                };
                keep.set_tooltip_text(Some(&help));
                keep.update_property(&[gtk::accessible::Property::Description(&help)]);
                undo.set_sensitive(snapshot.can_undo_marks());
                redo.set_sensitive(snapshot.can_redo_marks());
                let (count, directory_count, name_count) = snapshot.path_counts();
                let scope = if snapshot.marked_len() != 0 {
                    "visible marks"
                } else {
                    "matches"
                };
                let describe = |button: &gtk::Button, count: usize, noun: &str, detail: &str| {
                    let help = format!("Copy {count} unique {noun} from {scope}, one per line. {detail}");
                    button.set_sensitive(count != 0);
                    button.set_tooltip_text(Some(&help));
                    button.update_property(&[gtk::accessible::Property::Description(&help)]);
                };
                describe(
                    &paths, count, if count == 1 { "path" } else { "paths" },
                    "Remove line and column numbers and skip URLs and other non-path items.",
                );
                describe(
                    &directories, directory_count,
                    if directory_count == 1 { "parent directory" } else { "parent directories" },
                    "Skip URLs and paths without an explicit parent.",
                );
                describe(
                    &names, name_count, if name_count == 1 { "file name" } else { "file names" },
                    "Remove directories and source positions. Skip URLs and paths without a file name.",
                );
            }
        }
    });
    set_menu_items(&popup, &items);
}
