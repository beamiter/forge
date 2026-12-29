use adw::prelude::*;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::gdk::RGBA;
use gtk4::gio;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::pango::FontDescription;
#[cfg(any(test, forge_legacy_renderer))]
use gtk4::Orientation;
use gtk4::{glib, Entry, Label, Paned};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
use std::os::fd::AsRawFd;
use std::rc::Rc;
#[cfg(any(test, forge_legacy_renderer))]
use std::sync::Arc;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
use vte4::{CursorBlinkMode, CursorShape};
#[cfg(any(test, forge_legacy_renderer))]
use vte4::{Terminal, TerminalExt, TerminalExtManual};

#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
mod launch_owner;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
mod launch_recovery;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
mod launch_state;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
mod launch_success;
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
pub(crate) use launch_recovery::close_terminal_launch;

#[cfg(any(test, forge_legacy_renderer))]
use crate::config::Config;
#[cfg(any(test, forge_legacy_renderer))]
use crate::process::ChildLifecycle;
use crate::process::EscalationPolicy;

/// Shutdown ladder for a terminal pane's shell.
///
/// Both backends give their child a session of its own — `OwnedPty` calls
/// `setsid` between fork and exec, and VTE does the same in its PTY child
/// setup — so a pane owns everything in that session, not merely a process
/// group. Shell job control puts each foreground command in its own group, so
/// only the session sweep reaches a stubborn background job on pane close.
pub(crate) const TERMINAL_ESCALATION: EscalationPolicy = EscalationPolicy::SESSION_DRAIN;

/// Where a pane's child lifecycle is parked on its live VTE widget.
///
/// The lifecycle, not a bare pid, is what travels with the widget: it carries
/// the reap owner (VTE's glib child watch for a conventional pane, this
/// process for a Block pane), so widget-tree teardown paths never have to
/// infer ownership from the widget type — and can never signal a pid that has
/// already been reaped and recycled.
#[cfg(any(test, forge_legacy_renderer))]
const CHILD_LIFECYCLE_DATA_KEY: &str = "child-lifecycle";

/// Attach a pane's child lifecycle to the live VTE that displays it.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn set_terminal_child_lifecycle(terminal: &Terminal, lifecycle: Arc<ChildLifecycle>) {
    unsafe {
        terminal.set_data::<Arc<ChildLifecycle>>(CHILD_LIFECYCLE_DATA_KEY, lifecycle);
    }
}

/// The child lifecycle of the shell shown by `terminal`, if one was attached.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn terminal_child_lifecycle(terminal: &Terminal) -> Option<Arc<ChildLifecycle>> {
    unsafe {
        terminal
            .data::<Arc<ChildLifecycle>>(CHILD_LIFECYCLE_DATA_KEY)
            .map(|lifecycle| Arc::clone(lifecycle.as_ref()))
    }
}

/// The shell pid behind `terminal`, for `/proc` probes and logging only.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn terminal_child_pid(terminal: &Terminal) -> Option<i32> {
    terminal_child_lifecycle(terminal).map(|lifecycle| lifecycle.pid())
}

fn belongs_to_selected_notebook_page(widget: &impl IsA<gtk4::Widget>) -> bool {
    let widget = widget.as_ref();
    // GTK4 Notebook keeps its pages inside an internal GtkStack, so walking
    // plain `parent()` links never lands on a widget that equals `nth_page`.
    // Resolve the Notebook ancestor first, then test page membership downward.
    let Some(notebook) = widget
        .ancestor(gtk4::Notebook::static_type())
        .and_downcast::<gtk4::Notebook>()
    else {
        return true;
    };
    notebook
        .current_page()
        .and_then(|page| notebook.nth_page(Some(page)))
        .is_some_and(|selected| widget == &selected || widget.is_ancestor(&selected))
}

/// Automatic map/tab focus must not reveal a live child through retained
/// history. Keep the actual focus-in (including IM context activation), and
/// restore every native viewport policy before later manual focus navigation.
pub(crate) fn focus_terminal_without_viewport_reveal(terminal: &impl IsA<gtk4::Widget>) -> bool {
    let mut viewports = Vec::new();
    let mut ancestor = terminal.parent();
    while let Some(widget) = ancestor {
        ancestor = widget.parent();
        if let Ok(viewport) = widget.downcast::<gtk4::Viewport>() {
            let reveal = viewport.is_scroll_to_focus();
            viewport.set_scroll_to_focus(false);
            viewports.push((viewport, reveal));
        }
    }
    let focused = terminal.grab_focus();
    for (viewport, reveal) in viewports {
        viewport.set_scroll_to_focus(reveal);
    }
    focused
}

/// Focus a mapped terminal now, then once more after the current container
/// transition.
///
/// Notebook activation owns its page- and generation-scoped frame retries in
/// `main.rs`. This generic fallback is deliberately gated by `is_mapped()`, so
/// a page hidden by a later Ctrl+PageUp/PageDown cannot steal focus back while
/// dialogs and freshly reparented panes can still restore focus after closing.
/// Never logically focus an unmapped VTE: doing so can prevent its IM context
/// from receiving a real focus-in when the widget is first mapped.
pub(crate) fn focus_terminal(terminal: &impl IsA<gtk4::Widget>) {
    let terminal = terminal.as_ref();
    let mapped = terminal.is_mapped();
    let on_page = belongs_to_selected_notebook_page(terminal);
    if mapped && on_page {
        let grabbed = terminal.grab_focus();
        log::debug!(
            "focus_terminal: grab_focus -> {grabbed}, has_focus={}",
            terminal.has_focus()
        );
    } else {
        log::debug!("focus_terminal: skipped immediate grab (mapped={mapped} on_page={on_page})");
    }
    if mapped && on_page && terminal.has_focus() {
        // The explicit request succeeded. Only repair that ownership; a
        // reopened search or another pane selected before idle supersedes it.
        crate::block_view::restore_live_focus_deferred(terminal);
        return;
    }
    let deferred = terminal.clone();
    glib::idle_add_local_once(move || {
        if deferred.is_mapped() && belongs_to_selected_notebook_page(&deferred) {
            let grabbed = deferred.grab_focus();
            log::debug!(
                "focus_terminal(deferred): grab_focus -> {grabbed}, has_focus={}",
                deferred.has_focus()
            );
        }
    });
}

/// Apply the visual profile shared by regular VTE mode, block mode's live
/// surface, and block snapshots. Keeping this in one place prevents a runtime
/// theme change from making the two terminal modes drift apart.
/// One Pango parse per distinct font string, shared by every VTE.
///
/// Building the description re-parses the same configured string for the live
/// surface and for both read-only VTEs of every finished card. The value
/// changes only when the config does, so a one-entry cache is enough — keyed
/// on the icon fallback too, since that is the other half of what gets built.
#[cfg(any(test, forge_legacy_renderer))]
fn with_font_description<R>(config: &Config, f: impl FnOnce(&FontDescription) -> R) -> R {
    thread_local! {
        static CACHED: std::cell::RefCell<Option<(String, Option<String>, FontDescription)>> =
            const { std::cell::RefCell::new(None) };
    }
    let icon_family = crate::font::icon_family(config);
    CACHED.with(|cached| {
        let mut cached = cached.borrow_mut();
        let current = cached.as_ref().is_some_and(|(desc, icon, _)| {
            desc == &config.font_desc && icon.as_deref() == icon_family
        });
        if !current {
            *cached = Some((
                config.font_desc.clone(),
                icon_family.map(str::to_owned),
                crate::font::font_description(&config.font_desc, icon_family),
            ));
        }
        let (_, _, parsed) = cached.as_ref().expect("populated above");
        f(parsed)
    })
}

