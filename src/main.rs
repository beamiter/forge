use adw::prelude::*;
use gtk4::gdk::Key;
use gtk4::gdk::ModifierType;
use gtk4::gio::{self, Cancellable};
use gtk4::{
    glib, CssProvider, EventControllerKey, EventControllerScroll, EventControllerScrollFlags,
    Notebook, Orientation, ScrolledWindow, SearchBar, SearchEntry,
};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::config::{choose_shell_argv, config_file_path, load_config, load_safe_config};
use crate::keybindings::Action;
use crate::logging::init_logging;
use crate::state::{
    detach_all_pane_leaves, finalize_tabs_state, kill_all_terminal_children, load_tabs_state,
    save_all_block_histories, save_tabs_state,
};
use crate::ui::{self, UiState};
use jterm_core::keybindings::{Chord, KeySym, Mods, NamedKey};

/// GApplication receives only a program name. All real launch arguments are
/// consumed by `cli::handle_early_args` before GTK is initialized.
const GTK_APPLICATION_ARGV: [&str; 1] = ["forge"];
const TAB_SWITCH_FOCUS_STABLE_FRAMES: u8 = 2;
const TAB_SWITCH_FOCUS_MAX_FRAMES: u8 = 16;

fn sync_maximize_button(window: &adw::ApplicationWindow, button: &gtk4::Button) {
    let (icon_name, label) = if window.is_maximized() {
        ("window-restore-symbolic", "Restore window")
    } else {
        ("window-maximize-symbolic", "Maximize window")
    };
    button.set_icon_name(icon_name);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk4::accessible::Property::Label(label)]);
}

/// Only the Find entry owns these shortcuts. Leave modified function keys
/// and input method events to the normal GTK dispatch path.
fn find_f3_reverse(key: Key, state: ModifierType) -> Option<bool> {
    let other = ModifierType::CONTROL_MASK
        | ModifierType::ALT_MASK
        | ModifierType::SUPER_MASK
        | ModifierType::META_MASK
        | ModifierType::HYPER_MASK;
    (key == Key::F3 && !state.intersects(other)).then_some(state.contains(ModifierType::SHIFT_MASK))
}

fn shortcut_modifiers(state: ModifierType) -> ModifierType {
    state
        & (ModifierType::CONTROL_MASK
            | ModifierType::SHIFT_MASK
            | ModifierType::ALT_MASK
            | ModifierType::SUPER_MASK
            | ModifierType::META_MASK)
}

pub(crate) fn text_clipboard_shortcut(
    text: &gtk4::Text,
    action: Action,
    modifiers: ModifierType,
) -> bool {
    match action {
        // Alt+Copy explicitly requests terminal output.
        Action::Copy if !modifiers.contains(ModifierType::ALT_MASK) => text.emit_copy_clipboard(),
        Action::Paste => text.emit_paste_clipboard(),
        _ => return false,
    }
    true
}

/// GTK edge: translate a gdk key event into the family's toolkit-neutral
/// [`Chord`], or `None` for keys no chord can bind.
///
/// The GTK-only facts live here, not in the shared grammar:
///
/// - `ISO_Left_Tab` (what GTK reports for Shift+Tab) folds to `Tab` so one
///   chord entry covers both.
/// - Ctrl/Shift/Alt and GDK's Super/Meta masks participate. The latter two map
///   to the grammar's single cross-platform `Super` modifier.
/// - Keypad digits fold onto main-row digits, matching the shared chord
///   family. `KP_Enter` and keypad operators remain distinct and unbindable.
/// - Letters and symbols go through `Key::to_unicode()` and are lowercased,
///   matching the chord core's storage invariant.
/// - `F1`..`F24` are recognized via the keysym name.
pub(crate) fn chord_from_gdk(keyval: Key, state: ModifierType) -> Option<Chord> {
    let masked = shortcut_modifiers(state);
    let mods = Mods {
        ctrl: masked.contains(ModifierType::CONTROL_MASK),
        shift: masked.contains(ModifierType::SHIFT_MASK),
        alt: masked.contains(ModifierType::ALT_MASK),
        sup: masked.intersects(ModifierType::SUPER_MASK | ModifierType::META_MASK),
    };
    let key = match keyval {
        Key::Tab | Key::ISO_Left_Tab => KeySym::Named(NamedKey::Tab),
        Key::Escape => KeySym::Named(NamedKey::Escape),
        Key::Return => KeySym::Named(NamedKey::Return),
        Key::space => KeySym::Named(NamedKey::Space),
        Key::BackSpace => KeySym::Named(NamedKey::Backspace),
        Key::Delete => KeySym::Named(NamedKey::Delete),
        Key::Home => KeySym::Named(NamedKey::Home),
        Key::End => KeySym::Named(NamedKey::End),
        Key::Insert => KeySym::Named(NamedKey::Insert),
        Key::Page_Up => KeySym::Named(NamedKey::PageUp),
        Key::Page_Down => KeySym::Named(NamedKey::PageDown),
        Key::Up => KeySym::Named(NamedKey::Up),
        Key::Down => KeySym::Named(NamedKey::Down),
        Key::Left => KeySym::Named(NamedKey::Left),
        Key::Right => KeySym::Named(NamedKey::Right),
        Key::KP_0 => KeySym::Char('0'),
        Key::KP_1 => KeySym::Char('1'),
        Key::KP_2 => KeySym::Char('2'),
        Key::KP_3 => KeySym::Char('3'),
        Key::KP_4 => KeySym::Char('4'),
        Key::KP_5 => KeySym::Char('5'),
        Key::KP_6 => KeySym::Char('6'),
        Key::KP_7 => KeySym::Char('7'),
        Key::KP_8 => KeySym::Char('8'),
        Key::KP_9 => KeySym::Char('9'),
        other => {
            let name = other.name();
            if let Some(n) = name.as_deref().and_then(function_key_number) {
                KeySym::Function(n)
            } else if name.as_deref().is_some_and(|n| n.starts_with("KP_")) {
                return None;
            } else {
                let c = other.to_unicode()?;
                if c.is_control() {
                    return None;
                }
                // Store Unicode-lowercased, mirroring the parser; reject
                // multi-char lowerings the same way it does.
                let mut low = c.to_lowercase();
                match (low.next(), low.next()) {
                    (Some(lc), None) => KeySym::Char(lc),
                    _ => return None,
                }
            }
        }
    };
    Some(Chord { mods, key })
}

/// `F1`..`F24` from a gdk keysym name; anything else (including `F25`+ and
/// names that merely start with `F`) is not a bindable function key.
fn function_key_number(name: &str) -> Option<u8> {
    let digits = name.strip_prefix('F')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match digits.parse::<u8>() {
        Ok(n @ 1..=24) => Some(n),
        _ => None,
    }
}

/// Keep the old IM context focused through the trigger's release. Trigger
/// keys can overlap when the user keeps a common set of modifiers held.
/// Never wait for modifier notifications: GTK may omit them during capture.
#[derive(Debug, Default)]
struct DeferredFocusShortcuts {
    held: HashMap<u32, Action>,
}

impl DeferredFocusShortcuts {
    fn press(&mut self, keycode: u32, action: Action) {
        self.held.entry(keycode).or_insert(action);
    }

    fn owns_repeat(&self, keycode: u32) -> bool {
        self.held.contains_key(&keycode)
    }

    fn release(&mut self, keycode: u32) -> Option<Action> {
        self.held.remove(&keycode)
    }

    fn reset(&mut self) {
        self.held.clear();
    }
}

fn tab_focus_request_is_current(
    current_generation: u64,
    request_generation: u64,
    selected_page: Option<u32>,
    request_page: u32,
) -> bool {
    current_generation == request_generation && selected_page == Some(request_page)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TabFocusFrame {
    stable_frames: u8,
    should_grab: bool,
    complete: bool,
}

/// Advance one frame of a page-switch focus request.
///
/// An unmapped VTE must not receive `grab_focus()`: GTK can record it as the
/// logical focus widget before VTE's IM context is ready, suppressing the real
/// mapped `focus-in` that fcitx/ibus need. Once mapped, retry until focus has
/// remained on the exact live VTE for two consecutive frames.
fn next_tab_focus_frame(mapped: bool, has_focus: bool, stable_frames: u8) -> TabFocusFrame {
    if !mapped {
        return TabFocusFrame {
            stable_frames: 0,
            should_grab: false,
            complete: false,
        };
    }

    if !has_focus {
        return TabFocusFrame {
            stable_frames: 0,
            should_grab: true,
            complete: false,
        };
    }

    let stable_frames = stable_frames.saturating_add(1);
    TabFocusFrame {
        stable_frames,
        should_grab: false,
        complete: stable_frames >= TAB_SWITCH_FOCUS_STABLE_FRAMES,
    }
}

impl UiState {
    /// Cancel every frame-clock focus request created before a structural pane
    /// mutation that may keep the same Notebook page selected.
    pub(crate) fn invalidate_tab_focus_requests(&self) -> u64 {
        let generation = self.tab_focus_generation.get().wrapping_add(1);
        self.tab_focus_generation.set(generation);
        generation
    }

    /// Focus one exact live VTE once its (possibly reparented) page is mapped.
    /// The shared generation lets DnD replace a hover target's request with a
    /// request for the pane that actually moved, even though the page number did
    /// not change.
    pub(crate) fn request_tab_terminal_focus(
        &self,
        target_terminal: impl IsA<gtk4::Widget>,
        page_num: u32,
    ) {
        let generation = self.invalidate_tab_focus_requests();
        let ui_for_focus = self.clone();
        queue_tab_terminal_focus(
            &self.notebook,
            self.tab_focus_generation.clone(),
            generation,
            target_terminal,
            page_num,
            self.search_bar.clone(),
            move || {
                ui_for_focus.search_apply();
                ui_for_focus.search_entry.grab_focus();
            },
        );
    }

    fn request_startup_terminal_focus(&self, terminal: impl IsA<gtk4::Widget>, page: u32) {
        let generation = self.invalidate_tab_focus_requests();
        queue_startup_terminal_focus(
            &self.notebook,
            self.window.upcast_ref(),
            self.tab_focus_generation.clone(),
            generation,
            terminal,
            page,
            self.search_bar.clone(),
        );
    }
}

/// Startup owns only the initial keyboard destination. User input and a
/// newer focused control supersede it; no preedit/IM state is touched.
struct StartupFocusGuard {
    window: glib::WeakRef<gtk4::Window>,
    click: gtk4::GestureClick,
    key: gtk4::EventControllerKey,
    focus_changed: Option<glib::SignalHandlerId>,
}

impl Drop for StartupFocusGuard {
    fn drop(&mut self) {
        if let Some(window) = self.window.upgrade() {
            window.remove_controller(&self.click);
            window.remove_controller(&self.key);
            if let Some(handler) = self.focus_changed.take() {
                window.disconnect(handler);
            }
        }
    }
}

/// GTK can temporarily move focus to the passive Chat or Block pane root
/// while remapping its dock. A startup request may reconcile that same pane again.
/// Explicit controls and roots of other panes remain newer focus owners.
fn startup_focus_is_transient_pane_root(target: &gtk4::Widget, owner: &gtk4::Widget) -> bool {
    owner.is::<gtk4::Box>()
        && owner.has_css_class("term-view-root")
        && (owner.has_css_class("term-chat-root") || owner.has_css_class("developer-block-canvas"))
        && target.is_ancestor(owner)
}

pub(crate) fn queue_startup_terminal_focus(
    notebook: &Notebook,
    window: &gtk4::Window,
    generation: Rc<Cell<u64>>,
    request: u64,
    terminal: impl IsA<gtk4::Widget>,
    page: u32,
    search: SearchBar,
) {
    let terminal = terminal.upcast::<gtk4::Widget>();
    // A presented window can already accept keys before its first frame
    // tick. Leaving focus on a decoration lets an early Space or Return
    // activate that button and cancels the pending terminal focus request.
    // Only grab mapped input so that the IM context gets a real focus-in.
    if tab_focus_request_is_current(generation.get(), request, notebook.current_page(), page)
        && !search.is_search_mode()
        && terminal.is_mapped()
        && !terminal.has_focus()
    {
        crate::terminal::focus_terminal_without_viewport_reveal(&terminal);
    }
    let cancel = {
        let generation = generation.clone();
        move || {
            if generation.get() == request {
                generation.set(request.wrapping_add(1));
            }
        }
    };
    let click = gtk4::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let cancel_click = cancel.clone();
    click.connect_pressed(move |_, _, _, _| cancel_click());
    window.add_controller(click.clone());
    let key = gtk4::EventControllerKey::new();
    key.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let cancel_key = cancel.clone();
    key.connect_key_pressed(move |_, _, _, _| {
        cancel_key();
        glib::Propagation::Proceed
    });
    window.add_controller(key.clone());
    let target = terminal.downgrade();
    let initial_owner = gtk4::prelude::GtkWindowExt::focus(window).map(|owner| owner.downgrade());
    let acquired = Cell::new(terminal.has_focus());
    let focus_changed = window.connect_focus_widget_notify(move |window| {
        if let Some(owner) = gtk4::prelude::GtkWindowExt::focus(window) {
            if target.upgrade().as_ref() == Some(&owner) {
                acquired.set(true);
            } else if target
                .upgrade()
                .is_some_and(|target| startup_focus_is_transient_pane_root(&target, &owner))
            {
                // The click/key guards still retire this request before an
                // intentional user selection, including a click on this root.
                // Keep waiting for mapped native input and two stable frames.
            } else if acquired.get()
                || initial_owner
                    .as_ref()
                    .is_some_and(|initial| initial.upgrade().as_ref() != Some(&owner))
            {
                cancel();
            }
        }
    });
    let guard = StartupFocusGuard {
        window: window.downgrade(),
        click,
        key,
        focus_changed: Some(focus_changed),
    };
    queue_tab_terminal_focus(
        notebook,
        generation,
        request,
        terminal,
        page,
        search,
        move || {
            // Keep the guard alive exactly as long as the bounded frame request.
            let _ = &guard;
            // Opening search already supersedes initial terminal ownership.
        },
    );
}

/// GTK's RUN_LAST default handler maps the destination after ordinary signal
/// handlers. Reconcile search synchronously after that mapping, so the live
/// VTE's map handler cannot overwrite it. No queued search grab survives the
/// switch to steal a newer user focus change. Normal terminal target selection
/// and its generation invalidation stay in the original pre-default handler.
pub(crate) fn connect_tab_search_focus_after_switch(
    notebook: &Notebook,
    search_bar: &SearchBar,
    search_entry: &SearchEntry,
) {
    let search_bar = search_bar.clone();
    let search_entry = search_entry.clone();
    notebook.connect_closure(
        "switch-page",
        true,
        glib::closure_local!(
            move |notebook: Notebook, page: gtk4::Widget, page_num: u32| {
                // A reentrant switch or topology mutation may supersede this
                // emission before the after-handler is reached.
                if notebook.current_page() == Some(page_num)
                    && notebook.nth_page(Some(page_num)).as_ref() == Some(&page)
                    && notebook.is_mapped()
                    && search_bar.is_search_mode()
                {
                    search_entry.grab_focus();
                }
            }
        ),
    );
}

/// GtkNotebook's RUN_LAST switch handler also restores a page's last focus
/// after mapping it. Scope native viewport reveal suppression across that
/// synchronous emission, not just our own map/frame focus calls.
pub(crate) fn connect_tab_viewport_focus_guard(notebook: &Notebook) {
    let pending = Rc::new(RefCell::new(Vec::<Vec<(gtk4::Viewport, bool)>>::new()));
    let before = pending.clone();
    notebook.connect_switch_page(move |_, page, _| {
        let mut widgets = vec![page.clone()];
        let mut viewports = Vec::new();
        while let Some(widget) = widgets.pop() {
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                widgets.push(current);
            }
            if let Ok(viewport) = widget.downcast::<gtk4::Viewport>() {
                let reveal = viewport.is_scroll_to_focus();
                viewport.set_scroll_to_focus(false);
                viewports.push((viewport, reveal));
            }
        }
        before.borrow_mut().push(viewports);
    });
    notebook.connect_closure(
        "switch-page",
        true,
        glib::closure_local!(move |_: Notebook, _: gtk4::Widget, _: u32| {
            // A stack also handles a nested synchronous switch correctly.
            let viewports = pending.borrow_mut().pop().unwrap_or_default();
            for (viewport, reveal) in viewports {
                viewport.set_scroll_to_focus(reveal);
            }
        }),
    );
}

/// The switch-page focus decision, shared with native mapping regressions.
/// Search is applied to the explicit destination before GTK commits it.
pub(crate) fn focus_switched_page(
    search_bar: &SearchBar,
    search_entry: &SearchEntry,
    invalidate: impl FnOnce(),
    apply_search: impl FnOnce(),
    terminal: impl FnOnce() -> Option<gtk4::Widget>,
    focus_terminal: impl FnOnce(gtk4::Widget),
) {
    if search_bar.is_search_mode() {
        invalidate();
        apply_search();
        search_entry.grab_focus();
    } else if let Some(terminal) = terminal() {
        focus_terminal(terminal);
    } else {
        invalidate();
    }
}