#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn apply_terminal_theme(terminal: &Terminal, config: &Config) {
    let palette_refs: Vec<&RGBA> = config.palette.iter().collect();
    terminal.set_colors(
        Some(&config.foreground),
        Some(&config.background),
        &palette_refs,
    );
    terminal.set_color_bold(None);
    terminal.set_color_cursor(Some(&config.cursor));
    terminal.set_color_cursor_foreground(Some(&config.cursor_foreground));
    with_font_description(config, |font_desc| {
        terminal.set_font(Some(font_desc));
    });
    terminal.set_font_scale(config.default_font_scale);
}

#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
pub(crate) fn create_terminal(config: &Config) -> Terminal {
    let font_scale = config.default_font_scale;
    let terminal = Terminal::builder()
        .hexpand(true)
        .vexpand(true)
        .name("term_name")
        .can_focus(true)
        .allow_hyperlink(true)
        .bold_is_bright(true)
        .input_enabled(true)
        .scrollback_lines(config.terminal_scrollback_lines)
        .cursor_blink_mode(CursorBlinkMode::System)
        .cursor_shape(CursorShape::Block)
        .font_scale(font_scale)
        .opacity(1.0)
        .pointer_autohide(true)
        .enable_sixel(true)
        .build();

    terminal.set_mouse_autohide(true);
    // Match the canonical xterm/VTE erase sequences explicitly instead of
    // inheriting distro- or profile-dependent defaults.
    terminal.set_backspace_binding(vte4::EraseBinding::AsciiDelete);
    terminal.set_delete_binding(vte4::EraseBinding::DeleteSequence);

    apply_terminal_theme(&terminal, config);

    // Set regex for hyperlinks
    let regex_pattern = vte4::Regex::for_match(
        r"https?://[[:graph:]]+",
        pcre2_sys::PCRE2_CASELESS | pcre2_sys::PCRE2_MULTILINE,
    );
    terminal.match_add_regex(&regex_pattern.unwrap(), 0);

    terminal
}

// ─── VteTerminalView ──────────────────────────────────────────────────────

/// Shared lists of observer callbacks, keyed by the payload they receive.
type StrCallbacks = Rc<RefCell<Vec<Box<dyn Fn(&str)>>>>;
type IntCallbacks = Rc<RefCell<Vec<Box<dyn Fn(i32)>>>>;
type VoidCallbacks = Rc<RefCell<Vec<Box<dyn Fn()>>>>;

#[allow(dead_code)]
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
pub struct VteTerminalView {
    root: gtk4::Box,
    launch_recovery: Rc<launch_recovery::LaunchRecovery>,
    /// Status strip above the grid, shown only while this pane's tab is split.
    pane_header: crate::ui::PaneHeader,
    terminal: Terminal,
    config: Rc<RefCell<Config>>,
    cwd_callbacks: StrCallbacks,
    exited_callbacks: IntCallbacks,
    launch_failed_callbacks: StrCallbacks,
    bell_callbacks: VoidCallbacks,
    title_callbacks: StrCallbacks,
    activity_callbacks: VoidCallbacks,
    organism: Rc<crate::ui::VteOrganismSurface>,
}

#[allow(dead_code)]
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
impl VteTerminalView {
    pub fn new(
        config: Rc<RefCell<Config>>,
        shell_argv: &[String],
        working_directory: Option<&str>,
        session_id: Option<&str>,
        initial_commands: &[String],
        env_extra: Vec<(String, String)>,
        on_launched: Option<Box<dyn FnOnce()>>,
    ) -> Self {
        // Create Terminal widget
        let terminal = create_terminal(&config.borrow());
        if crate::agent_cli::is_inline_launch(shell_argv) {
            crate::block_view::install_inline_cli_reading(&terminal);
        }

        // Wrap with scrollbar, then stack the pane header above it. The outer
        // box is the pane's leaf widget, so the split tree still sees exactly
        // one widget per pane.
        let content = wrap_with_scrollbar(&terminal);
        let pane_header = crate::ui::PaneHeader::new();
        let root = gtk4::Box::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("vte-view-root");
        root.append(pane_header.widget());
        root.append(&content);
        let organism = crate::ui::VteOrganismSurface::new(&root, &terminal, &config.borrow());

        let cwd_callbacks = Rc::new(RefCell::new(Vec::<Box<dyn Fn(&str)>>::new()));
        let exited_callbacks = Rc::new(RefCell::new(Vec::<Box<dyn Fn(i32)>>::new()));
        let launch_failed_callbacks: StrCallbacks = Rc::new(RefCell::new(Vec::new()));
        let bell_callbacks = Rc::new(RefCell::new(Vec::<Box<dyn Fn()>>::new()));
        let title_callbacks = Rc::new(RefCell::new(Vec::<Box<dyn Fn(&str)>>::new()));
        let activity_callbacks = Rc::new(RefCell::new(Vec::<Box<dyn Fn()>>::new()));

        let launch_recovery = launch_recovery::LaunchRecovery::new(
            &root,
            &terminal,
            &organism,
            shell_argv,
            working_directory,
            session_id,
            initial_commands,
            env_extra,
            config.clone(),
            on_launched,
            launch_failed_callbacks.clone(),
        );
        root.insert_child_after(&launch_recovery.panel, Some(pane_header.widget()));

        // Listen for OSC 7 (CWD changes)
        let cwd_callbacks_clone = cwd_callbacks.clone();
        let terminal_for_cwd = terminal.clone();
        terminal.connect_current_directory_uri_notify(move |_| {
            if let Some(uri) = terminal_for_cwd.current_directory_uri() {
                let file = gio::File::for_uri(uri.as_str());
                if let Some(path) = file
                    .path()
                    .map(|p| p.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                {
                    let path = jterm_core::review_input::safe_inline_display(&path, 4 * 1024);
                    for callback in cwd_callbacks_clone.borrow().iter() {
                        callback(&path);
                    }
                }
            }
        });

        // Listen for child-exited signal. VTE hands over the raw `waitpid`
        // status its glib child watch observed; normalize it to the family's
        // exit-code convention once, here, so the lifecycle and every observer
        // see the same number a Block pane reports. Recording it retires the
        // pid: after this point the lifecycle refuses to signal a number VTE
        // has already released for reuse.
        let exited_callbacks_clone = exited_callbacks.clone();
        let launch_owner = launch_recovery.owner.clone();
        terminal.connect_child_exited(move |term, status| {
            let Some(code) = crate::process::exit_code_from_wait_status(status) else {
                // A stop or continue report: the child is still alive.
                return;
            };
            let admitted_child =
                launch_owner.note_exit(code) && !crate::gtk_process::vte_closed(term);
            // The owned session reaper has already cached this exit.
            let _ = term;
            if !admitted_child {
                return;
            }
            for callback in exited_callbacks_clone.borrow().iter() {
                callback(code);
            }
        });

        // Listen for bell signal
        let bell_callbacks_clone = bell_callbacks.clone();
        terminal.connect_bell(move |_term| {
            for callback in bell_callbacks_clone.borrow().iter() {
                callback();
            }
        });

        // Listen for window-title-changed signal
        let title_callbacks_clone = title_callbacks.clone();
        let terminal_for_title = terminal.clone();
        // An empty title is forwarded too: it is a program handing the title
        // back (claude and codex send `OSC 0 ;` on exit), and the tab returns
        // to its cwd-derived default, as it does in Block mode.
        terminal.connect_window_title_changed(move |_term| {
            let title = terminal_for_title.window_title().unwrap_or_default();
            let title_str = jterm_core::review_input::safe_inline_display(&title, 512);
            for callback in title_callbacks_clone.borrow().iter() {
                callback(&title_str);
            }
        });

        // Listen for contents-changed signal (activity)
        let activity_callbacks_clone = activity_callbacks.clone();
        terminal.connect_contents_changed(move |_term| {
            for callback in activity_callbacks_clone.borrow().iter() {
                callback();
            }
        });

        // Failure is separate from child-exited. Recovery is opt-in and never
        // starts another process until its Retry launch button is activated.
        launch_recovery.start();

        VteTerminalView {
            root,
            launch_recovery,
            pane_header,
            terminal,
            config,
            cwd_callbacks,
            exited_callbacks,
            launch_failed_callbacks,
            bell_callbacks,
            title_callbacks,
            activity_callbacks,
            organism,
        }
    }

    /// Ordinary local shells only; never enable this for task or remote views.
    pub(crate) fn enable_local_launch_recovery(&self) {
        self.launch_recovery.enable();
    }

    pub(crate) fn pane_header(&self) -> &crate::ui::PaneHeader {
        &self.pane_header
    }

    pub(crate) fn organism_presentation_surface(&self) -> Rc<crate::ui::VteOrganismSurface> {
        self.organism.clone()
    }

    pub(crate) fn set_organism_local(&self, local: bool) {
        self.organism.set_local(local);
    }

    pub(crate) fn sync_organism(&self, enabled: bool, motion: crate::config::OrganismMotion) {
        self.organism.apply_settings(enabled, motion);
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    pub fn vte(&self) -> &Terminal {
        &self.terminal
    }

    pub fn connect_cwd_changed<F>(&self, callback: F)
    where
        F: Fn(&str) + 'static,
    {
        self.cwd_callbacks.borrow_mut().push(Box::new(callback));
    }

    pub fn connect_exited<F>(&self, callback: F)
    where
        F: Fn(i32) + 'static,
    {
        self.exited_callbacks.borrow_mut().push(Box::new(callback));
    }

    /// Observe an admitted successful spawn, never an exec failure or a
    /// settlement-only cleanup notification.
    pub(crate) fn connect_launched(&self, callback: impl FnOnce() + 'static) {
        self.launch_recovery.connect_launched(callback);
    }

    pub(crate) fn connect_launch_failed<F>(&self, callback: F)
    where
        F: Fn(&str) + 'static,
    {
        self.launch_failed_callbacks
            .borrow_mut()
            .push(Box::new(callback));
    }

    pub fn grab_focus(&self) {
        focus_terminal(&self.terminal);
    }

    pub fn copy_to_clipboard(&self) {
        crate::vte_reference::copy_selection(&self.terminal);
    }

    pub fn paste_from_clipboard(&self) {
        self.terminal.paste_clipboard();
    }

    pub fn connect_bell<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        self.bell_callbacks.borrow_mut().push(Box::new(callback));
    }

    pub fn connect_title_changed<F>(&self, callback: F)
    where
        F: Fn(&str) + 'static,
    {
        self.title_callbacks.borrow_mut().push(Box::new(callback));
    }

    pub fn connect_activity<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        self.activity_callbacks
            .borrow_mut()
            .push(Box::new(callback));
    }