/// Schedule the exact production mapped-terminal focus reconciliation.
pub(crate) fn queue_tab_terminal_focus(
    notebook: &Notebook,
    focus_generation: Rc<Cell<u64>>,
    generation: u64,
    target_terminal: impl IsA<gtk4::Widget>,
    page_num: u32,
    search_bar: SearchBar,
    focus_search: impl Fn() + 'static,
) {
    let target_terminal = target_terminal.upcast::<gtk4::Widget>();
    // A request installed before the first map must not keep its own
    // Notebook alive forever: no frame clock runs if the window is closed
    // before mapping, so the bounded tick count cannot clean up that case.
    let notebook_for_focus = notebook.downgrade();
    let frame_count = Cell::new(0u8);
    let stable_frames = Cell::new(0u8);
    notebook.add_tick_callback(move |_, _| {
        let Some(notebook_for_focus) = notebook_for_focus.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if !tab_focus_request_is_current(
            focus_generation.get(),
            generation,
            notebook_for_focus.current_page(),
            page_num,
        ) {
            return glib::ControlFlow::Break;
        }

        if search_bar.is_search_mode() {
            focus_search();
            return glib::ControlFlow::Break;
        }

        frame_count.set(frame_count.get() + 1);
        let focus_frame = next_tab_focus_frame(
            target_terminal.is_mapped(),
            target_terminal.has_focus(),
            stable_frames.get(),
        );
        stable_frames.set(focus_frame.stable_frames);
        if focus_frame.should_grab {
            crate::terminal::focus_terminal_without_viewport_reveal(&target_terminal);
        }
        if focus_frame.complete {
            return glib::ControlFlow::Break;
        }

        if frame_count.get() >= TAB_SWITCH_FOCUS_MAX_FRAMES {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn env_is_unset(k: &str) -> bool {
    std::env::var_os(k).is_none_or(|v| v.is_empty())
}

fn gtk_path_has_fcitx_module(path: &Path) -> bool {
    path.join("4.0.0/immodules/im-fcitx5.so").exists()
        || path.join("4.0.0/immodules/im-fcitx.so").exists()
        || path.join("4.0.0/immodules/libim-fcitx5.so").exists()
        || path.join("4.0.0/immodules/libim-fcitx.so").exists()
}

fn gtk_path_has_ibus_module(path: &Path) -> bool {
    path.join("4.0.0/immodules/im-ibus.so").exists()
        || path.join("4.0.0/immodules/libim-ibus.so").exists()
}

fn gtk_path_has_xim_module(path: &Path) -> bool {
    path.join("4.0.0/immodules/im-xim.so").exists()
        || path.join("4.0.0/immodules/libim-xim.so").exists()
}

fn candidate_fcitx_gtk_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Some(path) = option_env!("FCITX5_GTK_PATH").filter(|p| !p.is_empty()) {
        paths.push(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("FCITX5_GTK_PATH").filter(|p| !p.is_empty()) {
        paths.push(PathBuf::from(path));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|p| !p.is_empty()) {
        paths.push(PathBuf::from(home).join(".nix-profile/lib/gtk-4.0"));
    }

    paths.extend(
        [
            "/run/current-system/sw/lib/gtk-4.0",
            "/usr/lib/gtk-4.0",
            "/usr/lib64/gtk-4.0",
            "/usr/lib/x86_64-linux-gnu/gtk-4.0",
            "/usr/local/lib/gtk-4.0",
        ]
        .into_iter()
        .map(PathBuf::from),
    );

    paths
}

fn prepend_gtk_path_if_missing(path: &Path) {
    let existing = std::env::var_os("GTK_PATH").unwrap_or_default();
    let already_present = std::env::split_paths(&existing).any(|p| p == path);
    if already_present {
        return;
    }

    let mut paths = vec![path.to_path_buf()];
    paths.extend(std::env::split_paths(&existing));
    match std::env::join_paths(paths) {
        Ok(combined) => unsafe { std::env::set_var("GTK_PATH", combined) },
        Err(err) => log::warn!("Failed to build GTK_PATH for input method: {err}"),
    }
}

fn should_use_xim_for_fcitx4(fcitx_gtk_path_found: bool, xim_gtk_path_found: bool) -> bool {
    !fcitx_gtk_path_found
        && xim_gtk_path_found
        && std::env::var("XMODIFIERS")
            .map(|s| s.contains("fcitx"))
            .unwrap_or(false)
        && !std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty())
}

/// Make the GTK4 input-method module discoverable before GTK initializes, so
/// CJK preedit/commit works even when the binary is launched outside the nix
/// dev shell.
fn init_input_method_env() {
    let candidates = candidate_fcitx_gtk_paths();
    let fcitx_gtk_path = candidates.iter().find(|p| gtk_path_has_fcitx_module(p));
    let ibus_gtk_path = candidates.iter().find(|p| gtk_path_has_ibus_module(p));
    let xim_gtk_path = candidates.iter().find(|p| gtk_path_has_xim_module(p));

    if let Some(path) = fcitx_gtk_path {
        prepend_gtk_path_if_missing(path);
        log::debug!("Using fcitx GTK4 input module path {}", path.display());
    } else if let Some(path) = ibus_gtk_path {
        prepend_gtk_path_if_missing(path);
        log::debug!("Using ibus GTK4 input module path {}", path.display());
    } else if let Some(path) = xim_gtk_path {
        prepend_gtk_path_if_missing(path);
        log::debug!("Using xim GTK4 input module path {}", path.display());
    }

    let use_xim_for_fcitx4 =
        should_use_xim_for_fcitx4(fcitx_gtk_path.is_some(), xim_gtk_path.is_some());
    let gtk_im_module = std::env::var("GTK_IM_MODULE").unwrap_or_default();
    if gtk_im_module == "fcitx" && use_xim_for_fcitx4 {
        unsafe { std::env::set_var("GTK_IM_MODULE", "xim") };
        log::warn!(
            "GTK_IM_MODULE=fcitx but no GTK4 fcitx module was found; using xim via XMODIFIERS for fcitx4"
        );
    } else if gtk_im_module == "fcitx" && fcitx_gtk_path.is_none() {
        log::warn!(
            "GTK_IM_MODULE=fcitx but no GTK4 fcitx module was found. fcitx4 needs a GTK4 fcitx/xim module; install fcitx5-gtk or use ibus for GTK4 apps."
        );
    } else if env_is_unset("GTK_IM_MODULE") {
        let xmods = std::env::var("XMODIFIERS").unwrap_or_default();
        let module = if use_xim_for_fcitx4 {
            "xim"
        } else if xmods.contains("ibus")
            || (!std::env::var_os("IBUS_ADDRESS").is_none_or(|v| v.is_empty())
                && fcitx_gtk_path.is_none())
            || (fcitx_gtk_path.is_none() && ibus_gtk_path.is_some())
        {
            "ibus"
        } else {
            "fcitx"
        };
        unsafe { std::env::set_var("GTK_IM_MODULE", module) };
    }

    if env_is_unset("XMODIFIERS") {
        let module = std::env::var("GTK_IM_MODULE").unwrap_or_else(|_| "fcitx".to_string());
        if matches!(module.as_str(), "fcitx" | "ibus") {
            unsafe { std::env::set_var("XMODIFIERS", format!("@im={module}")) };
        }
    }
}

/// forge's durability lane for ASCII organism memory.
///
/// Core decides *what* each memory update writes and *when* to ask; this
/// decides *how*: the same background persistence worker that already carries
/// session snapshots, Block history and the config store. Routing organism
/// writes through it is what gives them forge's coalescing — two pending
/// updates to one memory file collapse into one — forge's admission bound, and
/// forge's shutdown accounting, none of which core can provide for us.
struct OrganismLane;

impl jterm_core::organism_memory::MemoryScheduler for OrganismLane {
    fn schedule(&self, write: jterm_core::organism_memory::MemoryWrite) -> std::io::Result<()> {
        // Read the coalescing key and the content-free failure label out of
        // `write` before the closure takes ownership of it, so the borrow ends
        // before the move rather than being extended into the worker.
        let key = crate::persistence::PersistenceKey::for_path(write.kind(), write.path());
        let operation = write.operation();
        crate::persistence::enqueue(key, operation, move || write.run())
    }
}

pub fn run() -> glib::ExitCode {
    if let Some(code) = jterm_core::agent_workspace::run_embedded_if_requested() {
        std::process::exit(code);
    }
    // The saved-window picker binds a launch to the inspected file. Consume
    // its one-shot value before freezing the environment for PTY children.
    let reviewed_window = std::env::var_os(crate::state::WINDOW_REVIEW_ENV);
    if reviewed_window.is_some() {
        // SAFETY: single-threaded startup, before GTK or any worker thread.
        unsafe { std::env::remove_var(crate::state::WINDOW_REVIEW_ENV) };
    }
    // Freeze the launch-time environment before CLI parsing writes FORGE_*,
    // before input-method setup rewrites GTK_PATH/GTK_IM_MODULE/XMODIFIERS,
    // and before GTK or any worker thread starts: terminal and PTY children
    // spawned later must inherit the environment as it was at launch, not
    // these process-only mutations. (Other spawn paths — notebook cell
    // workers, the `flatpak-spawn` host bridge — still start from the live
    // environment.) A second capture would mean this ordering broke, so
    // treat it as a startup error.
    // A nested frontend owns its own PTYs. Never inherit a parent pane's
    // JVide hints into remote commands, native editors or task runners.
    if let Err(err) = jterm_core::child_env::capture_inherited_environment_with_scrub(
        crate::terminal_vim::PANE_HINTS,
        &[],
    ) {
        eprintln!("forge: failed to capture the inherited environment: {err}");
        return glib::ExitCode::FAILURE;
    }
    #[cfg(target_os = "linux")]
    if jterm_gtk_view::prefer_cairo_renderer() {
        // SAFETY: the child environment is frozen and GTK and workers have
        // not started. The renderer default applies only to this frontend.
        unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    }
    jterm_core::identity::init(jterm_core::identity::AppIdentity {
        app_name: "forge",
        app_id: crate::host::APP_ID,
        // This crate's version, not core's: it is what child shells read as
        // TERM_PROGRAM_VERSION, so a tool feature-gating on the
        // TERM_PROGRAM/TERM_PROGRAM_VERSION pair must not be told the shared
        // library's version alongside our name.
        app_version: env!("CARGO_PKG_VERSION"),
    });
    // Lend organism memory forge's persistence worker. Nothing fails to
    // compile without this and the organism still remembers: core falls back
    // to a writer thread of its own, correct and bounded but outside forge's
    // coalescing and outside the shutdown drain below. That makes the omission
    // invisible at runtime, so it is pinned by the structural test
    // `startup_registers_the_organism_write_lane_beside_identity` instead of
    // by the compiler. Registration is first-call-wins, so it must precede the
    // first `OrganismMemory::load`.
    jterm_core::organism_memory::init_scheduler(Box::new(OrganismLane));
    if let Some(result) =
        jterm_core::vim9::forward_shell_vim(&std::env::args_os().skip(1).collect::<Vec<_>>())
    {
        let status = result.unwrap_or_else(|error| {
            eprintln!("forge: {error}");
            1
        });
        return glib::ExitCode::from(status.clamp(0, 255) as u8);
    }
    let shell_request =
        match jterm_core::vim9::shell_vim_request(&std::env::args_os().skip(1).collect::<Vec<_>>())
        {
            Ok(request) => request,
            Err(error) => {
                eprintln!("forge: {error}");
                return glib::ExitCode::from(2u8);
            }
        };
    if let Some(request) = shell_request {
        if let Some(path) = std::env::var_os("JTERM_VIM9_CONFIG") {
            std::env::set_var("FORGE_CONFIG", path);
        }
        init_logging();
        init_input_method_env();
        let status = crate::vim9_ide::run_shell(request, crate::host::APP_ID);
        return glib::ExitCode::from(status.clamp(0, 255) as u8);
    }
    if let Some(code) = crate::cli::handle_early_args() {
        return code;
    }
    let launch_options = crate::cli::launch_options().clone();
    init_logging();
    init_input_method_env();

    // NON_UNIQUE: each launch is its own process with its own window, instead of
    // the second invocation activating the first instance and then exiting.
    let app = adw::Application::builder()
        .application_id(crate::host::APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let ide_entry = std::cell::RefCell::new(launch_options.ide.then(|| {
        let root = launch_options
            .working_directory
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        jterm_core::vim9::Vim9EntryRequest::command_line(root)
    }));
    let restore_failed = Rc::new(Cell::new(false));
    let activation_failed = restore_failed.clone();
    app.connect_activate(move |app| {
        let launch = launch_options.clone();
        if launch.restore_window.is_some() {
            if let Some(existing) = app.active_window() {
                existing.present();
                return;
            }
        }
        if launch.ide {
            if let Some(request) = ide_entry.borrow_mut().take() {
                crate::vim9_ide::open(app.upcast_ref(), None, request);
            } else if let Some(window) = app.active_window() {
                window.present();
            }
            return;
        }
        let (mut config, themes, keybinding_map) = if launch.safe_mode {
            load_safe_config()
        } else {
            load_config()
        };
        config.tab_placement = crate::config::TabPlacement::Sidebar;

        // Cache shell selection once to avoid extra process probes per new tab.
        let shell_argv = Rc::new(RefCell::new(if launch.safe_mode {
            vec!["sh".to_string()]
        } else {
            choose_shell_argv(config.shell.as_deref())
        }));
        if !launch.safe_mode {
            config.prepare_workspace_terminal(&shell_argv.borrow());
            if launch.terminal {
                config.apply_terminal_launch();
            } else if let Some(mode) = launch.mode {
                use crate::config::TerminalMode;
                // Keep the window override out of Settings and child environments.
                config.terminal_mode_preference = Some(config.terminal_mode_for_save().clone());
                config.terminal_mode = match mode {
                    crate::cli::Mode::Block => TerminalMode::Block,
                    crate::cli::Mode::Chat => TerminalMode::Chat,
                    crate::cli::Mode::Unified => TerminalMode::Unified,
                    crate::cli::Mode::Vte => TerminalMode::Vte,
                }.public_presentation_for_shell(&shell_argv.borrow());
            }
        }

        let window_opacity = Rc::new(Cell::new(config.window_opacity));
        crate::eva_companion::configure(config.eva_companion_enabled);
        let config = Rc::new(RefCell::new(config));
        let available_themes = Rc::new(themes);
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .default_width(jterm_core::developer_workspace::REFERENCE_WIDTH as i32)
            .default_height(jterm_core::developer_workspace::REFERENCE_HEIGHT as i32)
            .title("forge")
            .name("win_name")
            .modal(false)
            .resizable(true)
            .opacity(window_opacity.get())
            .build();
        window.connect_visible_dialog_notify(jterm_gtk_view::guard_dialog_teardown(
            adw::ApplicationWindow::visible_dialog,
        ));
        window.add_css_class("forge-window");

        // Create notebook for tabs (tabs hidden — custom tab bar is used instead)
        let notebook = Notebook::builder()
            .hexpand(true)
            .vexpand(true)
            .scrollable(true)
            .show_border(false)
            .show_tabs(false)
            .build();
        notebook.add_css_class("hidden-tabs");

        // Create search bar
        let search_entry = SearchEntry::new();
        search_entry.set_hexpand(true);
        search_entry.set_width_chars(16);
        search_entry.set_placeholder_text(Some("Find in blocks…"));
        search_entry.update_property(&[gtk4::accessible::Property::Label(
            "Find in terminal history",
        )]);

        let search_status = gtk4::Label::new(None);
        search_status.add_css_class("dim-label");
        search_status.set_accessible_role(gtk4::AccessibleRole::Status);
        search_status.set_width_chars(6);
        search_status.set_max_width_chars(24);
        search_status.set_hexpand(true);
        search_status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        search_status.set_xalign(1.0);
        search_status.connect_label_notify(|label| {
            let text = label.label();
            label.set_tooltip_text((!text.is_empty()).then_some(text.as_str()));
        });

        let search_prev_btn = gtk4::Button::from_icon_name("go-up-symbolic");
        search_prev_btn.set_tooltip_text(Some("Previous match (Shift+Enter or Shift+F3)"));
        search_prev_btn.set_focus_on_click(false);
        search_prev_btn.update_property(&[
            gtk4::accessible::Property::Label("Previous search match"),
            gtk4::accessible::Property::KeyShortcuts("Shift+Enter Shift+F3"),
        ]);
        let search_next_btn = gtk4::Button::from_icon_name("go-down-symbolic");
        search_next_btn.set_tooltip_text(Some("Next match (Enter or F3)"));
        search_next_btn.set_focus_on_click(false);
        search_next_btn.update_property(&[
            gtk4::accessible::Property::Label("Next search match"),
            gtk4::accessible::Property::KeyShortcuts("Enter F3"),
        ]);
        let search_preview_btn = gtk4::Button::with_label("Preview");
        search_preview_btn.set_tooltip_text(Some("Search a frozen copy of retained completed-record text"));

        let search_close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
        search_close_btn.set_tooltip_text(Some("Close search (Escape)"));
        search_close_btn.set_focus_on_click(false);
        search_close_btn.update_property(&[gtk4::accessible::Property::Label("Close search")]);

        let search_actions = gtk4::Box::new(Orientation::Horizontal, 4);
        search_actions.append(&search_status);
        search_actions.append(&search_prev_btn);
        search_actions.append(&search_next_btn);
        search_actions.append(&search_preview_btn);
        search_actions.append(&search_close_btn);

        // Keep navigation together when the entry needs its own row.
        let search_layout = gtk4::FlowBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .activate_on_single_click(false)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .column_spacing(4)
            .row_spacing(2)
            .margin_start(4)
            .margin_end(4)
            .margin_top(2)
            .margin_bottom(2)
            .build();
        search_layout.insert(
            &gtk4::FlowBoxChild::builder()
                .focusable(false)
                .child(&search_entry)
                .build(),
            -1,
        );
        search_layout.insert(
            &gtk4::FlowBoxChild::builder()
                .focusable(false)
                .child(&search_actions)
                .build(),
            -1,
        );
        let search_bar = SearchBar::new();
        search_bar.set_child(Some(&search_layout));
        search_bar.set_show_close_button(false);
        search_bar.connect_entry(&search_entry);
        // The hidden revealer still measures the Find toolbar.
        search_bar.set_visible(search_bar.is_search_mode());
        search_bar.connect_search_mode_enabled_notify(|bar| bar.set_visible(bar.is_search_mode()));

        // Custom tab bar CSS
        let css_provider = CssProvider::new();
        let bottom_bar_height = jterm_core::bottom_bar::BAR_HEIGHT;
        css_provider.load_from_string(&format!(
            "{}{} .bottom-bar {{ min-height: {bottom_bar_height}px; }}",
            ui::PANE_HEADER_CSS,
            ".tab-strip-btn { transition: none; padding: 4px 8px; border-radius: 4px; border-bottom: 1px solid alpha(currentColor, 0.1); margin-bottom: 2px; }
             .tab-strip-btn:checked { font-weight: bold; border-radius: 4px; background-color: alpha(currentColor, 0.14); outline: 2px solid alpha(currentColor, 0.8); outline-offset: -2px; }
             .tab-strip-close { min-width: 16px; min-height: 16px; padding: 0; margin: 0; }
             .file-tree-drop-hover { background-color: alpha(currentColor, 0.16); border-radius: 4px; outline: 1px dashed alpha(currentColor, 0.45); outline-offset: -1px; }
             .tab-resize-handle { min-width: 8px; margin-left: 2px; border-left: 1px solid alpha(currentColor, 0.24); }
             .tab-resize-handle:hover { border-left-color: currentColor; }
             .sidebar-box { min-width: 140px; padding: 2px 4px; }
             .top-bar { padding: 2px 4px; }
             .hidden-tabs > header { min-height: 0; border: none; background: none; padding: 0; margin: 0; }
             .hidden-tabs > header > * { min-height: 0; min-width: 0; padding: 0; margin: 0; }
             .terminal-box scrollbar slider { min-width: 6px; min-height: 24px; border-radius: 999px; transition: background-color 140ms ease, min-width 180ms ease; }
             .terminal-box scrollbar.overlay-indicator:not(.dragging):not(.hovering) slider { min-width: 3px; }
             .terminal-box scrollbar { padding: 0; }
             .tab-activity { font-style: italic; }
             @keyframes bell-flash { 0% { opacity: 1.0; } 50% { opacity: 0.5; } 100% { opacity: 1.0; } }
             .tab-bell-flash { animation: bell-flash 0.3s ease-in-out 2; }
             .tab-pinned { font-weight: bold; }
             .tab-dragging { opacity: 0.5; }
             .tab-drop-target { background-color: alpha(currentColor, 0.15); }
             .top-tabs .tab-drop-before { box-shadow: inset 3px 0 currentColor; }
             .top-tabs .tab-drop-after { box-shadow: inset -3px 0 currentColor; }
             .tab-strip:not(.top-tabs) .tab-drop-before { box-shadow: inset 0 3px currentColor; }
             .tab-strip:not(.top-tabs) .tab-drop-after { box-shadow: inset 0 -3px currentColor; }
             .tab-process-indicator { font-size: 0.8em; opacity: 0.6; margin-left: 4px; }
             .tab-pin-icon { font-size: 0.9em; opacity: 0.8; margin-right: 2px; }
             .tab-selected { background-color: alpha(currentColor, 0.14); outline: 2px solid alpha(currentColor, 0.8); outline-offset: -2px; }
             .tab-conn-dot { font-size: 0.7em; margin-right: 2px; }
             .tab-conn-dot.tab-reconnect-countdown { font-size: 0.9em; }
 .window-controls { margin-left: 2px; }
             .window-control { min-width: 24px; min-height: 24px; padding: 0; border-radius: 999px; }
             @keyframes conn-pulse { 0% { opacity: 1.0; } 50% { opacity: 0.35; } 100% { opacity: 1.0; } }
             .tab-conn-dot.tab-connecting { animation: conn-pulse 1.2s ease-in-out infinite; }
             .tab-strip-search { padding: 4px 8px; margin: 2px 4px; }
             .top-tabs .tab-strip-btn { border-bottom: none; margin-bottom: 0; margin-right: 2px; }
             .bottom-bar { padding: 0 8px; border-top: 1px solid alpha(currentColor, 0.20); font-size: 0.85em; }
             .file-tree-box { border-top: 1px solid alpha(currentColor, 0.15); }
             .file-tree-header { padding: 2px 4px; }
             .file-tree-root { font-size: 0.85em; opacity: 0.7; }
             .file-tree { padding: 2px; }",
        ));
        gtk4::style_context_add_provider_for_display(
            &gtk4::gdk::Display::default().expect("display"),
            &css_provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        // Keep the visible command/navigation entry points in the same order as
        // Anvil: command center, sidebar, then tab placement.
        let command_palette_btn = gtk4::Button::from_icon_name("system-search-symbolic");
        command_palette_btn.set_focus_on_click(false);
        command_palette_btn.set_focusable(true);
        command_palette_btn.set_tooltip_text(Some("Open command center (Ctrl+Shift+P)"));
        command_palette_btn.update_property(&[
            gtk4::accessible::Property::Label("Open command center"),
            gtk4::accessible::Property::KeyShortcuts("Control+Shift+P"),
        ]);
        command_palette_btn.add_css_class("flat");

        let vim9_ide_btn = gtk4::Button::from_icon_name("text-editor-symbolic");
        vim9_ide_btn.set_focus_on_click(false);
        vim9_ide_btn.set_tooltip_text(Some("Open Vim9 IDE (Ctrl+Alt+I)"));
        vim9_ide_btn.update_property(&[
            gtk4::accessible::Property::Label("Open Vim9 IDE"),
            gtk4::accessible::Property::KeyShortcuts("Control+Alt+I"),
        ]);
        vim9_ide_btn.add_css_class("flat");

        let toggle_sidebar_btn = gtk4::Button::from_icon_name("sidebar-show-symbolic");
        toggle_sidebar_btn.set_focus_on_click(false);
        toggle_sidebar_btn.set_focusable(true);
        toggle_sidebar_btn.set_tooltip_text(Some("Toggle sidebar (Ctrl+\\)"));
        toggle_sidebar_btn.update_property(&[
            gtk4::accessible::Property::Label("Show or hide sidebar"),
            gtk4::accessible::Property::KeyShortcuts("Control+\\"),
        ]);
        toggle_sidebar_btn.add_css_class("flat");

        let add_tab_button = gtk4::Button::from_icon_name("list-add-symbolic");
        add_tab_button.set_focus_on_click(false);
        add_tab_button.set_focusable(true);
        add_tab_button.set_tooltip_text(Some("New tab (Ctrl+Shift+T)"));
        add_tab_button.update_property(&[
            gtk4::accessible::Property::Label("New terminal tab"),
            gtk4::accessible::Property::KeyShortcuts("Control+Shift+T"),
        ]);
        add_tab_button.add_css_class("flat");

        // Toggles the tab bar between the left sidebar and the top bar.
        let toggle_placement_btn = gtk4::Button::from_icon_name("view-list-symbolic");
        toggle_placement_btn.set_focus_on_click(false);
        toggle_placement_btn.set_focusable(true);
        toggle_placement_btn.set_tooltip_text(Some("Toggle tabs: sidebar / top bar"));
        toggle_placement_btn.update_property(&[
            gtk4::accessible::Property::Label("Move tabs between sidebar and top bar"),
            gtk4::accessible::Property::KeyShortcuts("Control+Alt+B"),
        ]);
        toggle_placement_btn.add_css_class("flat");

        // Holder for the tab strip when it lives in the top bar (horizontal).
        let top_tab_scroll = ScrolledWindow::new();
        top_tab_scroll.set_hexpand(true);
        top_tab_scroll.set_vexpand(false);
        // Never propagates the sum of tab minimum widths into the window.
        // External keeps native horizontal scrolling without a visible scrollbar.
        top_tab_scroll.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::Never);
        top_tab_scroll.set_overflow(gtk4::Overflow::Hidden);
        top_tab_scroll.set_width_request(0);
        top_tab_scroll.set_min_content_width(0);
        top_tab_scroll.set_max_content_width(1);
        top_tab_scroll.set_propagate_natural_width(false);
        top_tab_scroll.add_css_class("top-tab-scroll");
        top_tab_scroll.set_visible(false);
        top_tab_scroll.set_margin_start(164);
        top_tab_scroll.set_margin_end(104);

        // Build the global toolbar. The retained top-tab scroller is measured
        // by reference_shell::center_header below, outside this overlay.
        let top_bar = gtk4::Overlay::new();
        top_bar.add_css_class("top-bar");
        top_bar.set_height_request(40);
        top_bar.set_hexpand(true);
        let top_bar_background = gtk4::Box::new(Orientation::Horizontal, 0);
        top_bar.set_child(Some(&top_bar_background));

        let leading_actions = gtk4::Box::new(Orientation::Horizontal, 4);
        leading_actions.set_halign(gtk4::Align::Start);
        leading_actions.set_valign(gtk4::Align::Center);
        leading_actions.append(&command_palette_btn);
        leading_actions.append(&toggle_sidebar_btn);
        leading_actions.append(&toggle_placement_btn);
        leading_actions.append(&vim9_ide_btn);
        top_bar.add_overlay(&leading_actions);
        // A compact, stateful counterpart to Ctrl+Alt+G. Its checked state
        // follows the lifetime of the approval-gated Shell Agent session;
        // the full name remains available through its tooltip/accessibility.
        let agent_toggle = gtk4::ToggleButton::new();
        agent_toggle.set_icon_name("system-run-symbolic");
        agent_toggle.set_focus_on_click(false);
        agent_toggle.set_focusable(true);
        agent_toggle.set_tooltip_text(Some("Activate Shell Agent (Ctrl+Alt+G)"));
        agent_toggle.update_property(&[
            gtk4::accessible::Property::Label("Shell Agent"),
            gtk4::accessible::Property::KeyShortcuts("Control+Alt+G"),
        ]);
        agent_toggle.add_css_class("flat");

        // AdwApplicationWindow does not add a HeaderBar on its own. Keep the
        // compact custom bar, but give it the two pieces a real titlebar needs:
        //
        // - Explicit buttons avoid GtkWindowControls disabling minimize and
        //   maximize when its inherited window actions are unavailable in the
        //   current desktop/window state.
        // - WindowHandle gives non-interactive parts of the bar native
        //   move/double-click/right-click titlebar behavior on Wayland and X11.
        //
        // Interactive children (buttons, tab drag sources, search) continue to
        // receive their own gestures before the handle considers a window move.
        let trailing_actions = gtk4::Box::new(Orientation::Horizontal, 4);
        trailing_actions.set_halign(gtk4::Align::End);
        trailing_actions.set_valign(gtk4::Align::Center);
        trailing_actions.add_css_class("top-bar-actions");
        trailing_actions.add_css_class("window-controls");

        let minimize_window_button =
            gtk4::Button::from_icon_name("window-minimize-symbolic");
        minimize_window_button.add_css_class("flat");
        minimize_window_button.add_css_class("window-control");
        minimize_window_button.set_focus_on_click(false);
        minimize_window_button.set_tooltip_text(Some("Minimize window"));
        minimize_window_button
            .update_property(&[gtk4::accessible::Property::Label("Minimize window")]);

        let maximize_window_button =
            gtk4::Button::from_icon_name("window-maximize-symbolic");
        maximize_window_button.add_css_class("flat");
        maximize_window_button.add_css_class("window-control");
        maximize_window_button.set_focus_on_click(false);
        sync_maximize_button(&window, &maximize_window_button);

        let close_window_button = gtk4::Button::from_icon_name("window-close-symbolic");
        close_window_button.add_css_class("flat");
        close_window_button.add_css_class("window-control");
        close_window_button.set_focus_on_click(false);
        close_window_button.set_tooltip_text(Some("Close window"));
        close_window_button
            .update_property(&[gtk4::accessible::Property::Label("Close window")]);

        let sessions_button = gtk4::Button::from_icon_name("view-grid-symbolic");
        sessions_button.set_tooltip_text(Some("Agent Sessions: resume Codex / Claude (Ctrl+Alt+Shift+G)"));
        sessions_button.update_property(&[gtk4::accessible::Property::Label("Agent Sessions")]);
        sessions_button.add_css_class("flat");
        // Tasks with an attention count, shown only where tasks can be used.
        let tasks_button = gtk4::Button::new();
        tasks_button.set_visible(false);
        tasks_button.set_focus_on_click(false);
        tasks_button.add_css_class("flat");
        tasks_button.set_tooltip_text(Some(ui::TASKS_BUTTON_TOOLTIP));
        tasks_button.update_property(&[
            gtk4::accessible::Property::Label(ui::TASKS_BUTTON_LABEL),
            gtk4::accessible::Property::KeyShortcuts("Control+Alt+Shift+T"),
        ]);
        let tasks_content = gtk4::Box::new(Orientation::Horizontal, 4);
        tasks_content.append(&gtk4::Image::from_icon_name("view-list-bullet-symbolic"));
        let tasks_badge = gtk4::Label::new(None);
        tasks_badge.set_visible(false);
        tasks_badge.add_css_class("caption-heading");
        tasks_badge.add_css_class("accent");
        tasks_content.append(&tasks_badge);
        tasks_button.set_child(Some(&tasks_content));
        trailing_actions.append(&sessions_button);
        trailing_actions.append(&tasks_button);
        trailing_actions.append(&agent_toggle);
        trailing_actions.append(&add_tab_button);
        trailing_actions.append(&minimize_window_button);
        trailing_actions.append(&maximize_window_button);
        trailing_actions.append(&close_window_button);
        top_bar.add_overlay(&trailing_actions);

        let top_bar_handle = gtk4::WindowHandle::new();
        top_bar_handle.set_child(Some(&top_bar));
        top_bar_handle.add_css_class("forge-font-chrome");
        ui::install_top_tab_geometry_reveal(&top_tab_scroll);

        {
            let window = window.clone();
            minimize_window_button.connect_clicked(move |_| window.minimize());
        }
        {
            let window = window.clone();
            maximize_window_button.connect_clicked(move |_| {
                if window.is_maximized() {
                    window.unmaximize();
                } else {
                    window.maximize();
                }
            });
        }
        {
            let button = maximize_window_button.clone();
            window.connect_maximized_notify(move |window| sync_maximize_button(window, &button));
        }
        {
            let window = window.clone();
            close_window_button.connect_clicked(move |_| window.close());
        }

        // Vertical sidebar with tab buttons (collapsible)
        let tab_strip = gtk4::Box::new(Orientation::Vertical, 2);
        tab_strip.add_css_class("tab-strip");
        tab_strip.set_hexpand(false);
        tab_strip.set_vexpand(true);
        tab_strip.set_valign(gtk4::Align::Start);

        let tab_strip_scroll = ScrolledWindow::new();
        tab_strip_scroll.set_hexpand(false);
        tab_strip_scroll.set_vexpand(true);
        tab_strip_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        tab_strip_scroll.set_child(Some(&tab_strip));

        let sidebar = gtk4::Box::new(Orientation::Vertical, 0);
        sidebar.add_css_class("sidebar-box");
        sidebar.add_css_class("forge-font-chrome");

        // Tab search entry for filtering. It always lives in the sidebar's Tabs
        // view, in both tab placements: the top bar is reserved for the tabs
        // themselves and the window controls, and a filter field there would eat
        // horizontal space the tab strip needs.
        // Keep the filter in normal keyboard focus order. Pointer and shortcut
        // access are useful, but they cannot be the only ways to reach a visible
        // text field.
        let tab_search_entry = SearchEntry::new();
        tab_search_entry.set_placeholder_text(Some("Title, is:split, panes:2+…"));
        tab_search_entry.update_property(&[gtk4::accessible::Property::Label("Filter tabs")]);
        tab_search_entry.add_css_class("tab-strip-search");
        let tab_search_wrapper = gtk4::Box::new(Orientation::Horizontal, 0);
        tab_search_wrapper.append(&tab_search_entry);

        // Mirror list, shown in place of the strip's holder when the strip is
        // docked to the top bar. Exactly one of the two is ever visible.
        let sidebar_tab_mirror = gtk4::Box::new(Orientation::Vertical, 2);
        sidebar_tab_mirror.add_css_class("tab-strip");
        sidebar_tab_mirror.set_hexpand(false);
        sidebar_tab_mirror.set_vexpand(true);
        sidebar_tab_mirror.set_valign(gtk4::Align::Start);

        let sidebar_tab_mirror_scroll = ScrolledWindow::new();
        sidebar_tab_mirror_scroll.set_hexpand(false);
        sidebar_tab_mirror_scroll.set_vexpand(true);
        sidebar_tab_mirror_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        sidebar_tab_mirror_scroll.set_child(Some(&sidebar_tab_mirror));
        sidebar_tab_mirror_scroll.set_visible(false);

        // Tabs view: filter entry + tab strip (or its mirror).
        let sidebar_tabs_page = gtk4::Box::new(Orientation::Vertical, 0);
        sidebar_tabs_page.set_vexpand(true);
        sidebar_tabs_page.append(&tab_search_wrapper);
        sidebar_tabs_page.append(&tab_strip_scroll);
        sidebar_tabs_page.append(&sidebar_tab_mirror_scroll);

        // File tree section (header + tree), shown in the sidebar.
        let file_tree_location = Rc::new(RefCell::new(ui::FsLocation::Local));
        let file_tree_execution_overlay = Rc::new(RefCell::new(ui::FsExecutionOverlay::default()));
        let (file_tree_model, file_tree) = ui::build_file_tree_widgets(
            file_tree_location.clone(),
            file_tree_execution_overlay.clone(),
            config.clone(),
        );

        let file_tree_scroll = ScrolledWindow::new();
        file_tree_scroll.set_hexpand(false);
        file_tree_scroll.set_vexpand(true);
        file_tree_scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        file_tree_scroll.set_child(Some(&file_tree));

        let file_tree_root_label = gtk4::Label::new(Some("~"));
        file_tree_root_label.set_hexpand(true);
        file_tree_root_label.set_xalign(0.0);
        file_tree_root_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
        file_tree_root_label.add_css_class("file-tree-root");

        let file_tree_path_btn = gtk4::Button::new();
        file_tree_path_btn.set_child(Some(&file_tree_root_label));
        file_tree_path_btn.set_hexpand(true);
        file_tree_path_btn.set_focus_on_click(false);
        file_tree_path_btn.set_tooltip_text(Some("Open path or choose an ancestor"));
        file_tree_path_btn
            .update_property(&[gtk4::accessible::Property::Label("Open filesystem path")]);
        file_tree_path_btn.add_css_class("flat");

        let file_tree_back_btn = gtk4::Button::from_icon_name("go-previous-symbolic");
        file_tree_back_btn.set_focus_on_click(false);
        file_tree_back_btn.set_tooltip_text(Some("Back"));
        file_tree_back_btn.update_property(&[gtk4::accessible::Property::Label("Back")]);
        file_tree_back_btn.add_css_class("flat");

        let file_tree_forward_btn = gtk4::Button::from_icon_name("go-next-symbolic");
        file_tree_forward_btn.set_focus_on_click(false);
        file_tree_forward_btn.set_tooltip_text(Some("Forward"));
        file_tree_forward_btn.update_property(&[gtk4::accessible::Property::Label("Forward")]);
        file_tree_forward_btn.add_css_class("flat");

        let file_tree_cwd_btn = gtk4::Button::from_icon_name("go-home-symbolic");
        file_tree_cwd_btn.set_focus_on_click(false);
        file_tree_cwd_btn.set_focusable(true);
        file_tree_cwd_btn.set_tooltip_text(Some("Jump to current tab directory"));
        file_tree_cwd_btn.update_property(&[gtk4::accessible::Property::Label(
            "Show current terminal directory",
        )]);
        file_tree_cwd_btn.add_css_class("flat");

        let file_tree_up_btn = gtk4::Button::from_icon_name("go-up-symbolic");
        file_tree_up_btn.set_focus_on_click(false);
        file_tree_up_btn.set_focusable(true);
        file_tree_up_btn.set_tooltip_text(Some("Go to parent directory"));
        file_tree_up_btn
            .update_property(&[gtk4::accessible::Property::Label("Go to parent directory")]);
        file_tree_up_btn.add_css_class("flat");

        let file_tree_home_btn = gtk4::Button::from_icon_name("user-home-symbolic");
        file_tree_home_btn.set_focus_on_click(false);
        file_tree_home_btn.set_focusable(true);
        file_tree_home_btn.set_tooltip_text(Some("Go to filesystem home directory (Alt+Home)"));
        file_tree_home_btn.update_property(&[gtk4::accessible::Property::Label(
            "Go to filesystem home directory",
        )]);
        file_tree_home_btn.add_css_class("flat");

        let file_tree_header = gtk4::Box::new(Orientation::Vertical, 2);
        file_tree_header.add_css_class("file-tree-header");
        let file_tree_path_row = gtk4::Box::new(Orientation::Horizontal, 2);
        let file_tree_actions = gtk4::Box::new(Orientation::Horizontal, 2);
        file_tree_header.append(&file_tree_path_row);
        file_tree_header.append(&file_tree_actions);
        file_tree_path_row.append(&file_tree_path_btn);
        file_tree_actions.append(&file_tree_back_btn);
        file_tree_actions.append(&file_tree_forward_btn);
        file_tree_actions.append(&file_tree_up_btn);
        file_tree_actions.append(&file_tree_home_btn);
        file_tree_actions.append(&file_tree_cwd_btn);

        // Type-to-filter toggle; the inline entry row it opens lives between
        // the header and the tree.
        let file_tree_filter_toggle = gtk4::ToggleButton::new();
        file_tree_filter_toggle.set_icon_name("system-search-symbolic");
        file_tree_filter_toggle.set_focus_on_click(false);
        file_tree_filter_toggle.set_focusable(true);
        file_tree_filter_toggle.set_tooltip_text(Some("Filter the loaded tree by name"));
        file_tree_filter_toggle
            .update_property(&[gtk4::accessible::Property::Label("Filter files")]);
        file_tree_filter_toggle.add_css_class("flat");
        file_tree_actions.append(&file_tree_filter_toggle);

        let file_tree_hidden_toggle = gtk4::ToggleButton::new();
        file_tree_hidden_toggle.set_icon_name("view-reveal-symbolic");
        file_tree_hidden_toggle.set_focus_on_click(false);
        file_tree_hidden_toggle.set_focusable(true);
        file_tree_hidden_toggle.set_tooltip_text(Some("Show hidden files"));
        file_tree_hidden_toggle
            .update_property(&[gtk4::accessible::Property::Label("Show hidden files")]);
        file_tree_hidden_toggle.add_css_class("flat");
        file_tree_actions.append(&file_tree_hidden_toggle);

        // Location selector (Local + configured ssh/docker hosts), filled by
        // UiState::refresh_file_tree_location_selector once UiState exists.
        let file_tree_location_selector = ui::build_file_tree_location_selector();
        file_tree_path_row.prepend(&file_tree_location_selector);

        // One-step bridge from the browsed filesystem to a terminal. Local
        // starts at the visible root; SSH/Docker locations open their managed
        // profile (whose remote shell owns its start-directory policy).
        let file_tree_terminal_btn =
            gtk4::Button::from_icon_name("utilities-terminal-symbolic");
        file_tree_terminal_btn.set_focus_on_click(false);
        file_tree_terminal_btn.set_focusable(true);
        file_tree_terminal_btn.set_tooltip_text(Some(
            "Open terminal for this location (remote profiles open at their configured start)",
        ));
        file_tree_terminal_btn.update_property(&[gtk4::accessible::Property::Label(
            "Open terminal for file tree location",
        )]);
        file_tree_terminal_btn.add_css_class("flat");
        file_tree_actions.append(&file_tree_terminal_btn);

        // Inline type-to-filter row, hidden until toggled; Esc closes it.
        let file_tree_filter_entry = gtk4::Entry::new();
        file_tree_filter_entry.set_placeholder_text(Some("Filter loaded names…"));
        file_tree_filter_entry.set_hexpand(true);
        file_tree_filter_entry.update_property(&[gtk4::accessible::Property::Label(
            "Filter loaded files by name",
        )]);
        let file_tree_filter_bar = gtk4::Box::new(Orientation::Horizontal, 4);
        file_tree_filter_bar.add_css_class("file-tree-filter");
        file_tree_filter_bar.set_margin_start(6);
        file_tree_filter_bar.set_margin_end(6);
        file_tree_filter_bar.set_margin_bottom(2);
        file_tree_filter_bar.append(&file_tree_filter_entry);
        file_tree_filter_bar.set_visible(false);
        let file_tree_filter_empty = gtk4::Label::new(Some("No loaded files match"));
        file_tree_filter_empty.add_css_class("dim-label");
        file_tree_filter_empty.set_wrap(true);
        file_tree_filter_empty.set_xalign(0.0);
        file_tree_filter_empty.set_margin_start(8);
        file_tree_filter_empty.set_margin_end(8);
        file_tree_filter_empty.set_margin_top(8);
        file_tree_filter_empty.set_margin_bottom(8);
        file_tree_filter_empty.set_visible(false);

        let file_tree_box = gtk4::Box::new(Orientation::Vertical, 0);
        file_tree_box.add_css_class("file-tree-box");
        file_tree_box.set_vexpand(true);
        file_tree_box.append(&file_tree_header);
        file_tree_box.append(&file_tree_filter_bar);
        file_tree_box.append(&file_tree_filter_empty);
        file_tree_box.append(&file_tree_scroll);

        // Segmented switcher at the top of the sidebar: Tabs | Files.
        let sidebar_tabs_btn = gtk4::ToggleButton::with_label("Tabs");
        sidebar_tabs_btn.set_focus_on_click(false);
        sidebar_tabs_btn.set_focusable(true);
        sidebar_tabs_btn.set_hexpand(true);
        sidebar_tabs_btn.set_active(true);
        sidebar_tabs_btn.set_tooltip_text(Some("Show terminal tabs"));
        sidebar_tabs_btn
            .update_property(&[gtk4::accessible::Property::Label("Show terminal tabs")]);
        let sidebar_files_btn = gtk4::ToggleButton::with_label("Files");
        sidebar_files_btn.set_focus_on_click(false);
        sidebar_files_btn.set_focusable(true);
        sidebar_files_btn.set_hexpand(true);
        sidebar_files_btn.set_tooltip_text(Some("Browse files from the current directory"));
        sidebar_files_btn
            .update_property(&[gtk4::accessible::Property::Label("Show file browser")]);
        let sidebar_switcher = gtk4::Box::new(Orientation::Horizontal, 0);
        sidebar_switcher.add_css_class("linked");
        sidebar_switcher.add_css_class("sidebar-switcher");
        sidebar_switcher.append(&sidebar_tabs_btn);
        sidebar_switcher.append(&sidebar_files_btn);

        // Stack shows exactly one sidebar view at a time.
        let unified_navigation_owner = Rc::new(RefCell::new(std::rc::Weak::<UiState>::new()));
        let agent_session_library = Rc::new(RefCell::new(jterm_core::agent_sessions::SessionLibraryStore::new()));
        let owner = unified_navigation_owner.clone();
        let session_sidebar = ui::agent_sessions::sidebar(
            &window, None, agent_session_library.clone(), Default::default(), move |request| {
                if let Some(ui) = owner.borrow().upgrade() { ui.add_agent_session_tab(request); }
                else { let _ = request.completion.send(Err("The terminal window closed.".into())); }
            },
        );
        let owner = unified_navigation_owner.clone();
        let workspace_navigation = ui::workspace_navigation::Navigation::new(move |action| {
            if let Some(ui) = owner.borrow().upgrade() { ui.workspace_action(action); }
        });
        session_sidebar.bind_navigation(&workspace_navigation);
        session_sidebar.supplemental.append(&workspace_navigation.root);
        let sessions_page = gtk4::Box::new(Orientation::Vertical, 0);
        let terminals = gtk4::Expander::new(Some("Terminals"));
        terminals.set_child(Some(&sidebar_tabs_page));
        terminals.set_expanded(true);
        sidebar_tabs_page.set_size_request(-1, 120);
        sidebar_tabs_page.set_vexpand(false);
        let owner = unified_navigation_owner.clone();
        let agent_workspace_expander = ui::workspace_visibility::group(
            session_sidebar.root.upcast_ref(), terminals.upcast_ref(), sidebar_tabs_page.upcast_ref(),
            config.borrow().agent_workspace_enabled,
            move |visible| {
                if let Some(ui) = owner.borrow().upgrade() {
                    if ui.config.borrow().agent_workspace_enabled != visible {
                        ui.config.borrow_mut().agent_workspace_enabled = visible;
                        ui.persist_config();
                    }
                }
            },
        );
        sessions_page.append(&agent_workspace_expander);
        sessions_page.append(&terminals);
        let sidebar_stack = gtk4::Stack::new();
        sidebar_stack.set_vexpand(true);
        sidebar_stack.add_named(&sessions_page, Some("sessions"));

        sidebar.append(&sidebar_switcher);
        sidebar.append(&sidebar_stack);
        // Older configs have no explicit visibility key. `load_config` derives
        // their initial state from tab placement, matching anvil: top-bar tabs
        // start with the optional file sidebar closed.
        sidebar.set_visible(config.borrow().sidebar_visible);

        // Content area: resizable sidebar | notebook (draggable divider).
        let right_col = gtk4::Box::new(Orientation::Vertical, 0);
        right_col.add_css_class("reference-central");
        right_col.set_hexpand(true);
        right_col.set_vexpand(true);
        let canvas_header = ui::reference_shell::center_header(&top_tab_scroll);
        right_col.append(&canvas_header);
        let workspace_stack = gtk4::Stack::new();
        workspace_stack.set_transition_type(gtk4::StackTransitionType::None);
        workspace_stack.set_hhomogeneous(false);
        workspace_stack.set_vhomogeneous(false);
        workspace_stack.set_vexpand(true);
        workspace_stack.add_named(&notebook, Some("terminal"));
        right_col.append(&workspace_stack);
        right_col.append(&search_bar);

        // AI sidebar: wraps `right_col` in another horizontal Paned so the
        // chat panel can dock on the right edge without disturbing the
        // existing sidebar / notebook layout. Built always; visibility is
        // controlled by adding/removing it as `ai_paned`'s end_child.
        let ai_panel_widget = ui::AiPanel::build(config.clone());
        // Both right-side panels share the `ai_paned` end slot through one
        // stack: the persisted width/visibility behavior stays identical for
        // AI Chats, and Tasks rides the same chrome without its own config.
        let tasks_panel_widget = ui::TasksPanel::build();
        let side_stack = gtk4::Stack::new();
        side_stack.add_css_class("forge-font-chrome");
        workspace_stack.add_named(&ai_panel_widget.root, Some("chats"));
        ui::workspace_navigation::compact_task_surface(&tasks_panel_widget.root);
        workspace_stack.add_named(&tasks_panel_widget.root, Some("tasks"));
        workspace_stack.set_visible_child_name("terminal");
        {
            let header = canvas_header.clone();
            workspace_stack.connect_visible_child_name_notify(move |workspace| {
                header.set_visible(workspace.visible_child_name().as_deref() == Some("terminal"));
            });
        }
        ui::reference_shell::host_file_tree(&sidebar_stack, &side_stack, &file_tree_box);
        let reference_inspector = ui::reference_shell::inspector(&side_stack);
        let ai_paned = gtk4::Paned::new(Orientation::Horizontal);
        ai_paned.set_vexpand(true);
        ai_paned.set_wide_handle(false);
        ai_paned.add_css_class("reference-layout-paned");
        ai_paned.set_start_child(Some(&right_col));
        ai_paned.set_resize_start_child(true);
        ai_paned.set_resize_end_child(false);
        ai_paned.set_shrink_start_child(true);
        ai_paned.set_shrink_end_child(false);
        let ai_initially_visible = {
            let config = config.borrow();
            config.ai_enabled && config.ai_panel_visible
        };
        ai_paned.set_end_child(Some(&reference_inspector));

        let content_box = gtk4::Paned::new(Orientation::Horizontal);
        content_box.set_vexpand(true);
        content_box.set_wide_handle(false);
        content_box.add_css_class("reference-layout-paned");
        content_box.set_start_child(Some(&sidebar));
        content_box.set_end_child(Some(&ai_paned));
        content_box.set_resize_start_child(false);
        content_box.set_resize_end_child(true);
        ui::configure_sidebar_layout(&sidebar_stack, &content_box);
        content_box.set_shrink_end_child(true);
        content_box.set_position(config.borrow().sidebar_width as i32);


        // Main layout: draggable top bar + content box (vertical), with the
        // status bar spanning the full window width underneath both.
        let (bottom_bar, bottom_bar_left, bottom_bar_right) = ui::build_bottom_bar();
        bottom_bar.add_css_class("forge-font-chrome");
        let main_box = gtk4::Box::new(Orientation::Vertical, 0);
        main_box.append(&top_bar_handle);
        main_box.append(&content_box);
        main_box.append(&bottom_bar);

        // Shared state
        let font_scale = Rc::new(Cell::new(config.borrow().default_font_scale));
        let tab_counter = Rc::new(Cell::new(0));
        // Load once per window even when the body is currently disabled. A
        // config reload followed by a new Block pane can then opt in without
        // silently falling back to volatile state. This is a bounded read and
        // never creates the file.
        let organism_memory = match crate::config::default_ascii_organism_memory_path()
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "no absolute state or home directory",
                )
            })
            .and_then(jterm_core::organism_memory::OrganismMemory::load)
        {
            Ok(memory) => Some(memory),
            Err(error) => {
                // Fail closed: a corrupt/future/unsafe memory file must not be
                // replaced by a fresh default at the next command.
                log::error!("ASCII organism memory disabled: {error}");
                None
            }
        };
        let organism_life = Rc::new(Cell::new(
            organism_memory
                .as_ref()
                .map(jterm_core::organism_memory::OrganismMemory::life_state)
                .unwrap_or_default(),
        ));
        let organism_circadian = organism_memory
            .as_ref()
            .and_then(|memory| memory.circadian_profile_at(jterm_core::organism_memory::unix_ms()));
        let organism_growth = organism_memory
            .as_ref()
            .map(jterm_core::organism_memory::OrganismMemory::growth_progress)
            .unwrap_or_default();

        // Window-level toast host: transient feedback (e.g. the opacity
        // percentage while Ctrl+Alt+=/- is held) floats over the main layout.
        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&main_box));

        let ui = Rc::new(UiState {
            unified_navigation_owner,
            window: window.clone(),
            quit_draining: Rc::new(Cell::new(false)),
            toast_overlay: toast_overlay.clone(),
            opacity_toast: Rc::new(RefCell::new(None)),
            workspace_toast: Rc::new(RefCell::new(None)),
            notebook: notebook.clone(),
            workspace_stack: workspace_stack.clone(),
            session_sidebar,
            workspace_navigation,
            agent_workspace_expander,
            agent_session_tabs: Rc::new(RefCell::new(HashMap::new())),
            agent_session_library,
            tab_counter: tab_counter.clone(),
            font_scale: font_scale.clone(),
            config_persist_generation: Rc::new(Cell::new(0)),
            font_persist_generation: Rc::new(Cell::new(0)),
            pending_font_scale: Rc::new(Cell::new(None)),
            pending_chrome_font_scale: Rc::new(Cell::new(None)),
            window_opacity: window_opacity.clone(),
            shell_argv: shell_argv.clone(),
            config: config.clone(),
            available_themes: available_themes.clone(),
            search_bar: search_bar.clone(),
            search_entry: search_entry.clone(),
            search_status: search_status.clone(),
            search_debounce_source: Rc::new(RefCell::new(None)),
            search_generation: Rc::new(Cell::new(0)),
            search_owner: Rc::new(RefCell::new(None)),
            tab_strip: tab_strip.clone(),
            sidebar: sidebar.clone(),
            tab_strip_scroll: tab_strip_scroll.clone(),
            sidebar_tab_mirror: sidebar_tab_mirror.clone(),
            sidebar_tab_mirror_scroll: sidebar_tab_mirror_scroll.clone(),
            top_tab_scroll: top_tab_scroll.clone(),
            bottom_bar: bottom_bar.clone(),
            bottom_bar_left: bottom_bar_left.clone(),
            bottom_bar_right: bottom_bar_right.clone(),
            bottom_bar_content: Rc::new(RefCell::new(Default::default())),
            tab_placement: Rc::new(Cell::new(config.borrow().tab_placement)),
            sidebar_stack: sidebar_stack.clone(),
            sidebar_tabs_btn: sidebar_tabs_btn.clone(),
            sidebar_files_btn: sidebar_files_btn.clone(),
            sidebar_view: Rc::new(Cell::new(config.borrow().sidebar_view)),
            file_tree_model: file_tree_model.clone(),
            file_tree_root: Rc::new(RefCell::new(std::path::PathBuf::new())),
            file_tree_root_label: file_tree_root_label.clone(),
            file_tree_navigation: Rc::new(RefCell::new(Default::default())),
            file_tree_location: file_tree_location.clone(),
            file_tree_execution_overlay: file_tree_execution_overlay.clone(),
            file_tree_location_selector: file_tree_location_selector.clone(),
            file_tree_location_selector_syncing: Rc::new(Cell::new(false)),
            file_tree_clipboard: Rc::new(RefCell::new(None)),
            file_tree_clipboard_intent: Rc::new(Cell::new(0)),
            file_tree_operation_intent: Rc::new(Cell::new(Some(0))),
            file_tree_active_operations: Rc::new(Cell::new(0)),
            file_tree_remote_follow_intent: Rc::new(Cell::new(0)),
            file_tree_remote_follow_observed: Rc::new(RefCell::new(None)),
            file_tree_filter_bar: file_tree_filter_bar.clone(),
            file_tree_filter_entry: file_tree_filter_entry.clone(),
            file_tree_filter_toggle: file_tree_filter_toggle.clone(),
            tab_search_entry: tab_search_entry.clone(),
            sidebar_terminals: terminals.clone(),
            selected_tabs: Rc::new(RefCell::new(Vec::new())),
            tab_history: Rc::new(RefCell::new(Default::default())),
            tab_drag_state: Rc::new(RefCell::new(Default::default())),
            tab_focus_generation: Rc::new(Cell::new(0)),
            terminal_close_in_progress: Rc::new(Cell::new(false)),
            command_palette_dialog: Rc::new(RefCell::new(None)),
            remote_picker_dialog: Rc::new(RefCell::new(None)),
            remote_desktop_window: Rc::new(glib::WeakRef::new()),
            cross_block_search_dialog: Rc::new(RefCell::new(None)),
            cross_block_search_toggle_latch: Rc::new(RefCell::new(Default::default())),
            cross_block_search_memory: Rc::new(RefCell::new(Default::default())),
            workflow_library: jterm_core::workflows::BackgroundRefresh::new(Vec::new()),
            settings_dialog: Rc::new(RefCell::new(None)),
            organism_settings_controls: Rc::new(RefCell::new(None)),
            debug_dashboard_dialog: Rc::new(RefCell::new(None)),
            agent_session: Rc::new(RefCell::new(None)),
            agent_ui_lifetime: Rc::new(Default::default()),
            command_suggestion: Rc::new(RefCell::new(None)),
            organism_memory: Rc::new(RefCell::new(organism_memory)),
            organism_correction: ui::OrganismCorrectionSignal::new(organism_life.clone()),
            organism_activity: ui::OrganismActivity::new(organism_circadian, organism_growth),
            organism_presence: ui::OrganismPresence::new(),
            organism_agent: ui::OrganismAgentSignal::new(organism_life.clone(), config.clone()),
            organism_life,
            agent_toggle: agent_toggle.clone(),
            tasks_button: tasks_button.clone(),
            tasks_badge: tasks_badge.clone(),
            task_badge_state: RefCell::new(None),
            config_save_error_visible: Rc::new(Cell::new(false)),
            safe_mode_config_notice_visible: Rc::new(Cell::new(false)),
            config_reload_conflict_visible: Rc::new(Cell::new(false)),
            block_history_notice: gtk4::Box::new(Orientation::Horizontal, 8),
            block_history_notice_label: gtk4::Label::new(None),
            config_dirty: ui::ConfigDirtyEpoch::default(),
            startup_welcome_pending: Rc::new(Cell::new(
                std::env::var_os("FORGE_SAFE_MODE").is_none()
                    && config.borrow().show_welcome_on_startup,
            )),
            keybinding_map: Rc::new(RefCell::new(keybinding_map)),
            zoom_state: Rc::new(RefCell::new(None)),
            scrollbar_css: CssProvider::new(),
            reference_font_css: CssProvider::new(),
            session_ids: Rc::new(RefCell::new(HashMap::new())),
            tab_connections: Rc::new(RefCell::new(HashMap::new())),
            ai_panel: ai_panel_widget.clone(),
            side_stack: side_stack.clone(),
            local_preview: Default::default(),
            reference_inspector: reference_inspector.clone(),
            tasks_panel: tasks_panel_widget.clone(),
            agent_tasks: Rc::new(RefCell::new(ui::AgentTaskDomain::new())),
            ai_paned: ai_paned.clone(),
            ai_panel_visible: Rc::new(Cell::new(ai_initially_visible)),
            ai_panel_width_restoring: Rc::new(Cell::new(false)),
        });

        ui::reference_shell::install(
            &ui, &main_box, &content_box, &top_bar, &top_bar_background,
            &leading_actions, &trailing_actions, &command_palette_btn,
            &toggle_sidebar_btn, &toggle_placement_btn, &vim9_ide_btn,
            &add_tab_button, &sessions_button, &minimize_window_button,
            &maximize_window_button, &close_window_button,
        );
        #[cfg(forge_shared_terminal)]
        if !launch.safe_mode {
            ui::reference_shell::install_shared_terminal_action(&canvas_header, &ui);
        }

        *ui.unified_navigation_owner.borrow_mut() = Rc::downgrade(&ui);
        ui::desktop_sessions::install(&ui);
        #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
        if !launch.safe_mode {
            ui.install_workspace_task_wake();
        }
        {
            let owner = Rc::downgrade(&ui);
            ui.workspace_navigation.root.connect_map(move |_| {
                // Mapping can happen inside another UI update (e.g. a sidebar rehost).
                let owner = owner.clone();
                glib::idle_add_local_once(move || {
                    if let Some(ui) = owner.upgrade().filter(|ui| ui.workspace_navigation.root.is_mapped()) {
                        ui.sync_workspace_navigation();
                    }
                });
            });
            let owner = Rc::downgrade(&ui);
            glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
                let Some(ui) = owner.upgrade() else { return glib::ControlFlow::Break; };
                ui.sync_workspace_navigation();
                ui.ensure_agent_tasks_timer();
                glib::ControlFlow::Continue
            });
        }
        ui.observe_ascii_organism_motion();

        // A configuration that could not be read leaves every setting at its
        // default, which looks exactly like a config file that does nothing.
        // Say so once, with the reason, rather than only in a log nobody has
        // enabled.
        if let Some(reason) = crate::config::load_error() {
            // A persistent toast sat on top of the composer until dismissed.
            // A banner under the canvas header says the same thing, stays
            // until dismissed by hand, and never covers the input row.
            let banner = adw::Banner::new(&format!("Configuration not loaded: {reason}"));
            banner.add_css_class("reference-config-banner");
            banner.set_button_label(Some("Dismiss"));
            banner.connect_button_clicked(|banner| banner.set_revealed(false));
            banner.set_revealed(true);
            right_col.insert_child_after(&banner, Some(&canvas_header));
        }

        // The agent Tasks panel stages actions; the app layer resolves them
        // against the live task domain at execution time.
        {
            let ui_for_tasks = Rc::downgrade(&ui);
            ui.tasks_panel.connect_action(move |action| {
                if let Some(ui) = ui_for_tasks.upgrade() {
                    ui.execute_task_panel_action(action);
                }
            });
        }

        if !launch.terminal {
            crate::vim9_ide::install_shell_host(&window);
        }

        // Background persistence failures arrive from a Send-only worker.
        // Polling a bounded queue keeps GTK objects on the main thread and
        // turns otherwise invisible fsync/permission failures into one concise
        // toast per affected operation.
        let persistence_toasts = toast_overlay.downgrade();        let ui_for_persistence = Rc::downgrade(&ui);
        let ai_panel_for_persistence = ui.ai_panel.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            let Some(overlay) = persistence_toasts.upgrade() else {
                return glib::ControlFlow::Break;
            };
            for failure in crate::persistence::drain_failures() {
                use ui::history_notice::PersistenceFailureSurface;
                match ui::history_notice::persistence_failure_surface(&failure.operation) {
                    PersistenceFailureSurface::ConfigDialog => {
                        if let Some(ui) = ui_for_persistence.upgrade() {
                            ui.show_config_error(
                                "Settings were not saved",
                                &format!(
                                    "{}\n\nThe in-memory setting is still active. Reload the configuration (Ctrl+Shift+R) before trying again if the file changed elsewhere.",
                                    failure.error
                                ),
                            );
                        }
                        continue;
                    }
                    PersistenceFailureSurface::BlockHistoryBar => {
                        if let Some(ui) = ui_for_persistence.upgrade() {
                            ui.show_block_history_failure(&failure.error);
                        }
                        continue;
                    }
                    PersistenceFailureSurface::Toast => {}
                }
                let toast = adw::Toast::new(&format!("{} failed: {}", failure.operation, failure.error));
                toast.set_timeout(8);
                overlay.add_toast(toast);
            }
            // A successful asynchronous window save may have compacted the AI
            // payload. Reflect its durable truncation marker once the worker
            // publishes the generation-safe in-memory snapshot.
            ai_panel_for_persistence.sync_persisted_truncation();
            glib::ControlFlow::Continue
        });

        // Register the dynamic scrollbar CSS provider and apply initial colors
        gtk4::style_context_add_provider_for_display(
            &gtk4::gdk::Display::default().expect("display"),
            &ui.scrollbar_css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        ui.apply_dynamic_css();
        ui.sync_agent_toggle();
        ui.sync_task_badge();
        ui.sync_bottom_bar_visibility();

        // jterm prefers jsh as its shell, so it is worth noticing when the
        // machine has no jsh or an old one. The bar builds hidden and reveals
        // itself only if the background check finds something to offer.
        main_box.insert_child_after(&ui.build_jsh_notice(), Some(&top_bar_handle));

        // Block-history failures are fail-closed states, not status blips: the
        // pane stops saving and stays stopped. They get a bar that survives
        // until it is answered, placed beside the jsh notice.
        main_box.insert_child_after(&ui.build_block_history_notice(), Some(&top_bar_handle));

        let ui_for_ai_close = Rc::downgrade(&ui);
        ui.ai_panel.connect_close_requested(move || {
            if let Some(ui) = ui_for_ai_close.upgrade() {
                ui.toggle_ai_panel();
            }
        });

        // Persist only the settled AI divider width. Paned emits position
        // notifications continuously while dragging; the generation guard
        // coalesces them into one config write after the drag pauses.
        let ai_width_epoch = Rc::new(Cell::new(0_u64));
        let ui_for_ai_width = Rc::downgrade(&ui);
        let epoch_for_ai_width = ai_width_epoch.clone();
        ai_paned.connect_notify_local(Some("position"), move |_, _| {
            let Some(ui) = ui_for_ai_width.upgrade() else {
                return;
            };
            if ui.ai_panel_width_restoring.get() {
                return;
            }
            if !ui.capture_ai_panel_width() {
                return;
            }
            let epoch = epoch_for_ai_width.get().wrapping_add(1);
            epoch_for_ai_width.set(epoch);
            let ui_for_save = Rc::downgrade(&ui);
            let epoch_for_save = epoch_for_ai_width.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                if epoch_for_save.get() != epoch {
                    return;
                }
                if let Some(ui) = ui_for_save.upgrade() {
                    ui.persist_config();
                }
            });
        });

        // Wire the visible command-center entry point.
        let ui_for_palette = ui.clone();
        command_palette_btn.connect_clicked(move |_| {
            ui_for_palette.execute_action(crate::keybindings::Action::ToggleCommandPalette);
        });
        let ui_for_ide = ui.clone();
        vim9_ide_btn.connect_clicked(move |_| {
            ui_for_ide.execute_action(crate::keybindings::Action::OpenVim9Ide);
        });

        // Wire toggle sidebar button
        let ui_for_toggle = ui.clone();
        toggle_sidebar_btn.connect_clicked(move |_| {
            ui_for_toggle.toggle_sidebar();
        });

        // Wire tab-placement toggle (sidebar <-> top bar)
        let ui_for_placement = ui.clone();
        toggle_placement_btn.connect_clicked(move |_| {
            ui_for_placement.toggle_tab_placement();
        });

        let ui_for_sessions = ui.clone();
        sessions_button.connect_clicked(move |_| {
            ui_for_sessions.execute_action(crate::keybindings::Action::OpenAgentSessions);
        });
        let ui_for_tasks = ui.clone();
        tasks_button.connect_clicked(move |_| {
            ui_for_tasks.execute_action(crate::keybindings::Action::ToggleTasksPanel);
        });

        // Wire the visible Shell Agent state toggle.
        let ui_for_agent = ui.clone();
        agent_toggle.connect_clicked(move |_| {
            ui_for_agent.toggle_agent_panel();
        });

        // Wire file-tree header buttons
        let ui_for_ft_cwd = ui.clone();
        file_tree_cwd_btn.connect_clicked(move |_| {
            ui_for_ft_cwd.file_tree_goto_current_cwd();
        });
        let ui_for_ft_up = ui.clone();
        file_tree_up_btn.connect_clicked(move |_| {
            ui_for_ft_up.file_tree_go_up();
        });
        let ui_for_ft_back = ui.clone();
        file_tree_back_btn.connect_clicked(move |_| {
            ui_for_ft_back.file_tree_go_back();
        });
        let ui_for_ft_forward = ui.clone();
        file_tree_forward_btn.connect_clicked(move |_| {
            ui_for_ft_forward.file_tree_go_forward();
        });
        let ui_for_ft_path = ui.clone();
        file_tree_path_btn.connect_clicked(move |_| {
            ui_for_ft_path.present_file_tree_path_dialog();
        });
        let ui_for_ft_home = ui.clone();
        file_tree_home_btn.connect_clicked(move |_| {
            ui_for_ft_home.file_tree_go_home();
        });

        // Wire file-tree expansion and file activation.
        ui.connect_file_tree_handlers(&file_tree);
        ui.install_local_source_preview();

        // Wire the file-tree location selector and fill it for the first time.
        ui.connect_file_tree_location_selector();
        ui.refresh_file_tree_location_selector();

        let ui_for_ft_terminal = ui.clone();
        file_tree_terminal_btn.connect_clicked(move |_| {
            ui_for_ft_terminal.open_file_tree_terminal();
        });

        // Wire the type-to-filter row and its header toggle.
        ui.connect_file_tree_filter_bar(&file_tree_filter_empty);
        let ui_for_filter_toggle = ui.clone();
        file_tree_filter_toggle.connect_clicked(move |_| {
            ui_for_filter_toggle.toggle_file_tree_filter();
        });
        let model_for_hidden_toggle = file_tree_model.clone();
        file_tree_hidden_toggle.connect_toggled(move |button| {
            model_for_hidden_toggle.set_show_hidden(button.is_active());
        });

        // Wire sidebar Tabs/Files segmented switcher
        let ui_for_tabs_view = ui.clone();
        sidebar_tabs_btn.connect_clicked(move |_| {
            ui_for_tabs_view.apply_sidebar_view(crate::config::SidebarView::Tabs, true);
        });
        let ui_for_files_view = ui.clone();
        sidebar_files_btn.connect_clicked(move |_| {
            ui_for_files_view.apply_sidebar_view(crate::config::SidebarView::Files, true);
        });

        // Apply the persisted tab placement and sidebar view.
        ui.apply_tab_placement();
        ui.install_tab_bar_pane_drop();

        #[cfg(target_os = "linux")]
        {
            let weak = Rc::downgrade(&ui);
            crate::terminal_remote_gtk::install_tabs(move || {
                if let Some(job) = crate::terminal_remote_gtk::take_tab() {
                    job.open_tab(|source, start| {
                        weak.upgrade().ok_or(crate::terminal_remote::Reply::Gone)?.open_phone_tab(source, start)
                    });
                }
            });
        }

        // Wire "+" button — inherit working directory from current session
        let ui_for_add = ui.clone();
        add_tab_button.connect_clicked(move |_| {
            let working_directory = ui_for_add
                .current_pane_leaf()
                .and_then(|leaf| leaf.working_directory());
            let startup = ui_for_add.config.borrow().startup_commands.clone();
            ui_for_add.add_new_tab(
                working_directory,
                None,
                None,
                crate::terminal::InitialCommands::from_config(startup.as_deref()),
            );
        });
        let requested_cwd = launch
            .working_directory
            .as_ref()
            .map(|path| {
                path.to_str()
                    .expect("CLI validation rejects non-UTF-8 working directories")
                    .to_owned()
            });
        let restore_session = !launch.safe_mode
            && !launch.no_restore
            && launch.working_directory.is_none()
            && launch.execute.is_none();
        // One-shot launches and safe mode must not overwrite the
        // user's interactive workspace. `--no-restore` still starts a new
        // persistable workspace, matching anvil.
        let session_persistence = launch.execute.is_none() && !launch.safe_mode && !launch.terminal;

        // Atomically claim one ready window snapshot only when this launch did
        // not explicitly request a fresh cwd/command/workspace.
        let (saved_current, saved_tabs) = if let Some(id) = &launch.restore_window {
            match crate::state::load_selected_window(id, launch.restore_tab, reviewed_window.as_deref()) {
                Ok(saved) => saved,
                Err(error) => {
                    eprintln!("forge: cannot restore saved window {} ({})\nRun 'forge --list-windows' to see available windows.", id.as_str(), error.kind());
                    if let Some(tab) = launch.restore_tab {
                        eprintln!("Check tab {tab} with 'forge --inspect-window {}'.", id.as_str());
                    }
                    activation_failed.set(true);
                    app.quit();
                    return;
                }
            }
        } else if restore_session {
            load_tabs_state()
        } else {
            crate::state::set_ai_conversation_snapshot(None);
            (None, Vec::new())
        };
        if restore_session {
            ui.ai_panel.restore_persisted_conversation();
        }
        if saved_tabs.is_empty() {
            if let Some(argv) = launch.execute.clone() {
                ui.add_new_tab_with_argv(requested_cwd, argv);
            } else {
                // A conversation-only snapshot is an explicit restore, not a
                // request to run the user's new-window startup commands.
                let startup = launch.restore_window.is_none()
                    .then(|| ui.config.borrow().startup_commands.clone()).flatten();
                ui.add_new_tab(
                    requested_cwd,
                    None,
                    None,
                    crate::terminal::InitialCommands::from_config(startup.as_deref()),
                );
            }
        } else {
            let mut incomplete_restore = false;
            for (name, layout) in saved_tabs {
                incomplete_restore |= ui.restore_pane_layout(layout, name).is_incomplete();
            }
            // UI construction can omit siblings even when parsing succeeded.
            // Preserve the claimed source before installing any autosave hooks
            // or writing the initial (possibly partial) live workspace.
            if incomplete_restore {
                crate::state::preserve_incomplete_tabs_restore();
            }

            if let Some(page) = saved_current {
                let n_pages = notebook.n_pages();
                if n_pages > 0 {
                    notebook.set_current_page(Some(page.min(n_pages.saturating_sub(1))));
                    // The switch-page handler is installed after startup. The
                    // strip and sidebar still point to the last tab added.
                    ui.sync_tab_strip_active(notebook.current_page());
                }
            }
        }

        // Restoring a workspace constructs each tab in turn. Only the final
        // selection counts as a visit in this window.
        ui.remember_current_tab();
        // Resolve the initial local directory after choosing the active pane.
        ui.init_file_tree();

        if session_persistence {
            // A snapshot may have been written while redaction was disabled
            // and restored after the user enabled it in config. Upgrade the
            // in-memory copy before the unconditional initial state save.
            ui.ai_panel.refresh_persisted_privacy();

            let notebook_for_ai = notebook.clone();
            let session_ids_for_ai = ui.session_ids.clone();
            ui.ai_panel.set_persistence_callback(move || {
                save_tabs_state(&notebook_for_ai, &session_ids_for_ai.borrow());
            });

            // Auto-save tabs state when tabs are added or removed. Defer until
            // the page's typed pane controller is fully attached.
            let session_ids_for_page_added = ui.session_ids.clone();
            let notebook_clone_for_added = notebook.clone();
            let ai_panel_for_page_added = ui.ai_panel.clone();
            notebook.connect_page_added(move |_notebook, _child, _page_num| {
                let nb = notebook_clone_for_added.clone();
                let sids = session_ids_for_page_added.clone();
                let ai_panel = ai_panel_for_page_added.clone();
                glib::idle_add_local_once(move || {
                    save_tabs_state(&nb, &sids.borrow());
                    ai_panel.sync_persisted_truncation();
                });
            });

            let session_ids_for_page_removed = ui.session_ids.clone();
            let notebook_clone_for_removed = notebook.clone();
            let ai_panel_for_page_removed = ui.ai_panel.clone();
            notebook.connect_page_removed(move |_notebook, _child, _page_num| {
                let nb = notebook_clone_for_removed.clone();
                let sids = session_ids_for_page_removed.clone();
                let ai_panel = ai_panel_for_page_removed.clone();
                glib::idle_add_local_once(move || {
                    save_tabs_state(&nb, &sids.borrow());
                    ai_panel.sync_persisted_truncation();
                });
            });

            // Drag/drop and keyboard tab moves are state changes too. Persist
            // their final Notebook order instead of waiting for window close.
            let session_ids_for_page_reordered = ui.session_ids.clone();
            let notebook_clone_for_reordered = notebook.clone();
            let ai_panel_for_page_reordered = ui.ai_panel.clone();
            notebook.connect_page_reordered(move |_notebook, _child, _page_num| {
                let nb = notebook_clone_for_reordered.clone();
                let sids = session_ids_for_page_reordered.clone();
                let ai_panel = ai_panel_for_page_reordered.clone();
                glib::idle_add_local_once(move || {
                    save_tabs_state(&nb, &sids.borrow());
                    ai_panel.sync_persisted_truncation();
                });
            });

            // Save initial state after tabs are restored.
            save_tabs_state(&notebook, &ui.session_ids.borrow());
            ui.ai_panel.sync_persisted_truncation();
        }

        // Setup key controller on window level with Capture phase
        // This allows us to intercept shortcuts before the terminal processes them
        crate::enter_ownership::watch_window(&window);
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        crate::enter_ownership::install_controller(&key_controller);

        let ui_clone = ui.clone();
        let pending_focus_shortcuts = Rc::new(RefCell::new(DeferredFocusShortcuts::default()));
        let pending_for_press = pending_focus_shortcuts.clone();

        key_controller.connect_key_pressed(move |_controller, keyval, keycode, state| {
            // The trigger can keep repeating after its modifiers are lifted.
            // Never pass those repeats through as text to the old terminal.
            if pending_for_press.borrow().owns_repeat(keycode) {
                return true.into();
            }
                if crate::eva_companion::owns_keyboard(ui_clone.window.upcast_ref()){return glib::Propagation::Proceed;}
            // Embedded Vim owns Quick Open before the shell's global
            // command-palette binding can consume this capture event.
            if crate::quick_select_dialog::owns_keyboard(&ui_clone.window)
                    || ui::context_review_owns_keyboard(&ui_clone.window)
                    || crate::vim9_ide::native_dialog_owns_keyboard(&ui_clone.window)
                    || crate::vim9_ide::embedded_owns_quick_open_key(&ui_clone.window, keyval, state)
                    || crate::vim9_ide::embedded_owns_font_key(&ui_clone.window, keyval, state)
                {
                return glib::Propagation::Proceed;
            }
            // Composer Enter semantics must win over optional user-defined
            // global bindings. The focused TextView controller also gives IME
            // candidate confirmation first refusal.
            let composer_owns_enter = ui_clone.ai_panel.handles_enter_key()
                && matches!(keyval, Key::Return | Key::KP_Enter)
            ;
            // The gdk edge folds the event into the shared chord form
            // (masked modifiers, ISO_Left_Tab → Tab, lowercased unicode).
            let chord = chord_from_gdk(keyval, state);

            let action = chord.as_ref().and_then(|chord| {
                let bindings = ui_clone.keybinding_map.borrow();
                bindings.lookup(chord).or_else(|| {
                    // Alt modifies Copy into "copy block output". The binding
                    // map is intentionally exact, so retry only this one
                    // documented variant without Alt instead of making every
                    // shortcut accidentally accept extra modifiers.
                    if chord.mods.ctrl && chord.mods.shift && chord.mods.alt {
                        let copy_chord = Chord {
                            mods: Mods {
                                alt: false,
                                ..chord.mods
                            },
                            key: chord.key,
                        };
                        (bindings.lookup(&copy_chord) == Some(Action::Copy))
                            .then_some(Action::Copy)
                    } else {
                        None
                    }
                })
            });

            // Route every press through the physical-key latch after resolving
            // its current chord. Once a key opened/closed Block Search, later
            // repeats remain consumed even if Ctrl/Shift are released and the
            // same hardware key no longer resolves to the toggle action.
            let dialog_open = ui_clone.cross_block_search_dialog.borrow().is_some();
            let toggle_route = ui_clone
                .cross_block_search_toggle_latch
                .borrow_mut()
                .press(
                    keycode,
                    !composer_owns_enter && action == Some(Action::CrossBlockSearch),
                    dialog_open,
                );
            match toggle_route {
                ui::CrossBlockSearchToggleRoute::Open => {
                    ui_clone.show_cross_block_search();
                    return true.into();
                }
                ui::CrossBlockSearchToggleRoute::Close => {
                    ui_clone.close_cross_block_search();
                    return true.into();
                }
                ui::CrossBlockSearchToggleRoute::SuppressRepeat => return true.into(),
                ui::CrossBlockSearchToggleRoute::Proceed => {}
            }

            if composer_owns_enter
                || (dialog_open && ui::block_search_copy_key(keyval, state, action))
            {
                return false.into();
            }
            let Some(chord) = chord else {
                return false.into();
            };

            if let Some(action) = action {
                log::debug!("window shortcut matched: {action:?} ({chord:?})");
                let focused_text = || {
                    gtk4::prelude::GtkWindowExt::focus(&ui_clone.window)
                        .and_downcast::<gtk4::Text>()
                };
                match action {
                    Action::NewTab | Action::SwitchToLastUsedTab => {
                        pending_for_press.borrow_mut().press(keycode, action);
                        return true.into();
                    }
                    Action::Copy => {
                        // Handle at the window level so the shortcut works no
                        // matter which child has focus — in particular, after
                        // mouse-selecting text inside a finished block,
                        // focus lives on that TextView and the per-VTE
                        // block-mode handler never fires.
                        // A focused AI composer/transcript selection takes
                        // priority over terminal/block selections.
                        if ui_clone.ai_panel.copy_focused_selection() {
                            return true.into();
                        }
                        let alt_held = state.contains(ModifierType::ALT_MASK);
                        if focused_text()
                            .is_some_and(|text| text_clipboard_shortcut(&text, action, state))
                        {
                            return true.into();
                        }
                        if let Some(term_view) = ui_clone.current_term_view() {
                            term_view.copy_to_clipboard_with_modifier(alt_held);
                            return true.into();
                        }
                        ui_clone.execute_action(action);
                        return true.into();
                    }
                    Action::Paste => {
                        if crate::vim9_ide::paste_focused_editor(&ui_clone.window) {
                            return glib::Propagation::Stop;
                        }
                        if ui_clone.ai_panel.paste_into_composer_if_focused() {
                            return true.into();
                        }
                        if focused_text()
                            .is_some_and(|text| text_clipboard_shortcut(&text, action, state))
                        {
                            return true.into();
                        }
                        ui_clone.execute_action(action);
                        return true.into();
                    }
                    Action::CrossBlockSearch => unreachable!("toggle action was routed above"),
                    _ => {
                        ui_clone.execute_action(action);
                        return true.into();
                    }
                }
            }

            false.into()
        });

        let pending_for_release = pending_focus_shortcuts.clone();
        let ui_for_release = ui.clone();
        let cross_block_toggle_for_release = ui.cross_block_search_toggle_latch.clone();
        key_controller.connect_key_released(move |_, _, keycode, _| {
            cross_block_toggle_for_release
                .borrow_mut()
                .release(keycode);
            if let Some(action) = pending_for_release.borrow_mut().release(keycode) {
                let ui = ui_for_release.clone();
                // Let the old widget and its IM context finish dispatching the
                // release before the action maps/focuses a new VTE.
                glib::idle_add_local_once(move || ui.execute_action(action));
            }
        });

        let pending_for_deactivate = pending_focus_shortcuts.clone();
        let cross_block_toggle_for_deactivate = ui.cross_block_search_toggle_latch.clone();
        let ui_for_window_presence = ui.clone();
        window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                pending_for_deactivate.borrow_mut().reset();
                // A compositor/window-manager focus change may drop the
                // physical release; never strand this window's toggle latch.
                cross_block_toggle_for_deactivate.borrow_mut().reset();
            } else {
                // A bell while the window was inactive badged the current
                // tab too; the user is back, so that badge has done its job.
                ui_for_window_presence.clear_current_tab_indicators();
            }
            ui_for_window_presence.sync_organism_presence();
        });
        let ui_for_focus_presence = ui.clone();
        window.connect_focus_widget_notify(move |_| {
            ui_for_focus_presence.sync_organism_presence();
        });

        // Enter/Shift+Enter are handled by the capture-phase controller below.
        ui.connect_search_entry_changes();

        let ui_for_search_next = ui.clone();
        search_next_btn.connect_clicked(move |_| {
            ui_for_search_next.search_next();
        });

        let ui_for_search_prev = ui.clone();
        search_prev_btn.connect_clicked(move |_| {
            ui_for_search_prev.search_prev();
        });

        let ui_for_search_preview = ui.clone();
        search_preview_btn.connect_clicked(move |_| {
            ui_for_search_preview.show_exact_search_preview();
        });

        let ui_for_search_close = ui.clone();
        search_close_btn.connect_clicked(move |_| {
            ui_for_search_close.toggle_search();
        });

        // Search entry key handler for Enter/F3 (next) and their Shift variants.
        // Capture phase so Enter is consumed before it can reach the live VTE
        // (otherwise it submits a stray empty command to the shell).
        let search_key_controller = EventControllerKey::new();
        search_key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ui_for_search_key = ui.clone();
        let find_input = crate::find_input::FindInput::default();
        find_input.bind(&search_entry);
        let entry_input = find_input.clone();
        search_key_controller.connect_key_pressed(move |_, keyval, _, state| {
            if entry_input.composing() {
                return false.into();
            }
            let reverse = match keyval {
                Key::Return | Key::KP_Enter => state.contains(ModifierType::SHIFT_MASK),
                _ => match find_f3_reverse(keyval, state) {
                    Some(reverse) => reverse,
                    None => return false.into(),
                },
            };
            if reverse {
                ui_for_search_key.search_prev();
            } else {
                ui_for_search_key.search_next();
            }
            true.into()
        });
        search_entry.add_controller(search_key_controller);

        let search_escape = EventControllerKey::new();
        search_escape.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ui_for_search_escape = ui.clone();
        search_escape.connect_key_pressed(move |_, key, _, _| {
            if key == Key::Escape && !find_input.composing() {
                ui_for_search_escape.toggle_search();
                true.into()
            } else {
                false.into()
            }
        });
        search_bar.add_controller(search_escape);

        // Wire tab search entry: filter tabs by name
        let ui_for_tab_search = ui.clone();
        tab_search_entry.connect_search_changed(move |entry| {
            ui_for_tab_search.apply_tab_filter(entry.text().as_str());
        });
        tab_search_entry.set_tooltip_text(Some(crate::tab_filter::FILTER_HELP));
        let tab_filter_input = crate::find_input::FindInput::default();
        tab_filter_input.bind(&tab_search_entry);
        let ui_for_tab_activate = ui.clone();
        tab_search_entry.connect_activate(move |entry| {
            if !tab_filter_input.composing() {
                ui_for_tab_activate.activate_tab_filter(entry);
            }
        });

        // Focus terminal when switching tabs (split-aware) and sync tab strip
        let ui_for_switch = ui.clone();
        connect_tab_viewport_focus_guard(&notebook);
        notebook.connect_switch_page(move |_, widget, page_num| {
            // `current_page` still names the old tab inside this signal.
            // Revoke its spatial body synchronously; the idle below resolves
            // and claims the newly selected page after GTK commits the switch.
            ui_for_switch.revoke_organism_presence();
            // Headers are only maintained for the visible tab, so the newly
            // selected one has to catch up before it is drawn.
            ui_for_switch.refresh_pane_headers_for(widget);
            // GTK emits switch-page for internal removals and replacements as
            // well as user navigation. An underlying close must leave the
            // current chat, task, or other workspace visible and focused.
            let preserve_workspace = ui_for_switch.terminal_close_in_progress.get()
                && !ui_for_switch.terminal_workspace_visible();
            if !preserve_workspace {
                ui_for_switch.show_terminal_workspace();
            }
            ui::reference_shell::sync_canvas_header(&ui_for_switch, Some(widget));
            ui_for_switch.sync_tab_strip_active(Some(page_num));
            // File tree root and bottom bar follow the active tab, which the
            // notebook has not switched to yet while this signal runs.
            let ui_ft = ui_for_switch.clone();
            glib::idle_add_local_once(move || {
                // A split or zoom replaces the page synchronously. Ignore
                // GTK's temporary selection of the neighboring page.
                ui_ft.remember_current_tab();
                let query = ui_ft.tab_search_entry.text();
                if crate::tab_filter::TabFilter::parse(&query).needs_active() {
                    ui_ft.apply_tab_filter(&query);
                }
                ui_ft.file_tree_goto_current_cwd();
                ui_ft.refresh_bottom_bar();
                ui_ft.sync_organism_presence();
            });
            if preserve_workspace {
                ui_for_switch.invalidate_tab_focus_requests();
                return;
            }
            focus_switched_page(
                &ui_for_switch.search_bar,
                &ui_for_switch.search_entry,
                || { ui_for_switch.invalidate_tab_focus_requests(); },
                || ui_for_switch.search_apply_in_page(widget),
                || ui::PaneNode::from_widget(widget)
                    .and_then(|node| node.active_leaf())
                    .map(|leaf| leaf.focus_widget()),
                |target_terminal| {
                    if let Some(term_view) = ui_for_switch.term_view_in_page(widget) {
                        term_view.restore_tab_viewport();
                    }
                    // GTK may not have mapped the selected child yet. DnD can
                    // supersede this target through the shared generation.
                    ui_for_switch.request_tab_terminal_focus(target_terminal, page_num);
                },
            );
            #[cfg(forge_shared_terminal)]
            if let Some(session) = ui::shared_terminal::SharedTerminal::from_page(widget)
                .filter(|_| !ui_for_switch.search_bar.is_search_mode())
            {
                let widget = widget.downgrade();
                let notebook = ui_for_switch.notebook.downgrade();
                let search = ui_for_switch.search_bar.downgrade();
                let generation = ui_for_switch.tab_focus_generation.clone();
                let request = generation.get();
                glib::idle_add_local_once(move || {
                    if let (Some(widget), Some(notebook)) = (widget.upgrade(), notebook.upgrade()) {
                        if generation.get() == request
                            && notebook.current_page() == notebook.page_num(&widget)
                            && widget.is_mapped()
                            && search.upgrade().is_some_and(|bar| !bar.is_search_mode())
                        {
                            session.focus();
                        }
                    }
                });
            }
            ui_for_switch.clear_tab_indicators(widget.widget_name().as_str());
        });

        connect_tab_search_focus_after_switch(&notebook, &search_bar, &search_entry);

        window.add_controller(key_controller);

        // Each capture controller owns a disjoint widget subtree. GTK routes
        // scrolls through the pointer target's ancestors, never keyboard focus.
        // Window-level overlays and separate dialogs have no region controller;
        // only inter-region split handles lack a group. Internal terminal
        // split handles remain in the Content subtree.
        use crate::font_zoom::FontGroup;
        let mut font_roots = vec![
            (top_bar_handle.clone().upcast::<gtk4::Widget>(), FontGroup::Chrome),
            (sidebar.clone().upcast::<gtk4::Widget>(), FontGroup::Chrome),
            (canvas_header.clone().upcast::<gtk4::Widget>(), FontGroup::Chrome),
            (notebook.clone().upcast::<gtk4::Widget>(), FontGroup::Content),
            (search_bar.clone().upcast::<gtk4::Widget>(), FontGroup::Content),
            (side_stack.clone().upcast::<gtk4::Widget>(), FontGroup::Chrome),
            (bottom_bar.clone().upcast::<gtk4::Widget>(), FontGroup::Chrome),
        ];
        if let Some(composer) = right_col
            .last_child()
            .filter(|child| child.has_css_class("reference-block-composer"))
        {
            font_roots.push((composer, FontGroup::Content));
        }
        for (root, group) in font_roots {
            let controller = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
            controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let ui = ui.clone();
            controller.connect_scroll(move |controller, _dx, dy| {
                let control = controller.current_event_state().contains(ModifierType::CONTROL_MASK);
                if crate::vim9_zoom::owns_wheel(control, controller.widget().is_some_and(|root| crate::vim9_ide::embedded_owns_font_scroll(&root))) {
                    return glib::Propagation::Proceed;
                }
                let steps = if controller.unit() == gtk4::gdk::ScrollUnit::Surface {
                    dy / jterm_core::wheel::SURFACE_UNITS_PER_STEP
                } else {
                    dy
                };
                let current = match group {
                    FontGroup::Content => ui.font_scale.get(),
                    FontGroup::Chrome => ui.config.borrow().chrome_font_scale,
                };
                if let Some(scale) = crate::font_zoom::wheel_scale(current, control, steps) {
                    ui.apply_font_group_scale(group, scale);
                    // Stop before any Block/VTE scroll handler or ancestor can
                    // process this same gesture, including at a clamp boundary.
                    return true.into();
                }
                false.into()
            });
            root.add_controller(controller);
        }

        // Save state *before* GTK starts destroying widgets.
        let notebook_for_close_request = notebook.clone();
        let session_ids_for_close = ui.session_ids.clone();
        let ui_for_close_request = ui.clone();
        let app_for_close = app.clone();
        let ai_panel_for_close = ui.ai_panel.clone();
        let agent_session_for_close = ui.agent_session.clone();
        let command_suggestion_for_close = ui.command_suggestion.clone();
        let zoom_for_close = ui.zoom_state.clone();
        let close_allowed = Rc::new(Cell::new(false));
        let close_confirmation_open = Rc::new(Cell::new(false));
        window.connect_close_request(move |window| {
            if !ui_for_close_request.quit_draining.get() {
                if crate::vim9_ide::request_embedded_close(window) {
                    return glib::Propagation::Stop;
                }
                let work_probe = || {
                    let zoom = zoom_for_close.borrow();
                    crate::state::withdrawal_work_probe(
                        &notebook_for_close_request,
                        zoom.as_ref().map(|state| &state.swap),
                    )
                };
                if crate::eva_companion::close_waiting(window.upcast_ref()) {
                    crate::eva_companion::observe_close_work(
                        window.upcast_ref(),
                        work_probe()(),
                    );
                }
                if !close_allowed.get() {
                    if close_confirmation_open.get() {
                        return glib::Propagation::Stop;
                    }
                    if let Some(processes) =
                        ui_for_close_request.running_process_summary_for_notebook()
                    {
                        close_confirmation_open.set(true);
                        let window_for_confirmation = window.clone();
                        let allowed_for_confirmation = close_allowed.clone();
                        let open_for_confirmation = close_confirmation_open.clone();
                        glib::MainContext::default().spawn_local(async move {
                            let confirmed = UiState::confirm_close_with_processes(
                                &window_for_confirmation,
                                "Close window with running processes?",
                                "Close Window",
                                &processes,
                            )
                            .await;
                            open_for_confirmation.set(false);
                            if confirmed {
                                allowed_for_confirmation.set(true);
                                window_for_confirmation.close();
                            }
                        });
                        return glib::Propagation::Stop;
                    }
                }

                let ready_window = window.downgrade();
                let reset_allowed = close_allowed.clone();
                if crate::eva_companion::defer_close(
                    window.upcast_ref(),
                    !close_allowed.get(),
                    work_probe(),
                    move |revision| {
                        if let Some(window) = ready_window.upgrade() {
                            if crate::eva_companion::close_callback_current(
                                window.upcast_ref(), revision,
                            ) {
                                window.close();
                            }
                        }
                    },
                    move || reset_allowed.set(false),
                ) {
                    return glib::Propagation::Stop;
                }
                // Child-exit callbacks can run while the close waits for the
                // PTYs to drain. Keep their panes and session IDs for the save.
                ui_for_close_request.quit_draining.set(true);
                // The close is committed. Restore the full layout for PTY
                // teardown and session persistence without switching tabs.
                let zoomed_page = zoom_for_close
                    .borrow()
                    .as_ref()
                    .map(|state| state.swap.zoomed_page.clone());
                if let Some(page) = zoomed_page {
                    ui_for_close_request.restore_zoom_before_close(&page);
                }
            }
            crate::state::finish_block_reads_before_close(&notebook_for_close_request);
            let window_after_drain = window.clone();
            if crate::gtk_process::defer_children(window.upcast_ref(),
                crate::state::terminal_children(&notebook_for_close_request),
                move || window_after_drain.close()) { return glib::Propagation::Stop; }

            // Save requested widths only; responsive clamps are not user edits.
            ui::reference_shell::finish_sidebar_resize(&ui_for_close_request);
            ui_for_close_request.flush_pending_config();

            // Stop and reap any in-flight provider processes before widgets
            // and their request-routing state are destroyed.
            if let Some(suggestion) = command_suggestion_for_close.borrow_mut().take() {
                suggestion.shutdown();
            }
            if let Some(agent) = agent_session_for_close.borrow_mut().take() {
                // Snapshot before shutdown cancels the session; a cancelled
                // session refuses to snapshot by design.
                if session_persistence {
                    agent.persist();
                }
                agent.shutdown();
            }
            ai_panel_for_close.detach_all_requests();
            if session_persistence {
                // Do not let the composer's draft debounce outlive the final
                // window snapshot. This also persists an in-flight question as
                // a recoverable draft rather than a fake completed turn.
                ai_panel_for_close.flush_persisted_conversation();
                save_tabs_state(&notebook_for_close_request, &session_ids_for_close.borrow());
            }
            save_all_block_histories(&notebook_for_close_request);
            kill_all_terminal_children(&notebook_for_close_request);

            // Permanently removing a pane must steal its typed controller from
            // root qdata; otherwise the controller/root ownership cycle keeps
            // TermView alive and its Drop save never runs.
            detach_all_pane_leaves(&notebook_for_close_request);

            // Explicitly clear all pages to break reference cycles and allow TermView cleanup.
            // This ensures OwnedPty drops, closing PTY master FD and signaling reader threads.
            while notebook_for_close_request.n_pages() > 0 {
                notebook_for_close_request.remove_page(Some(0));
            }
            if let Err(error) =
                jterm_core::command_history::flush_pending(std::time::Duration::from_secs(2))
            {
                log::warn!("command-history worker did not flush before shutdown: {error}");
            }
            // Captured outputs queued for jsh's execution journal ride a
            // writer thread of their own; without this bounded wait the last
            // command's output is lost whenever quit wins the race to disk.
            if !jterm_core::execution_journal::flush(std::time::Duration::from_secs(2)) {
                log::warn!("execution-journal writer did not flush before shutdown");
            }
            // Publish after every window save and Block-history snapshot, then
            // stop accepting work and wait for the single disk worker to drain.
            // The publication itself is queued, so rename/fsync also stays off
            // the GTK main thread.
            if session_persistence {
                finalize_tabs_state();
            }
            // Re-publish every retained organism-memory queue onto the lane
            // registered at startup, which is the persistence worker shut down
            // immediately below — so this has to stay ahead of it. The deadline
            // bounds this call, not the transaction: core returns as soon as
            // the lane accepts, and only joins its own fallback writer, which
            // this process never starts.
            if let Err(error) =
                jterm_core::organism_memory::flush_pending(std::time::Duration::from_millis(500))
            {
                log::warn!("ASCII organism memory could not be queued for shutdown: {error}");
            }
            if let Err(error) =
                crate::persistence::shutdown(std::time::Duration::from_secs(3))
            {
                // Leave `.active` recoverable rather than racing a late write
                // with an on-thread rename. The next launch reclaims it once
                // this process is definitely gone.
                log::warn!("persistence worker did not flush before shutdown: {error}");
            }
            for failure in crate::persistence::drain_failures() {
                log::error!("persistence failure during shutdown: {failure}");
            }

            // Directly quit the application
            app_for_close.quit();

            false.into()
        });

        let app_clone = app.clone();
        window.connect_destroy(move |_| {
            app_clone.quit();
        });

        let eva_overlay = gtk4::Overlay::new();
        eva_overlay.set_child(Some(&toast_overlay));
        let handoff_ui = Rc::downgrade(&ui);
        let handoff_sink: crate::eva_companion::HandoffSink = Rc::new(move |handoff| {
            if let Some(ui) = handoff_ui.upgrade() {
                ui.compose_eva_handoff(handoff);
            }
        });
        let attention_ui = Rc::downgrade(&ui);
        let attention_sink: crate::eva_companion::AttentionSink = Rc::new(move |item| {
            if let Some(ui) = attention_ui.upgrade() {
                if crate::eva_companion::attention_current(ui.window.upcast_ref(), &item) {
                    ui.workspace_action(crate::ui::workspace_navigation::Action::Inspect(item.conversation));
                }
            }
        });
        let project_ui = Rc::downgrade(&ui);
        let project_navigation: crate::eva_companion::ProjectNavigationSink = Rc::new(move |request| {
            let Some(ui) = project_ui.upgrade() else {
                return;
            };
            let window = ui.window.upcast_ref();
            if !crate::eva_companion::project_navigation_current(window, &request)
                || !ui.focus_eva_project_pane(request.pane_id())
            {
                crate::eva_companion::project_navigation_failed(window, &request);
            }
        });
        crate::eva_companion::install_with_handoffs(
            window.upcast_ref(),
            &eva_overlay,
            "forge",
            Some(handoff_sink),
            Some(attention_sink),
            Some(project_navigation),
        );
        window.set_content(Some(&eva_overlay));
        window.present();

        // Paned positions are meaningful only after the first allocation.
        ui.restore_ai_panel_width();

        // Directories and foreground commands are polled, not pushed, so the
        // split panes' headers need a slow tick to stay honest. It touches
        // only the visible tab, and only while that tab is actually split.
        {
            let ui = Rc::clone(&ui);
            let mut refresh_processes = false;
            glib::timeout_add_seconds_local(1, move || {
                ui.poll_file_tree_remote_follow();
                let visible = ui::reference_shell::workspace_window_visible(&ui.window);
                if visible {
                    // Keep process-badge refreshes on their existing two-second cadence.
                    refresh_processes = !refresh_processes;
                }
                // Same poll keeps the bottom bar's running/cwd/grid segments
                // honest for the focused pane.
                ui.refresh_terminal_chrome(visible, !refresh_processes);
                ui.sync_organism_presence();
                glib::ControlFlow::Continue
            });
        }

        // Initial/restored pages were created before switch-page was wired.
        // Present does not guarantee that the live VTE has mapped yet; the
        // generic immediate/one-idle fallback can expire before that happens.
        // Give startup the same mapped, generation-scoped reconciliation as a
        // tab round-trip, without changing the saved reading viewport.
        if let Some(page_num) = notebook.current_page() {
            if let Some(leaf) = ui.current_pane_leaf() {
                ui.request_startup_terminal_focus(leaf.focus_widget(), page_num);
            }
        }
        ui.sync_organism_presence();

        // Safe mode deliberately ignores later config-file changes.
        if !launch.safe_mode {
            let config_path = match config_file_path() {
                Ok(path) => path,
                Err(error) => {
                    log::warn!("Configuration watcher unavailable: {error}");
                    return;
                }
            };
            if let Some(parent_dir) = config_path.parent() {
                let _ = fs::create_dir_all(parent_dir);
            }
            let config_file = gio::File::for_path(&config_path);
            match config_file.monitor_file(gio::FileMonitorFlags::NONE, None::<&Cancellable>) {
            Ok(monitor) => {
                let ui_for_reload = ui.clone();
                // Debounce: editors may write multiple events in rapid succession.
                let reload_pending: Rc<Cell<bool>> = Rc::new(Cell::new(false));
                monitor.connect_changed(move |_, _, _, event| {
                    if matches!(event, gio::FileMonitorEvent::Changed | gio::FileMonitorEvent::Created)
                        && !reload_pending.get() {
                            reload_pending.set(true);
                            let ui_reload = ui_for_reload.clone();
                            let pending = reload_pending.clone();
                            glib::timeout_add_local_once(
                                std::time::Duration::from_millis(200),
                                move || {
                                    pending.set(false);
                                    ui_reload.reload_config();
                                },
                            );
                        }
                });
                // Keep monitor alive by storing it on the window
                unsafe { window.set_data("config-monitor", monitor); }
            }
                Err(err) => {
                    log::warn!("Failed to watch config file: {err}");
                }
            }
        }
    });

    // All user-facing options were parsed and consumed by `handle_early_args`
    // before GTK initialisation.  Passing the process argv to GApplication a
    // second time makes it reject forge-specific launch options such as
    // `--no-restore`, `--safe-mode`, `--mode`, `-d`, and `-e`.  Give GTK only a
    // stable program name; the validated values are already captured above in
    // `launch_options`.
    let status = app.run_with_args(&GTK_APPLICATION_ARGV);
    if restore_failed.get() {
        glib::ExitCode::FAILURE
    } else {
        status
    }
}