    /// Takes the configured string, not a parsed description: the surface gets
    /// an icon fallback appended that the user's font string must not carry.
    pub fn set_font(&self, desc: &str) {
        let font_desc = crate::font::terminal_font_description(desc, &self.config.borrow());
        self.terminal.set_font(Some(&font_desc));
    }

    pub fn set_font_scale(&self, scale: f64) {
        self.terminal.set_font_scale(scale);
    }

    pub fn apply_theme(&self) {
        let config = self.config.borrow();
        apply_terminal_theme(&self.terminal, &config);
    }

    pub fn write_input(&self, data: &[u8]) {
        self.terminal.feed_child(data);
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(pty) = self.terminal.pty() {
            let _ = pty.set_size(rows as i32, cols as i32);
        }
    }

    /// Tear this pane's shell down through the shared escalation ladder.
    ///
    /// Idempotent by construction: the second call — an explicit pane close
    /// followed by the widget's own teardown — finds a termination already in
    /// flight and does nothing.
    pub fn kill(&self) {
        self.launch_recovery.close();
        if let Some(lifecycle) = terminal_child_lifecycle(&self.terminal) {
            lifecycle.terminate(TERMINAL_ESCALATION);
        }
    }

    pub(crate) fn child_lifecycle(&self) -> Option<Arc<ChildLifecycle>> {
        terminal_child_lifecycle(&self.terminal)
    }

    pub(crate) fn child_cleanup(&self) -> Option<crate::gtk_process::ChildDrain> {
        crate::gtk_process::vte_cleanup(&self.terminal)
            .or_else(|| self.child_lifecycle().map(Into::into))
    }

    pub(crate) fn close_blocker(&self, foreground: Option<String>) -> Option<String> {
        crate::gtk_process::vte_blocker(&self.terminal, foreground)
    }

    pub fn pid_i32(&self) -> i32 {
        terminal_child_pid(&self.terminal).unwrap_or(0)
    }

    /// Borrow the VTE-managed master-side PTY descriptor for process probes.
    pub fn pty_fd_i32(&self) -> i32 {
        self.terminal
            .pty()
            .map(|pty| pty.fd().as_raw_fd())
            .unwrap_or(-1)
    }
}

/// Wrap a terminal in an hbox with a scrollbar on the right side.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn wrap_with_scrollbar(terminal: &Terminal) -> gtk4::Box {
    let hbox = gtk4::Box::new(Orientation::Horizontal, 0);
    hbox.set_hexpand(true);
    hbox.set_vexpand(true);
    hbox.add_css_class("terminal-box");
    let scrollbar = gtk4::Scrollbar::new(Orientation::Vertical, terminal.vadjustment().as_ref());
    hbox.append(terminal);
    hbox.append(&scrollbar);
    hbox
}

/// If the widget is a terminal inside a scrollbar wrapper box, return the wrapper box.
pub(crate) fn scrollbar_wrapper_of(term_widget: &gtk4::Widget) -> Option<gtk4::Box> {
    let parent = term_widget.parent()?;
    let bx = parent.clone().downcast::<gtk4::Box>().ok()?;
    if bx.has_css_class("terminal-box") {
        Some(bx)
    } else {
        None
    }
}

#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn terminal_working_directory(terminal: &Terminal) -> Option<String> {
    // This value starts local shells and navigates the local Files tree.
    // GFile::path() discards a file URI's remote authority, so it cannot be
    // the decoder here. Remote cwd metadata remains available on the view.
    if let Some(uri) = terminal.current_directory_uri() {
        if let Some(path) = local_osc7_working_directory(uri.as_str()) {
            return Some(path);
        }
    }
    // Fallback: read /proc/<pid>/cwd
    crate::process::process_cwd(terminal_child_pid(terminal)?)
}

/// Decode an OSC 7 path only in this machine's filesystem namespace.
fn local_osc7_working_directory(uri: &str) -> Option<String> {
    local_osc7_for_host(uri, glib::host_name().as_str())
}

fn local_osc7_for_host(uri: &str, local_host: &str) -> Option<String> {
    // Bound allocation and reject queries and fragments before GLib can
    // silently discard them. Literal filename characters use %3F and %23.
    if uri.len() > 16 * 1024 || uri.contains(['\0', '?', '#']) {
        return None;
    }
    let path = match glib::filename_from_uri(uri) {
        Ok((path, host)) => {
            if host.as_deref().is_some_and(|host| {
                !host.is_empty()
                    && !host.eq_ignore_ascii_case("localhost")
                    && !host.eq_ignore_ascii_case(local_host)
            }) {
                return None;
            }
            path
        }
        Err(_) => {
            // GLib rejects a digit at the start of the final hostname label,
            // including common container IDs. Only retry the exact local
            // authority and let GLib validate the original path as usual.
            let (host, suffix) = uri.strip_prefix("file://")?.split_once('/')?;
            if !host.eq_ignore_ascii_case(local_host)
                || !host
                    .rsplit('.')
                    .next()?
                    .as_bytes()
                    .first()?
                    .is_ascii_digit()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return None;
            }
            glib::filename_from_uri(&format!("file:///{suffix}"))
                .ok()?
                .0
        }
    };
    let path = path.to_str()?;
    (std::path::Path::new(path).is_absolute()
        && jterm_core::execution_journal::is_valid_jsh_cwd(path))
    .then(|| path.to_string())
}

/// Commands typed into a new shell on its behalf, one PTY line each.
///
/// Configuration retains its historical comma-separated syntax, but it is
/// parsed once at the application boundary. Session restore instead constructs
/// exactly one safely quoted command from a persisted argv. Downstream terminal
/// backends therefore never reinterpret a restored command's commas.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InitialCommands(Vec<String>);

impl InitialCommands {
    pub(crate) fn from_config(configured: Option<&str>) -> Self {
        const MAX_INITIAL_COMMANDS: usize = 128;
        let Some(configured) = configured.filter(|value| {
            value.len() <= jterm_core::review_input::MAX_REVIEW_INPUT_BYTES
                && !value.chars().any(char::is_control)
                && !jterm_core::review_input::contains_visual_spoofing(value)
        }) else {
            return Self::default();
        };
        let mut commands = Vec::new();
        for command in configured
            .split(", ")
            .map(str::trim)
            .filter(|command| !command.is_empty())
        {
            if commands.len() == MAX_INITIAL_COMMANDS
                || jterm_core::review_input::validate(command).is_err()
            {
                log::warn!(
                    "Skipping startup commands because the configuration exceeds the safe execution contract"
                );
                return Self::default();
            }
            commands.push(command.to_string());
        }
        Self(commands)
    }

    /// Quote a restored argv (e.g. `["ssh", "host"]`) into exactly one command
    /// for the configured interactive shell. Unsafe argvs and unknown shell
    /// grammars skip replay instead of risking changed argument boundaries.
    pub(crate) fn from_restored_argv(argv: Option<&[String]>, shell_argv: &[String]) -> Self {
        // Structured argv preserves boundaries, but it does not make an
        // arbitrary command trustworthy. Re-run the narrow persistence
        // classifier at the execution boundary so a modified snapshot cannot
        // turn `sh -c ...` (or any other local command) into startup code.
        let classified = argv.and_then(crate::process::match_restorable_command_bounded);
        let command = classified
            .as_deref()
            .and_then(|argv| crate::process::shell_quote_argv_for(argv, shell_argv))
            .filter(|command| {
                command.len() <= crate::process::MAX_RESTORABLE_QUOTED_COMMAND_BYTES_LOCAL
            });
        if argv.is_some() && command.is_none() {
            log::warn!(
                "Skipping session command replay because its argv is not a recognized restorable command, is unsafe, or the configured shell grammar is unsupported"
            );
        }
        Self(command.into_iter().collect())
    }

    pub(crate) fn as_slice(&self) -> &[String] {
        &self.0
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
fn spawn_shell(
    terminal: &Terminal,
    argv_owned: &[String],
    working_directory: Option<&str>,
    session_id: Option<&str>,
    launch_owner: Rc<launch_owner::LaunchOwner>,
    env_extra: Vec<(String, String)>,
    config: &RefCell<Config>,
    allow_home_fallback: bool,
    on_settled: Option<Box<dyn FnOnce()>>,
    on_resolved: Box<dyn FnOnce(Result<(), String>)>,
) {
    let Some(generation) = launch_owner.state.borrow_mut().begin() else {
        return;
    };
    // Keep the pane's jsh identity when it starts through the Bash bootstrap.
    let mut argv_vec: Vec<String> = argv_owned.to_vec();
    if let Some(sid) =
        session_id.filter(|sid| jterm_core::execution_journal::is_valid_jsh_session_id(sid))
    {
        let program = match argv_owned {
            [bash, mode, script, program, ..]
                if std::path::Path::new(bash)
                    .file_name()
                    .and_then(|name| name.to_str())
                    == Some("bash")
                    && mode == "-ic"
                    && script == jterm_core::vim9::VIM9_SHELL_EXEC =>
            {
                Some(program)
            }
            [program, ..] => Some(program),
            [] => None,
        };
        let is_jsh = program
            .and_then(|s| std::path::Path::new(s).file_name())
            .is_some_and(|name| name == "jsh");

        if is_jsh {
            argv_vec.push("--session".to_string());
            argv_vec.push(sid.to_string());
        }
    }
    // Extra `KEY=value` pairs overlaid on the frozen child environment. Empty
    // for ordinary shells; task terminals use it to pin validation children to
    // no-rc startup files. The pairs must reach both a native child (through
    // the frozen envv) and a flatpak-spawn host wrapper (through wrap_argv).
    let argv_vec = crate::agent_cli::inline_argv(&argv_vec);
    let vim_environment = if env_extra.is_empty() {
        crate::vim9_ide::shell_environment(argv_owned, &config.borrow())
    } else {
        Vec::new()
    };
    let env_extra_pairs: Vec<(&str, &str)> = vim_environment
        .iter()
        .chain(env_extra.iter())
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let home = std::env::var("HOME").ok();
    let requested_working_directory = working_directory.or(home.as_deref());
    // The terminal identity must reach both a native child and a shell launched
    // by `flatpak-spawn --host`; the latter needs it encoded in the wrapper argv,
    // which `wrap_argv` now builds from the same shared policy.
    let argv_vec = crate::host::wrap_argv(&argv_vec, requested_working_directory, &env_extra_pairs);
    let argv: Vec<&str> = argv_vec.iter().map(|s| s.as_str()).collect();

    // The child gets the complete environment frozen at launch (see
    // `capture_inherited_environment` in `app::run`), so variables written
    // after startup — CLI's `FORGE_*`, the input-method `GTK_*` rewrites —
    // never reach the shell. The owned launcher passes the frozen block
    // directly to execve; only the pre-freeze compatibility fallback inherits
    // the live parent environment.
    let child_identity = jterm_core::child_env::ChildEnv::from_identity();
    let (envv_owned, frozen) =
        match jterm_core::child_env::vte_envv_from_captured(&child_identity, &env_extra_pairs) {
            Ok(envv) => (envv, true),
            Err(err) => {
                match jterm_core::child_env::envp_from_captured(&child_identity, &env_extra_pairs) {
                    Ok(block) => {
                        // The frozen block exists but `vte_envv_from_captured`
                        // rejected it: some inherited name or value is not
                        // UTF-8, which the `&str`-based VTE envv cannot carry.
                        // Rebuild the same block from the frozen capture with
                        // those entries dropped (a non-UTF-8 name drops the
                        // whole entry). The complete block still excludes the
                        // live, mutated parent environment.
                        let envv: Vec<String> = block
                            .into_iter()
                            .filter_map(|entry| String::from_utf8(entry.into_bytes()).ok())
                            .collect();
                        log::warn!(
                            "non-UTF-8 entries scrubbed from the frozen launch environment: {err}"
                        );
                        (envv, true)
                    }
                    Err(err) => {
                        // Unreachable in the app (`app::run` captures before GTK
                        // starts); keep the pre-freeze identity-only behavior
                        // rather than failing the spawn.
                        log::warn!(
                            "no frozen launch environment; shell inherits the live one: {err}"
                        );
                        (
                            jterm_core::child_env::vte_envv(&child_identity, &env_extra_pairs),
                            false,
                        )
                    }
                }
            }
        };
    let mut envv_owned = crate::agent_cli::vte_environment(envv_owned);
    if !vim_environment.is_empty() {
        crate::terminal_vim::detach_parent(&mut envv_owned, &env_extra_pairs, |entry| {
            entry.as_bytes()
        });
    }
    let envv: Vec<&str> = envv_owned.iter().map(String::as_str).collect();
    let envv: &[&str] = &envv;
    let spawn_working_directory = if crate::host::is_flatpak() {
        None
    } else {
        requested_working_directory
    };
    let terminal_for_pid = terminal.clone();
    // Keep only the original executable, never arguments or environment. The
    // host/inline wrappers can otherwise hide which requested program failed.
    let program = argv_owned.first().cloned().unwrap_or_default();

    // If initial commands are provided, send them after the shell starts.

    let spawn = if allow_home_fallback {
        crate::gtk_spawn::spawn_with_home_fallback
    } else {
        crate::gtk_spawn::spawn
    };
    spawn(
        terminal,
        &argv,
        envv,
        !frozen,
        spawn_working_directory,
        move |result: std::io::Result<Arc<ChildLifecycle>>| {
            let result = result.map_err(|error| launch_error_with_program(&program, error));
            resolve_spawn(
                &terminal_for_pid,
                launch_owner,
                generation,
                result,
                on_settled,
                on_resolved,
            )
        },
    );
}

#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
fn launch_error_with_program(program: &str, error: std::io::Error) -> std::io::Error {
    let program = jterm_core::review_input::safe_inline_display(program, 512);
    let detail = jterm_core::review_input::safe_inline_display(&error.to_string(), 1024);
    let program = if program.is_empty() {
        "<empty executable>"
    } else {
        &program
    };
    std::io::Error::new(error.kind(), format!("{program}: {detail}"))
}

/// Real owned launch outcome. No callback can reopen or signal a retired PID.
#[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
fn resolve_spawn(
    terminal: &Terminal,
    owner: Rc<launch_owner::LaunchOwner>,
    generation: launch_state::Generation,
    result: std::io::Result<Arc<ChildLifecycle>>,
    on_settled: Option<Box<dyn FnOnce()>>,
    on_resolved: Box<dyn FnOnce(Result<(), String>)>,
) {
    log::debug!(
        "owned terminal launch: {:?}",
        result.as_ref().map(|child| child.pid())
    );
    let state = owner.state.clone();
    if crate::gtk_process::vte_closed(terminal) {
        state.borrow_mut().close();
    }
    if let Ok(child) = &result {
        owner.adopt_owned(generation, Arc::clone(child));
    }
    let accepted = state.borrow_mut().resolve(generation, result.is_ok());
    if let Ok(child) = &result {
        if accepted {
            owner.admit();
            if let Some(owned) = owner.child(generation) {
                set_terminal_child_lifecycle(terminal, owned);
            }
        } else {
            child.terminate(TERMINAL_ESCALATION);
        }
    }
    if let Some(settled) = on_settled {
        settled();
    }
    if crate::gtk_process::vte_closed(terminal) {
        state.borrow_mut().close();
    }
    if !accepted {
        return;
    }
    if let Err(error) = result {
        if !state.borrow().failed_generation(generation) {
            return;
        }
        let detail = jterm_core::review_input::safe_inline_display(&error.to_string(), 2048);
        let message = format!("Could not launch terminal: {detail}");
        log::error!("{message}");
        let diagnostic = format!("\r\nforge: {message}\r\n");
        on_resolved(Err(message));
        if state.borrow().failed_generation(generation) {
            terminal.feed(diagnostic.as_bytes());
        }
        return;
    }
    if !state.borrow().running_generation(generation) {
        return;
    }
    on_resolved(Ok(()));
    if state.borrow().pending_count() != 0 {
        if let Some(child) = owner.child(generation) {
            crate::gtk_process::schedule_initial_commands(terminal, child, move || {
                state.borrow_mut().take_commands(generation)
            });
        }
    }
}

pub(crate) fn open_uri(uri: &str) {
    if !jterm_core::link::is_openable_url(uri) {
        log::warn!("Refused to open an unsafe or unsupported terminal hyperlink");
        return;
    }
    if let Err(err) = gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>) {
        log::warn!(
            "Failed to open URI {}: {err}",
            jterm_core::review_input::safe_inline_display(uri, 2 * 1024)
        );
    }
}

fn rename_entry(label: &Label, private: bool) -> Entry {
    let entry = Entry::new();
    // The notebook holds the real title even while the visible tab is
    // private. Never copy that title into an editable, selectable field.
    if !private {
        entry.set_text(&label.text());
    }
    entry.set_activates_default(true);
    entry
}

pub(crate) fn show_rename_dialog_with_strip(
    window: &adw::ApplicationWindow,
    label: &Label,
    strip_label: &Label,
    custom_title: Rc<Cell<bool>>,
    private_title: Rc<Cell<bool>>,
) {
    let dialog = adw::AlertDialog::new(Some("Rename tab"), None);
    crate::ui::reference_shell::style_workspace_dialog(&dialog);
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("rename", "Rename");
    dialog.set_default_response(Some("rename"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);

    let entry = rename_entry(label, private_title.get());
    dialog.set_extra_child(Some(&entry));

    let label_clone = label.clone();
    let strip_label_clone = strip_label.clone();
    let custom_title_clone = custom_title.clone();
    let private_title_clone = private_title.clone();
    let value = entry.clone();
    dialog.connect_response(None, move |_dialog, response| {
        if response == "rename" {
            let text = value.text();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let title = jterm_core::review_input::safe_inline_display(trimmed, 512);
                custom_title_clone.set(true);
                label_clone.set_text(&title);
                if !private_title_clone.get() {
                    // Accepting an unchanged automatic title still makes it
                    // manual. Both the strip and its mirror must drop status.
                    if strip_label_clone.text() == title {
                        strip_label_clone.notify("label");
                    } else {
                        strip_label_clone.set_text(&title);
                    }
                }
            }
        }
    });

    dialog.present(Some(window));
}

pub(crate) fn default_tab_title(tab_index_1based: u32, working_directory: Option<&str>) -> String {
    let mut resolved_dir = working_directory
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());