#[cfg(test)]
mod tests {
    use crate::keybindings::Action;

    mod organism_write_lane {
        //! forge lends core the lane that makes organism memory durable.
        //!
        //! Core is correct without one — it falls back to a writer thread of
        //! its own — so a missing registration produces no compiler error, no
        //! failed write and no user-visible symptom; the organism just keeps
        //! remembering off to the side of forge's coalescing, admission bound
        //! and shutdown drain. Both halves therefore have to be pinned by
        //! hand: that the lane works, and that startup installs it.
        use jterm_core::organism::{CommandKind, LifeState};
        use jterm_core::organism_memory::{
            scheduler_is_registered, unix_ms, MemoryEvent, OrganismMemory,
        };
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        fn temporary_state_dir(test_name: &str) -> PathBuf {
            let directory = std::env::temp_dir().join(format!(
                "forge-{test_name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            jterm_core::snapshot_file::ensure_private_directory(&directory).unwrap();
            directory
        }

        /// forge's own source, for the wiring facts nothing else can observe.
        fn main_source() -> String {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"),
            )
            .expect("forge's own source is readable from its manifest directory")
        }

        /// An update core admits reaches disk over forge's persistence worker.
        ///
        /// This registers the lane itself, which also excludes core's
        /// fallback: the fallback writer only runs while no lane is
        /// registered, so a lane that accepted the write and dropped it would
        /// leave the memory file missing forever rather than being covered for
        /// by core.
        #[test]
        fn the_registered_lane_carries_an_organism_update_all_the_way_to_disk() {
            let state_dir = temporary_state_dir("organism-lane");
            let path = state_dir.join("ascii-organism-native.json");
            let repo = state_dir.join("repo");

            jterm_core::organism_memory::init_scheduler(Box::new(super::super::OrganismLane));
            // The observable half of the registration: a doctor command has
            // nothing else to ask, because the organism remembers either way.
            assert!(scheduler_is_registered());

            let mut memory = OrganismMemory::load(path.clone()).unwrap();
            assert!(!path.exists(), "loading must not create the memory file");

            let (_insight, result, retained) =
                memory.apply_and_enqueue(MemoryEvent::at_ms_for_repo(
                    unix_ms(),
                    CommandKind::BuildOrTest,
                    Some(1),
                    Some(repo.to_str().unwrap().to_string()),
                    LifeState::default(),
                    Some(400),
                ));
            result.expect("forge's lane accepts the write");
            assert!(retained, "an accepted write stays queued until it lands");

            // Accepting is not completing, so wait for the worker rather than
            // asserting immediately. The bound is generous because it is only
            // there to fail the test instead of hanging it.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !path.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let stored = std::fs::read_to_string(&path).unwrap_or_else(|error| {
                panic!(
                    "the lane never wrote {}: {error}; persistence reported {:?}",
                    path.display(),
                    crate::persistence::drain_failures()
                )
            });
            assert!(stored.contains(repo.to_str().unwrap()));
            assert!(
                stored.contains("\"build_failures\": 1"),
                "the queued event must be the one that landed: {stored}"
            );