    // If no directory is known (e.g. first launch), default to HOME so the tab has a meaningful title.
    if resolved_dir.is_none() {
        resolved_dir = std::env::var("HOME").ok();
    }

    let Some(dir) = resolved_dir.as_deref() else {
        return format!("Terminal {tab_index_1based}");
    };

    // Normalize trailing slashes.
    let mut normalized = dir.trim_end_matches('/');
    if normalized.is_empty() {
        normalized = "/";
    }

    // Shorten $HOME to ~.
    let home = std::env::var("HOME").ok();
    let display_dir = if let Some(home) = home.as_deref() {
        if normalized == home {
            "~".to_string()
        } else if let Some(rest) = normalized.strip_prefix(home) {
            if rest.starts_with('/') {
                format!("~{rest}")
            } else {
                normalized.to_string()
            }
        } else {
            normalized.to_string()
        }
    } else {
        normalized.to_string()
    };
    let display_dir = jterm_core::review_input::safe_inline_display(&display_dir, 4 * 1024);

    if display_dir == "/" || display_dir == "~" {
        return display_dir;
    }

    // Fish-like prompt_pwd: abbreviate intermediate components, keep the last component.
    // Example: /usr/local/bin -> /u/l/bin, ~/projects/rust-project/jwm -> ~/p/r/jwm
    fn shorten_component(component: &str) -> String {
        if component.is_empty() {
            return String::new();
        }
        if component == "." || component == ".." {
            return component.to_string();
        }

        let mut chars = component.chars();
        let first = chars.next().unwrap();
        if first == '.' {
            // Better readability for dot-dirs: ".config" -> ".c".
            if let Some(second) = chars.next() {
                let mut out = String::new();
                out.push(first);
                out.push(second);
                out
            } else {
                ".".to_string()
            }
        } else {
            first.to_string()
        }
    }

    let (prefix, rest) = if let Some(r) = display_dir.strip_prefix("~/") {
        ("~/", r)
    } else if let Some(r) = display_dir.strip_prefix('/') {
        ("/", r)
    } else {
        ("", display_dir.as_str())
    };

    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 1 {
        return jterm_core::review_input::safe_inline_display(&format!("{prefix}{rest}"), 512);
    }

    let mut out_parts: Vec<String> = Vec::with_capacity(parts.len());
    for (i, part) in parts.iter().enumerate() {
        if i + 1 == parts.len() {
            out_parts.push((*part).to_string());
        } else {
            out_parts.push(shorten_component(part));
        }
    }

    jterm_core::review_input::safe_inline_display(&format!("{prefix}{}", out_parts.join("/")), 512)
}

/// Pick the link a Ctrl+click or "Open Link" acts on from what VTE reports at
/// a cell: an OSC 8 hyperlink target first, then the URL regex match. The
/// target is what the hover tooltip shows, and a label that is itself a URL
/// (one an agent hard-wrapped, or one that differs from its target) must not
/// open something else than the tooltip promised. Each is kept only when the
/// system opener may have it (http/https, [`jterm_core::link::is_openable_url`]),
/// so a refused target still lets a regex hit through, and Unified's own
/// zone-marker hyperlinks or a `file:`/`javascript:` target are never claimed.
pub(crate) fn openable_link(
    hyperlink: Option<String>,
    regex_match: impl FnOnce() -> Option<String>,
) -> Option<String> {
    hyperlink
        .filter(|uri| jterm_core::link::is_openable_url(uri))
        .or_else(|| regex_match().filter(|uri| jterm_core::link::is_openable_url(uri)))
}

/// The openable link under (`x`, `y`) in `terminal`, if any.
///
/// claude renders markdown links as OSC 8 with a label that is not a URL
/// ("Security guide"). VTE underlines it and shows the hand cursor, but
/// `check_match_at` only knows the URL regex, so those links could never be
/// opened; `check_hyperlink_at` is the OSC 8 half.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn openable_link_at(terminal: &Terminal, x: f64, y: f64) -> Option<String> {
    openable_link(
        terminal.check_hyperlink_at(x, y).map(|uri| uri.to_string()),
        || crate::vte_reference::web_match(terminal, x, y),
    )
}

/// Show an OSC 8 hyperlink's real target as the terminal's tooltip while the
/// pointer is over it: its label can say anything, including another URL.
/// Only targets the opener would accept are shown, so Unified's zone markers
/// and refused schemes stay silent.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn install_hyperlink_hover_tooltip(terminal: &Terminal) {
    terminal.connect_hyperlink_hover_uri_notify(|terminal| {
        let target = terminal
            .hyperlink_hover_uri()
            .map(|uri| uri.to_string())
            .filter(|uri| jterm_core::link::is_openable_url(uri));
        match target {
            Some(uri) => {
                let shown = jterm_core::review_input::safe_inline_display(&uri, 512);
                terminal.set_tooltip_text(Some(&format!("{shown}\nCtrl+click to open")));
            }
            None => terminal.set_tooltip_text(None),
        }
    });
}

#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn setup_terminal_click_handler(terminal: &Terminal) {
    install_hyperlink_hover_tooltip(terminal);
    crate::vte_reference::install_hover(terminal);
    let weak = terminal.downgrade();
    crate::link_gesture::install(
        terminal,
        move |x, y| openable_link_at(&weak.upgrade()?, x, y),
        |uri| open_uri(&uri),
    );
}

/// Find the first Terminal in a widget tree (depth-first). Traverses children
/// generically so the live VTE buried under ScrolledWindow → Viewport →
/// block_list → active_holder is reachable.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn find_first_terminal(widget: &gtk4::Widget) -> Option<Terminal> {
    if let Ok(term) = widget.clone().downcast::<Terminal>() {
        return Some(term);
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(term) = find_first_terminal(&c) {
            return Some(term);
        }
        child = c.next_sibling();
    }
    None
}

/// Find the focused Terminal in a widget tree.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn find_focused_terminal(widget: &gtk4::Widget) -> Option<Terminal> {
    if let Ok(term) = widget.clone().downcast::<Terminal>() {
        if term.has_focus() {
            return Some(term);
        }
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(term) = find_focused_terminal(&c) {
            return Some(term);
        }
        child = c.next_sibling();
    }
    None
}

/// Collect all terminals in a widget tree.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn collect_terminals(widget: &gtk4::Widget, out: &mut Vec<Terminal>) {
    if let Ok(term) = widget.clone().downcast::<Terminal>() {
        out.push(term);
        return;
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        collect_terminals(&c, out);
        child = c.next_sibling();
    }
}