            std::fs::remove_dir_all(&state_dir).unwrap();
        }

        /// Startup installs the lane, beside identity and before the first
        /// load.
        ///
        /// Registration is first-call-wins, so it has to precede the
        /// `OrganismMemory::load` that opens the file — a later call would be
        /// ignored and every write of that window would silently take core's
        /// fallback instead. Neither ordering is observable from inside a test
        /// process — `run()` starts GTK and does not return until the window
        /// closes — so the guard is structural.
        #[test]
        fn startup_registers_the_organism_write_lane_beside_identity() {
            let source = main_source();
            // Stop at this module: its own source mentions every name the
            // assertions below look for, and it sits after `run()` in the
            // file, so leaving it in would let a deleted call site be
            // satisfied by the test that is supposed to catch the deletion.
            let production = source
                .split_once("\n#[cfg(test)]\nmod tests {")
                .expect("forge's unit tests live at the end of the file")
                .0;
            let run_body = production
                .split_once("\npub fn run() -> glib::ExitCode {")
                .expect("forge has exactly one startup entry point")
                .1;

            // Built rather than written out, so this test's own source does
            // not count as one of the call sites it is looking for.
            let register = format!(
                "organism_memory::{}(Box::new(OrganismLane))",
                "init_scheduler"
            );
            let registered_at = run_body
                .find(&register)
                .unwrap_or_else(|| panic!("run() must call {register}"));
            let identity_at = run_body
                .find("identity::init(")
                .expect("run() initialises the shared identity");
            let load_at = run_body
                .find(".and_then(jterm_core::organism_memory::OrganismMemory::load)")
                .expect("run() opens the organism memory file");

            assert!(
                identity_at < registered_at,
                "the write lane is registered beside identity::init, not before it"
            );
            assert!(
                registered_at < load_at,
                "a lane registered after the first load is ignored for that window"
            );

            // The lane forge lends is forge's persistence worker; a lane that
            // stopped routing through it would keep this whole file compiling
            // and every organism write would still land, just off the queue
            // that coalesces and shuts down with the rest of forge's writes.
            let lane = production
                .split_once("impl jterm_core::organism_memory::MemoryScheduler for OrganismLane {")
                .expect("forge implements the scheduler contract exactly once")
                .1;
            let lane = &lane[..lane.find("\n}\n").expect("the impl block is closed")];
            for routed in [
                "persistence::PersistenceKey::for_path(write.kind(), write.path())",
                "persistence::enqueue(key, operation, move || write.run())",
            ] {
                assert!(
                    lane.contains(routed),
                    "the organism lane must be forge's persistence lane: {routed}"
                );
            }
        }
    }

    mod gdk_chord_edge {
        //! The gdk → [`Chord`] translation is pure data (no GTK runtime),
        //! so its GTK-only facts are pinned here: ISO_Left_Tab folding,
        //! keypad folding, Super/Meta mapping, unicode lowercasing, and F-key naming.
        use super::super::{chord_from_gdk, find_f3_reverse};
        use gtk4::gdk::{Key, ModifierType};
        use jterm_core::keybindings::parse;

        const CTRL: ModifierType = ModifierType::CONTROL_MASK;
        const CTRL_SHIFT: ModifierType = ModifierType::CONTROL_MASK.union(ModifierType::SHIFT_MASK);

        #[test]
        fn search_entry_f3_respects_direction_and_leaves_other_keys_alone() {
            assert_eq!(find_f3_reverse(Key::F3, ModifierType::empty()), Some(false));
            assert_eq!(
                find_f3_reverse(Key::F3, ModifierType::SHIFT_MASK | ModifierType::LOCK_MASK),
                Some(true)
            );
            for modifier in [
                ModifierType::CONTROL_MASK,
                ModifierType::ALT_MASK,
                ModifierType::META_MASK,
                ModifierType::SUPER_MASK,
                ModifierType::HYPER_MASK,
            ] {
                assert_eq!(find_f3_reverse(Key::F3, modifier), None);
                assert_eq!(
                    find_f3_reverse(Key::F3, modifier | ModifierType::SHIFT_MASK),
                    None
                );
            }
            assert_eq!(find_f3_reverse(Key::Return, ModifierType::empty()), None);
            assert_eq!(find_f3_reverse(Key::a, ModifierType::empty()), None);
        }

        #[test]
        fn events_translate_to_the_same_chords_config_strings_parse_to() {
            let cases: &[(Key, ModifierType, &str)] = &[
                // Shifted letters arrive uppercase from GTK.
                (Key::T, CTRL_SHIFT, "Ctrl+Shift+T"),
                (Key::t, CTRL, "Ctrl+T"),
                // Shift+Tab arrives as ISO_Left_Tab and folds to Tab.
                (Key::ISO_Left_Tab, CTRL_SHIFT, "Ctrl+Shift+Tab"),
                (Key::Tab, CTRL, "Ctrl+Tab"),
                // Shifted digit rows deliver the symbol keysym.
                (Key::exclam, CTRL_SHIFT, "Ctrl+Shift+!"),
                (Key::equal, CTRL, "Ctrl+="),
                (Key::backslash, CTRL, "Ctrl+backslash"),
                // Main-row digits.
                (Key::_1, CTRL, "Ctrl+1"),
                (Key::_0, CTRL, "Ctrl+0"),
                // Numeric keypad digits share the family's main-row chords.
                (Key::KP_1, CTRL, "Ctrl+1"),
                (Key::KP_0, CTRL, "Ctrl+0"),
                // GDK exposes platform Super/Meta masks separately; both map
                // to the grammar's portable Super modifier.
                (Key::t, ModifierType::SUPER_MASK, "Super+T"),
                (Key::t, ModifierType::META_MASK, "Super+T"),
                // Named keys and function keys.
                (Key::Page_Up, CTRL, "Ctrl+PageUp"),
                (Key::Return, CTRL, "Ctrl+Enter"),
                (Key::F12, ModifierType::empty(), "F12"),
            ];
            for (keyval, state, chord_str) in cases {
                let want = parse(chord_str).expect("test chord parses");
                assert_eq!(
                    chord_from_gdk(*keyval, *state),
                    Some(want),
                    "{keyval:?} + {state:?} must translate to {chord_str}"
                );
            }
        }

        #[test]
        fn irrelevant_modifier_bits_are_masked_out() {
            let noisy = CTRL_SHIFT | ModifierType::LOCK_MASK | ModifierType::BUTTON1_MASK;
            assert_eq!(
                chord_from_gdk(Key::T, noisy),
                Some(parse("Ctrl+Shift+T").unwrap())
            );
        }

        #[test]
        fn keypad_digits_fold_but_keypad_control_and_operator_keys_remain_distinct() {
            assert_eq!(
                chord_from_gdk(Key::KP_1, CTRL),
                Some(parse("Ctrl+1").unwrap())
            );
            assert_eq!(chord_from_gdk(Key::KP_Enter, CTRL), None);
            assert_eq!(chord_from_gdk(Key::KP_Add, CTRL), None);
        }

        #[test]
        fn modifier_only_and_unmappable_keysyms_produce_no_chord() {
            assert_eq!(chord_from_gdk(Key::Control_L, CTRL), None);
            assert_eq!(chord_from_gdk(Key::Shift_L, CTRL_SHIFT), None);
            // F25 exists as a keysym but is outside the family's F1..F24.
            assert_eq!(chord_from_gdk(Key::F25, ModifierType::empty()), None);
        }
    }

    #[test]
    fn gtk_receives_only_the_sanitized_program_name() {
        // Keep this assertion beside the GApplication boundary.  Launch
        // options belong exclusively to cli::handle_early_args and must never
        // be forwarded for a second parse.
        assert_eq!(super::GTK_APPLICATION_ARGV, ["forge"]);
        assert_eq!(super::GTK_APPLICATION_ARGV.len(), 1);
    }

    #[test]
    fn last_used_tab_overlaps_new_tab_without_losing_or_repeating_either_action() {
        let recent = Action::SwitchToLastUsedTab;
        for (first, second) in [
            ((28, Action::NewTab), (33, recent)),
            ((33, recent), (28, Action::NewTab)),
        ] {
            let mut pending = super::DeferredFocusShortcuts::default();
            pending.press(28, Action::NewTab);
            pending.press(33, recent);
            assert_eq!(pending.release(37), None);
            assert!(!pending.owns_repeat(37));
            assert!(pending.owns_repeat(28) && pending.owns_repeat(33));
            assert_eq!(pending.release(first.0), Some(first.1));
            assert_eq!(pending.release(first.0), None);
            assert!(!pending.owns_repeat(first.0));
            assert!(pending.owns_repeat(second.0));
            assert_eq!(pending.release(second.0), Some(second.1));
            assert_eq!(pending.release(second.0), None);
        }
    }

    #[test]
    fn new_tab_runs_after_trigger_release_even_with_modifiers_still_held() {
        let mut pending = super::DeferredFocusShortcuts::default();
        pending.press(28, Action::NewTab);
        assert_eq!(pending.release(28), Some(Action::NewTab));
        assert_eq!(pending.release(28), None);
    }

    #[test]
    fn new_tab_ignores_unrelated_key_releases() {
        let mut pending = super::DeferredFocusShortcuts::default();
        pending.press(28, Action::NewTab);
        assert_eq!(pending.release(37), None);
        assert_eq!(pending.release(28), Some(Action::NewTab));
    }

    #[test]
    fn deactivation_discards_all_deferred_tab_shortcuts() {
        let mut pending = super::DeferredFocusShortcuts::default();
        pending.press(28, Action::NewTab);
        pending.press(33, Action::SwitchToLastUsedTab);
        pending.reset();
        for key in [28, 33] {
            assert!(!pending.owns_repeat(key));
            assert_eq!(pending.release(key), None);
        }
    }

    #[test]
    fn tab_focus_waits_for_mapping_before_grabbing() {
        let frame = super::next_tab_focus_frame(false, false, 1);
        assert_eq!(
            frame,
            super::TabFocusFrame {
                stable_frames: 0,
                should_grab: false,
                complete: false,
            }
        );
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn mapped_startup_terminal_owns_the_first_key_before_a_tick() {
        use gtk4::prelude::*;
        use std::cell::Cell;
        use std::rc::Rc;

        gtk4::init().expect("GTK display");
        let notebook = gtk4::Notebook::new();
        let terminal = gtk4::TextView::new();
        notebook.append_page(&terminal, None::<&gtk4::Widget>);
        let chrome = gtk4::Button::with_label("Close");
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&chrome);
        root.append(&notebook);
        let window = gtk4::Window::builder().child(&root).build();
        window.present();
        assert!(terminal.is_mapped());
        assert!(chrome.grab_focus());
        let generation = Rc::new(Cell::new(2));
        let request = |id| {
            super::queue_startup_terminal_focus(
                &notebook,
                &window,
                generation.clone(),
                id,
                terminal.clone(),
                0,
                gtk4::SearchBar::new(),
            );
        };
        request(1);
        assert_eq!(GtkWindowExt::focus(&window), Some(chrome.upcast()));
        request(2);
        assert_eq!(GtkWindowExt::focus(&window), Some(terminal.upcast()));
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_terminal_focus_survives_delayed_window_mapping() {
        use gtk4::prelude::*;
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};

        gtk4::init().expect("GTK display");
        let notebook = gtk4::Notebook::new();
        let terminal = vte4::Terminal::new();
        notebook.append_page(&terminal, None::<&gtk4::Widget>);
        // A focusable chrome control precedes the terminal, as in the real
        // window. GTK's default initial focus must not make this pass without
        // the terminal reconciliation request.
        let chrome = gtk4::Entry::new();
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&chrome);
        root.append(&notebook);
        let window = gtk4::Window::builder().child(&root).build();
        let generation = Rc::new(Cell::new(1));
        super::queue_startup_terminal_focus(
            &notebook,
            &window,
            generation.clone(),
            1,
            terminal.clone(),
            0,
            gtk4::SearchBar::new(),
        );
        let context = gtk4::glib::MainContext::default();
        // Drain startup idles before mapping: a one-idle focus request expires
        // here, whereas the production frame request remains attached.
        while context.iteration(false) {}
        assert!(!terminal.is_mapped());
        assert!(!terminal.has_focus());
        let moved = Rc::new(Cell::new(false));
        let moved_tick = moved.clone();
        let terminal_tick = terminal.clone();
        let chrome_tick = chrome.clone();
        notebook.add_tick_callback(move |_, _| {
            if terminal_tick.has_focus() {
                assert!(chrome_tick.grab_focus());
                moved_tick.set(true);
                gtk4::glib::ControlFlow::Break
            } else {
                gtk4::glib::ControlFlow::Continue
            }
        });
        window.present();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !moved.get() {
            while context.iteration(false) {}
            assert!(
                Instant::now() < deadline,
                "startup VTE never acquired focus"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // Interrupt immediately after the first acquisition, before waiting
        // out the two stable frames. A newer chrome owner retires the request.
        assert_ne!(generation.get(), 1);
        let settle = Instant::now() + Duration::from_millis(150);
        while Instant::now() < settle {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!terminal.has_focus(), "startup must not steal newer focus");
        let owner = gtk4::prelude::GtkWindowExt::focus(&window).expect("chrome owner");
        assert!(owner == chrome.clone().upcast::<gtk4::Widget>() || owner.is_ancestor(&chrome));
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_focus_completion_releases_ownership_and_closed_requests() {
        use gtk4::prelude::*;
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};
        gtk4::init().expect("GTK display");
        let context = gtk4::glib::MainContext::default();
        let settle = || {
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                while context.iteration(false) {}
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let notebook = gtk4::Notebook::new();
        let terminal = vte4::Terminal::new();
        notebook.append_page(&terminal, None::<&gtk4::Widget>);
        let chrome = gtk4::Entry::new();
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&chrome);
        root.append(&notebook);
        let window = gtk4::Window::builder().child(&root).build();
        let generation = Rc::new(Cell::new(1));
        let controllers = window.observe_controllers();
        let baseline_controllers = controllers.n_items();
        super::queue_startup_terminal_focus(
            &notebook,
            &window,
            generation.clone(),
            1,
            terminal.clone(),
            0,
            gtk4::SearchBar::new(),
        );
        assert_eq!(controllers.n_items(), baseline_controllers + 2);
        window.present();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !terminal.has_focus() || controllers.n_items() != baseline_controllers {
            while context.iteration(false) {}
            assert!(
                Instant::now() < deadline,
                "startup focus never settled and released its guard"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(terminal.has_focus());
        assert_eq!(generation.get(), 1);
        assert!(chrome.grab_focus());
        settle();
        // The completed request has removed its notify hook, not merely
        // stopped trying to focus the terminal while retaining ownership.
        assert_eq!(generation.get(), 1);
        assert!(!terminal.has_focus());
        window.close();

        let stale_notebook = gtk4::Notebook::new();
        let stale_terminal = vte4::Terminal::new();
        stale_notebook.append_page(&stale_terminal, None::<&gtk4::Widget>);
        let stale_window = gtk4::Window::builder().child(&stale_notebook).build();
        super::queue_startup_terminal_focus(
            &stale_notebook,
            &stale_window,
            Rc::new(Cell::new(1)),
            1,
            stale_terminal.clone(),
            0,
            gtk4::SearchBar::new(),
        );
        let stale_window_weak = stale_window.downgrade();
        let stale_notebook_weak = stale_notebook.downgrade();
        let stale_terminal_weak = stale_terminal.downgrade();
        stale_window.destroy();
        drop(stale_window);
        drop(stale_notebook);
        drop(stale_terminal);
        while context.iteration(false) {}
        assert!(stale_window_weak.upgrade().is_none());
        assert!(stale_notebook_weak.upgrade().is_none());
        assert!(stale_terminal_weak.upgrade().is_none());
        let replacement = gtk4::Window::new();
        // Remove from its old root before reusing the entry.
        root.remove(&chrome);
        replacement.set_child(Some(&chrome));
        replacement.present();
        assert!(chrome.grab_focus());
        settle();
        let owner = gtk4::prelude::GtkWindowExt::focus(&replacement).expect("replacement owner");
        assert!(owner == chrome.clone().upcast::<gtk4::Widget>() || owner.is_ancestor(&chrome));
        replacement.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_chat_focus_recovers_a_passive_root_without_stealing_user_focus() {
        assert_startup_focus_recovers_passive_root("term-chat-root");
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_block_focus_recovers_a_passive_root_without_stealing_user_focus() {
        assert_startup_focus_recovers_passive_root("developer-block-canvas");
    }

    fn assert_startup_focus_recovers_passive_root(mode_class: &str) {
        use gtk4::prelude::*;
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};

        gtk4::init().expect("GTK display");
        let context = gtk4::glib::MainContext::default();
        let notebook = gtk4::Notebook::new();
        let terminal = gtk4::TextView::new();
        let pane = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        pane.add_css_class("term-view-root");
        pane.add_css_class(mode_class);
        pane.set_focusable(true);
        pane.append(&terminal);
        notebook.append_page(&pane, None::<&gtk4::Widget>);
        let chrome = gtk4::Entry::new();
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&chrome);
        root.append(&notebook);
        let window = gtk4::Window::builder().child(&root).build();
        let generation = Rc::new(Cell::new(1));
        let controllers = window.observe_controllers();
        let original_controllers = controllers.n_items();
        super::queue_startup_terminal_focus(
            &notebook,
            &window,
            generation.clone(),
            1,
            terminal.clone(),
            0,
            gtk4::SearchBar::new(),
        );
        let displaced = Rc::new(Cell::new(false));
        let displaced_tick = displaced.clone();
        let terminal_tick = terminal.clone();
        let pane_tick = pane.clone();
        notebook.add_tick_callback(move |_, _| {
            if terminal_tick.has_focus() {
                // Model the mapped Chat dock's automatic focus fallback.
                assert!(pane_tick.grab_focus());
                displaced_tick.set(true);
                gtk4::glib::ControlFlow::Break
            } else {
                gtk4::glib::ControlFlow::Continue
            }
        });
        window.present();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !displaced.get()
            || !terminal.has_focus()
            || controllers.n_items() != original_controllers
        {
            while context.iteration(false) {}
            assert!(Instant::now() < deadline, "Chat input did not recover");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            generation.get(),
            1,
            "passive layout must retain startup intent"
        );
        assert!(chrome.grab_focus());
        let settle = Instant::now() + Duration::from_millis(150);
        while Instant::now() < settle {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            !terminal.has_focus(),
            "completed startup must respect user controls"
        );
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_chat_click_retires_even_a_same_pane_recovery() {
        use gtk4::prelude::*;
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};
        gtk4::init().expect("GTK display");
        let context = gtk4::glib::MainContext::default();
        let notebook = gtk4::Notebook::new();
        let terminal = gtk4::TextView::new();
        let pane = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        pane.add_css_class("term-view-root");
        pane.add_css_class("term-chat-root");
        pane.set_focusable(true);
        pane.append(&terminal);
        notebook.append_page(&pane, None::<&gtk4::Widget>);
        let window = gtk4::Window::builder().child(&notebook).build();
        let generation = Rc::new(Cell::new(1));
        super::queue_startup_terminal_focus(
            &notebook,
            &window,
            generation.clone(),
            1,
            terminal.clone(),
            0,
            gtk4::SearchBar::new(),
        );
        let controllers = window.observe_controllers();
        let click = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index))
            .filter_map(|controller| controller.downcast::<gtk4::GestureClick>().ok())
            .find(|gesture| gesture.propagation_phase() == gtk4::PropagationPhase::Capture)
            .expect("startup click guard");
        click.emit_by_name::<()>("pressed", &[&1i32, &100.0f64, &100.0f64]);
        assert_ne!(
            generation.get(),
            1,
            "explicit pointer input cancels startup intent"
        );
        window.present();
        assert!(pane.grab_focus());
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            pane.has_focus(),
            "startup must not override the selected pane root"
        );
        assert!(!terminal.has_focus());
        window.close();
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn startup_chat_transient_owner_is_scoped_to_its_native_pane() {
        use gtk4::prelude::*;
        gtk4::init().expect("GTK display");
        let terminal = gtk4::TextView::new();
        let pane = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        pane.add_css_class("term-view-root");
        pane.add_css_class("term-chat-root");
        pane.append(&terminal);
        let target: gtk4::Widget = terminal.upcast();
        assert!(super::startup_focus_is_transient_pane_root(
            &target,
            pane.upcast_ref()
        ));
        let other = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        other.add_css_class("term-view-root");
        other.add_css_class("term-chat-root");
        assert!(!super::startup_focus_is_transient_pane_root(
            &target,
            other.upcast_ref()
        ));
        let entry = gtk4::Entry::new();
        pane.append(&entry);
        assert!(!super::startup_focus_is_transient_pane_root(
            &target,
            entry.upcast_ref()
        ));
        pane.remove_css_class("term-chat-root");
        assert!(!super::startup_focus_is_transient_pane_root(
            &target,
            pane.upcast_ref()
        ));
        pane.add_css_class("developer-block-canvas");
        assert!(super::startup_focus_is_transient_pane_root(
            &target,
            pane.upcast_ref()
        ));
        other.remove_css_class("term-chat-root");
        other.add_css_class("developer-block-canvas");
        assert!(!super::startup_focus_is_transient_pane_root(
            &target,
            other.upcast_ref()
        ));
    }

    #[test]
    fn unmapped_logical_focus_does_not_complete_ime_focus_request() {
        let frame = super::next_tab_focus_frame(false, true, 1);
        assert_eq!(
            frame,
            super::TabFocusFrame {
                stable_frames: 0,
                should_grab: false,
                complete: false,
            }
        );
    }

    #[test]
    fn mapped_tab_retries_focus_then_requires_two_stable_frames() {
        let retry = super::next_tab_focus_frame(true, false, 0);
        assert!(retry.should_grab);
        assert!(!retry.complete);

        let first = super::next_tab_focus_frame(true, true, retry.stable_frames);
        assert_eq!(first.stable_frames, 1);
        assert!(!first.complete);

        let second = super::next_tab_focus_frame(true, true, first.stable_frames);
        assert_eq!(second.stable_frames, 2);
        assert!(second.complete);
    }

    #[test]
    fn losing_focus_resets_stability_and_requests_another_grab() {
        let frame = super::next_tab_focus_frame(true, false, 1);
        assert_eq!(
            frame,
            super::TabFocusFrame {
                stable_frames: 0,
                should_grab: true,
                complete: false,
            }
        );
    }

    #[test]
    fn stale_tab_focus_request_cannot_steal_focus_back() {
        assert!(super::tab_focus_request_is_current(9, 9, Some(2), 2));
        assert!(!super::tab_focus_request_is_current(10, 9, Some(2), 2));
        assert!(!super::tab_focus_request_is_current(9, 9, Some(1), 2));
    }

    #[test]
    fn topology_focus_request_supersedes_hover_target_on_the_same_page() {
        let hover_generation = 41;
        let moved_pane_generation = hover_generation + 1;
        let selected_page = Some(3);

        assert!(!super::tab_focus_request_is_current(
            moved_pane_generation,
            hover_generation,
            selected_page,
            3,
        ));
        assert!(super::tab_focus_request_is_current(
            moved_pane_generation,
            moved_pane_generation,
            selected_page,
            3,
        ));
    }
}