/// Walk the Paned tree and reattach a terminal to the first None child slot found.
pub(crate) fn reattach_terminal_to_tree(
    widget: &gtk4::Widget,
    child_to_reattach: &gtk4::Widget,
) -> bool {
    if let Ok(paned) = widget.clone().downcast::<Paned>() {
        if paned.start_child().is_none() {
            paned.set_start_child(Some(child_to_reattach));
            return true;
        }
        if paned.end_child().is_none() {
            paned.set_end_child(Some(child_to_reattach));
            return true;
        }
        if let Some(start) = paned.start_child() {
            if reattach_terminal_to_tree(&start, child_to_reattach) {
                return true;
            }
        }
        if let Some(end) = paned.end_child() {
            if reattach_terminal_to_tree(&end, child_to_reattach) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a GTK display"]
    fn private_rename_does_not_copy_the_notebook_title() {
        use gtk4::prelude::*;
        gtk4::init().expect("GTK display");
        let label = gtk4::Label::new(Some("JVide [+] · 结算.py"));
        let entry = super::rename_entry(&label, true);
        assert!(entry.text().is_empty());
        entry.set_text("Alias");
        assert_eq!(label.text(), "JVide [+] · 结算.py");
        assert_eq!(super::rename_entry(&label, false).text(), label.text());
    }

    #[test]
    fn launch_failure_names_the_requested_executable_and_preserves_its_cause() {
        let error = super::launch_error_with_program(
            "/forge-test/nonexistent-executable",
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "PTY executable does not exist or is not executable",
            ),
        );
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(error.to_string(), "/forge-test/nonexistent-executable: PTY executable does not exist or is not executable");
    }

    #[test]
    fn launch_failure_executable_is_bounded_single_line_and_spoof_safe() {
        let error = super::launch_error_with_program(
            &format!("/tmp/bad\n\u{1b}\u{202e}{}", "界".repeat(1000)),
            std::io::Error::other(format!("cause\r\u{1b}{}", "x".repeat(2000))),
        );
        let message = error.to_string();
        assert!(message.starts_with("/tmp/bad"));
        assert!(message.contains(": cause"));
        assert!(message.len() <= 512 + 2 + 1024);
        assert!(!message.chars().any(char::is_control));
        assert!(!jterm_core::review_input::contains_visual_spoofing(
            &message
        ));
        let empty = super::launch_error_with_program("", std::io::Error::other("missing"));
        assert_eq!(empty.to_string(), "<empty executable>: missing");
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn explicit_focus_return_respects_reopened_search() {
        use gtk4::prelude::*;
        use std::time::{Duration, Instant};
        gtk4::init().unwrap();
        let terminal = vte4::Terminal::new();
        let search = gtk4::SearchEntry::new();
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&terminal);
        root.append(&search);
        let window = gtk4::Window::builder().child(&root).build();
        window.present();
        let context = gtk4::glib::MainContext::default();
        let until = Instant::now() + Duration::from_millis(100);
        while Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(terminal.is_mapped());
        for transient_owner in [false, true] {
            // This is the production entry point used when closing Find.
            super::focus_terminal(&terminal);
            assert!(terminal.has_focus());
            assert!(search.grab_focus());
            if transient_owner {
                GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
            }
            while context.iteration(false) {}
            assert!(!terminal.has_focus(), "newer search ownership wins at idle");
            if !transient_owner {
                let owner = GtkWindowExt::focus(&window).unwrap();
                assert!(
                    owner == *search.upcast_ref::<gtk4::Widget>() || owner.is_ancestor(&search)
                );
            }
        }
        // A temporary absence of focus without a newer owner still repairs.
        super::focus_terminal(&terminal);
        GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        while context.iteration(false) {}
        assert!(terminal.has_focus());
        // Pending repair does not keep a removed terminal alive.
        super::focus_terminal(&terminal);
        let weak = terminal.downgrade();
        let weak_window = window.downgrade();
        // Release GTK's window focus ownership before testing the pending
        // callback's lifetime. Do not drain idle until after these assertions.
        GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        assert!(GtkWindowExt::focus(&window).is_none());
        root.remove(&terminal);
        window.destroy();
        drop(terminal);
        drop(window);
        assert!(weak.upgrade().is_none());
        assert!(weak_window.upgrade().is_none());
        while context.iteration(false) {}
    }

    use super::InitialCommands;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn configured_commands_are_split_only_at_the_boundary() {
        let commands = InitialCommands::from_config(Some("cd /tmp, printf ready"));
        assert_eq!(
            commands.as_slice(),
            strings(&["cd /tmp", "printf ready"]).as_slice()
        );
        assert!(InitialCommands::from_config(None).as_slice().is_empty());
    }

    #[test]
    fn configured_commands_fail_closed_on_hidden_oversized_or_excessive_input() {
        assert!(InitialCommands::from_config(Some("echo safe\u{202e}fake"))
            .as_slice()
            .is_empty());
        assert!(InitialCommands::from_config(Some("echo one\necho two"))
            .as_slice()
            .is_empty());
        let oversized = "x".repeat(jterm_core::review_input::MAX_REVIEW_INPUT_BYTES + 1);
        assert!(InitialCommands::from_config(Some(&oversized))
            .as_slice()
            .is_empty());
        let excessive = std::iter::repeat_n("true", 129)
            .collect::<Vec<_>>()
            .join(", ");
        assert!(InitialCommands::from_config(Some(&excessive))
            .as_slice()
            .is_empty());
    }

    #[test]
    fn terminal_links_are_bounded_unambiguous_http_urls() {
        use jterm_core::link::{is_openable_url, MAX_OPENABLE_URL_BYTES};

        assert!(is_openable_url("https://example.com/a?q=1"));
        assert!(is_openable_url("HTTP://example.com"));
        assert!(!is_openable_url("file:///etc/passwd"));
        assert!(!is_openable_url("custom://run-command"));
        assert!(!is_openable_url("https:///missing-host"));
        assert!(!is_openable_url("https://safe.example/\u{202e}fake"));
        // Userinfo would hand the system opener a credential the user never
        // typed; the shared policy refuses it outright.
        assert!(!is_openable_url("https://user:token@example.com/"));
        assert!(!is_openable_url(&format!(
            "https://example.com/{}",
            "x".repeat(MAX_OPENABLE_URL_BYTES)
        )));
    }

    #[test]
    fn restored_argv_is_always_one_command_even_when_arguments_contain_commas() {
        let argv = strings(&["ssh", "host", "printf '%s, %s' one two"]);
        let commands = InitialCommands::from_restored_argv(Some(&argv), &strings(&["bash"]));
        assert_eq!(commands.as_slice().len(), 1);
        assert_eq!(
            commands.as_slice()[0],
            "'ssh' 'host' 'printf '\"'\"'%s, %s'\"'\"' one two'"
        );
    }

    #[test]
    fn unsafe_restored_argv_is_not_replayed() {
        let argv = strings(&["ssh", "host", "echo first\necho second"]);
        assert!(
            InitialCommands::from_restored_argv(Some(&argv), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );
        // Unknown shell grammars are not guessed either.
        let plain = strings(&["ssh", "host"]);
        assert!(InitialCommands::from_restored_argv(
            Some(&plain),
            &strings(&["/opt/exotic-shell"])
        )
        .as_slice()
        .is_empty());

        // An attacker-controlled snapshot must not gain arbitrary local code
        // execution merely because it preserved argv boundaries.
        let arbitrary = strings(&["sh", "-c", "touch /tmp/from-snapshot"]);
        assert!(
            InitialCommands::from_restored_argv(Some(&arbitrary), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );

        let too_many = (0..=crate::process::MAX_RESTORABLE_ARG_COUNT_LOCAL)
            .map(|index| {
                if index == 0 {
                    "ssh".to_string()
                } else {
                    format!("arg-{index}")
                }
            })
            .collect::<Vec<_>>();
        assert!(
            InitialCommands::from_restored_argv(Some(&too_many), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );

        let oversized_field = strings(&[
            "ssh",
            &"x".repeat(crate::process::MAX_RESTORABLE_ARG_BYTES_LOCAL + 1),
        ]);
        assert!(
            InitialCommands::from_restored_argv(Some(&oversized_field), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );

        let chunk = "x".repeat(crate::process::MAX_RESTORABLE_ARG_BYTES_LOCAL);
        let oversized_total = vec![
            "ssh".to_string(),
            chunk.clone(),
            chunk.clone(),
            chunk.clone(),
            chunk,
        ];
        assert!(
            InitialCommands::from_restored_argv(Some(&oversized_total), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );

        // POSIX quoting expands every embedded apostrophe to several bytes.
        // Bound the actual PTY line as well as the structured representation.
        let quote_heavy = vec![
            "ssh".to_string(),
            "'".repeat(crate::process::MAX_RESTORABLE_ARG_BYTES_LOCAL),
            "'".repeat(crate::process::MAX_RESTORABLE_ARG_BYTES_LOCAL),
            "'".repeat(crate::process::MAX_RESTORABLE_ARG_BYTES_LOCAL),
        ];
        assert!(crate::process::restorable_argv_within_local_limits(
            &quote_heavy
        ));
        assert!(
            InitialCommands::from_restored_argv(Some(&quote_heavy), &strings(&["bash"]))
                .as_slice()
                .is_empty()
        );
    }

    #[test]
    fn restored_argv_uses_powershell_call_syntax() {
        let argv = strings(&["ssh", "host", "printf 'safe'; one argument"]);
        let commands =
            InitialCommands::from_restored_argv(Some(&argv), &strings(&["/usr/bin/pwsh"]));
        assert_eq!(
            commands.as_slice(),
            strings(&["& 'ssh' 'host' 'printf ''safe''; one argument'"]).as_slice()
        );
    }

    #[test]
    fn a_link_is_opened_only_when_the_opener_may_have_it() {
        let some = |uri: &str| Some(uri.to_string());
        // The OSC 8 target wins — it is what the hover tooltip shows — and
        // the regex half is not even asked. A hard-wrapped label URL matches
        // the regex only up to the row end.
        assert_eq!(
            super::openable_link(
                some("https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md"),
                || panic!("not needed")
            ),
            some("https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md")
        );
        // Plain text URL, no OSC 8.
        assert_eq!(
            super::openable_link(None, || some("https://a.example/x")),
            some("https://a.example/x")
        );
        // A refused OSC 8 target still lets a regex hit through.
        assert_eq!(
            super::openable_link(some("file:///etc/passwd"), || some("https://b.example/")),
            some("https://b.example/")
        );
        for refused in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "file://otherhost/etc/passwd",
            "https:///no-host",
            // Unified's zone markers are hyperlinks too.
            "block://0123456789abcdef/prompt",
        ] {
            assert_eq!(
                super::openable_link(some(refused), || None),
                None,
                "{refused}"
            );
            assert_eq!(
                super::openable_link(None, || some(refused)),
                None,
                "{refused}"
            );
        }
    }

    /// A rejected exec has no child-exited signal. Its separate failure
    /// notification must end both kinds of task session and release the pin.
    #[test]
    #[ignore = "requires a GTK display"]
    fn a_failed_vte_spawn_retires_task_sessions_without_an_exit_code() {
        use crate::agent_task::{
            AgentProvider, NewTask, TaskManager, TaskStatus, TaskValidationStatus,
        };
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        gtk4::init().expect("GTK display");
        let context = gtk4::glib::MainContext::default();
        let _guard = context.acquire().expect("own GTK main context");
        for validation in [false, true] {
            let mut manager = TaskManager::new();
            let task_id = manager
                .create(NewTask {
                    title: "failed exec".into(),
                    provider: AgentProvider::Codex,
                    repo_root: "/repo".into(),
                    worktree_path: "/tasks/failed-exec".into(),
                    branch: "app/failed-exec".into(),
                    base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
                    source_context: None,
                })
                .unwrap();
            if validation {
                manager
                    .update_status(task_id, TaskStatus::ReadyForReview, None)
                    .unwrap();
                manager
                    .bind_validation_session(task_id, "failed-launch".into())
                    .unwrap();
            } else {
                manager
                    .bind_terminal_session(task_id, "failed-launch".into())
                    .unwrap();
            }
            let manager = Rc::new(RefCell::new(manager));
            let resolved = Rc::new(Cell::new(false));
            let release_pin = resolved.clone();
            let view = super::VteTerminalView::new(
                Rc::new(RefCell::new(crate::config::Config::safe_defaults())),
                &["/forge-test/nonexistent-executable".into()],
                Some("/tmp"),
                None,
                &[],
                Vec::new(),
                Some(Box::new(move || release_pin.set(true))),
            );
            let failure = Rc::new(RefCell::new(None));
            let failure_callback = failure.clone();
            let manager_callback = manager.clone();
            view.connect_launch_failed(move |message| {
                *failure_callback.borrow_mut() = Some(message.to_string());
                manager_callback
                    .borrow_mut()
                    .handle_terminal_session_exit("failed-launch", None);
            });
            let exits = Rc::new(Cell::new(0));
            let exits_callback = exits.clone();
            view.connect_exited(move |_| exits_callback.set(exits_callback.get() + 1));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while failure.borrow().is_none() && std::time::Instant::now() < deadline {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(
                resolved.get(),
                "spawn resolution must release the validation pin"
            );
            assert!(
                failure
                    .borrow()
                    .as_ref()
                    .is_some_and(|message| message.contains("nonexistent-executable")),
                "a failed exec must report its cause instead of leaving a task running"
            );
            assert_eq!(
                exits.get(),
                0,
                "failed exec has no authoritative child exit"
            );
            let mut manager = manager.borrow_mut();
            // Closing the diagnostic pane cannot rewrite the recorded failure.
            manager.handle_terminal_session_closed("failed-launch");
            let task = manager.get(task_id).unwrap();
            if validation {
                assert_eq!(task.validation.status, TaskValidationStatus::Inconclusive);
                assert_eq!(task.validation.exit_code, None);
                assert_eq!(manager.next_validation_attempt(task_id).unwrap(), 2);
            } else {
                assert_eq!(task.status, TaskStatus::Failed);
                assert_eq!(task.exit_code, None);
                assert!(manager.terminal_retry_session_id(task_id).is_ok());
            }
        }
    }

    /// Needs a display: runs from `make test-display`.
    #[test]
    #[ignore = "requires a GTK display"]
    fn an_osc8_label_opens_its_target_on_a_real_vte() {
        use gtk4::prelude::*;
        use vte4::TerminalExt;

        gtk4::init().expect("GTK display");
        let config = crate::config::Config::safe_defaults();
        let terminal = super::create_terminal(&config);
        let window = gtk4::Window::builder()
            .default_width(640)
            .default_height(240)
            .child(&terminal)
            .build();
        window.present();
        let settle = || {
            let context = gtk4::glib::MainContext::default();
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_millis(250) {
                while context.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        settle();
        terminal.feed(
            b"\x1b]8;id=zaxmda;https://code.claude.com/docs/en/security\x07Security guide\x1b]8;;\x07\r\n\
              \x1b]8;;file:///etc/passwd\x07local file\x1b]8;;\x07\r\n\
              \x1b]8;;https://target.example/full\x07https://label.example/x\x1b]8;;\x07\r\n",
        );
        settle();

        let cell_w = terminal.char_width() as f64;
        let cell_h = terminal.char_height() as f64;
        assert!(cell_w > 0.0 && cell_h > 0.0, "the terminal is laid out");
        // VTE's CSS padding offsets the grid, so probe every half cell of
        // each row rather than guess it.
        let links_on_row = |row: f64| {
            let mut found = Vec::new();
            let mut y = row * cell_h;
            while y < (row + 1.0) * cell_h + 16.0 {
                let mut x = 0.0;
                while x < cell_w * 20.0 {
                    if let Some(uri) = super::openable_link_at(&terminal, x, y) {
                        found.push(uri);
                    }
                    x += cell_w / 2.0;
                }
                y += cell_h / 2.0;
            }
            found
        };
        let first = links_on_row(0.0);
        assert!(
            first
                .iter()
                .any(|uri| uri == "https://code.claude.com/docs/en/security"),
            "the OSC 8 label is openable: {first:?}"
        );
        assert!(
            links_on_row(1.0)
                .iter()
                .all(|uri| uri.starts_with("https://")),
            "a file: target is never offered"
        );
        // A label that is itself a URL opens the target the tooltip shows.
        let labelled = links_on_row(2.0);
        assert!(
            labelled
                .iter()
                .any(|uri| uri == "https://target.example/full"),
            "{labelled:?}"
        );
        assert!(
            labelled.iter().all(|uri| uri != "https://label.example/x"),
            "{labelled:?}"
        );
        window.close();
    }
}

#[cfg(test)]
mod local_cwd_authority_tests {
    use super::local_osc7_working_directory;

    #[test]
    fn remote_osc7_paths_never_become_local_working_directories() {
        for uri in [
            "file://remote.invalid/tmp",
            "file://remote.invalid/",
            "sftp://remote.invalid/tmp",
        ] {
            assert_eq!(local_osc7_working_directory(uri), None, "{uri}");
        }
    }

    #[test]
    fn local_osc7_authorities_preserve_exact_valid_paths() {
        for uri in [
            "file:///tmp/My%20Files".to_string(),
            "file://LOCALHOST/tmp/My%20Files".to_string(),
            format!("file://{}/tmp/My%20Files", gtk4::glib::host_name()),
        ] {
            assert_eq!(
                local_osc7_working_directory(&uri).as_deref(),
                Some("/tmp/My Files")
            );
        }
    }

    #[test]
    fn local_osc7_keeps_digit_leading_hostnames_local_without_accepting_lookalikes() {
        let decode = |uri| super::local_osc7_for_host(uri, "7shell");
        assert_eq!(
            decode("file://7SHELL/tmp/a%20%E7%95%8C").as_deref(),
            Some("/tmp/a 界")
        );
        for uri in [
            "file://7shell.invalid/tmp",
            "file://user@7shell/tmp",
            "file://7shell:22/tmp",
            "file://7shell@other/tmp",
            "file://7shell/tmp/a%00b",
            "file://7shell/tmp/%2",
            "file://7shell/tmp/\0",
            "file://7shell/tmp/%0a",
            "sftp://7shell/tmp",
        ] {
            assert_eq!(decode(uri), None, "{uri:?}");
        }
    }

    #[test]
    fn local_osc7_rejects_queries_and_fragments_but_preserves_encoded_filenames() {
        for host in ["", "shell", "env.7shell"] {
            let decode = |suffix: &str| {
                super::local_osc7_for_host(&format!("file://{host}/tmp/a{suffix}"), host)
            };
            assert_eq!(decode("?b"), None, "query for {host:?}");
            assert_eq!(decode("#c"), None, "fragment for {host:?}");
            assert_eq!(decode("%3Fb%23c").as_deref(), Some("/tmp/a?b#c"));
        }
    }

    #[test]
    fn unsafe_osc7_paths_cannot_start_a_local_shell() {
        for uri in [
            "file:///tmp/a%0Ab".to_string(),
            "file:///tmp/a%E2%80%AEb".to_string(),
            "file:///tmp/%FF".to_string(),
            "file:///tmp/%00".to_string(),
            "file:///tmp/%2".to_string(),
            format!("file:///{}", "a".repeat(4097)),
            format!("file:///{}", "%61".repeat(16384)),
        ] {
            assert_eq!(local_osc7_working_directory(&uri), None);
        }
    }
}
