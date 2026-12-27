"""Private WebKitGTK window for one explicitly opened Codex HTML file.

Embedded in the host binary and run with isolated Python. No terminal bridge,
HTTP listener, saved browser profile or access to the user's browsing session.
"""
import os
from pathlib import Path
import stat
import sys
from urllib.parse import quote, unquote, urlsplit

ORIGIN = "preview://local/"
FORMATS = {
    ".html": "text/html", ".htm": "text/html", ".xhtml": "application/xhtml+xml",
    ".css": "text/css", ".js": "text/javascript", ".mjs": "text/javascript",
    ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml",
    ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".png": "image/png",
    ".gif": "image/gif", ".webp": "image/webp", ".avif": "image/avif",
    ".ico": "image/x-icon", ".woff2": "font/woff2", ".woff": "font/woff",
    ".ttf": "font/ttf", ".otf": "font/otf", ".mp4": "video/mp4", ".webm": "video/webm",
    ".mp3": "audio/mpeg", ".ogg": "audio/ogg", ".wav": "audio/wav",
    ".glb": "model/gltf-binary", ".gltf": "model/gltf+json", ".bin": "application/octet-stream",
}
POLICY = (
    "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; "
    "img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; "
    "connect-src 'self'; worker-src 'self' blob:; base-uri 'self'; form-action 'none'"
)


def local_asset(uri, entry=None):
    if not uri.startswith(ORIGIN):
        raise ValueError("outside preview")
    name = unquote(urlsplit(uri).path[1:], errors="strict")
    if name != entry and (
        any(not part or part.startswith(".") for part in name.split("/")) or "\\" in name
    ):
        raise ValueError("invalid asset path")
    path = Path(name)
    return path, FORMATS[path.suffix.lower()]


def read_asset(root, relative):
    # Walk from the selected directory by descriptor. Never follow a page's
    # symlink out of the preview tree or block on a named pipe.
    flags = os.O_RDONLY | os.O_NOFOLLOW
    directory = os.open(root, flags | os.O_DIRECTORY)
    try:
        for part in relative.parts[:-1]:
            child = os.open(part, flags | os.O_DIRECTORY, dir_fd=directory)
            os.close(directory)
            directory = child
        fd = os.open(relative.name, flags | os.O_NONBLOCK, dir_fd=directory)
    finally:
        os.close(directory)
    with os.fdopen(fd, "rb") as stream:
        limit = 64 * 1024 * 1024
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("invalid resource")
        data = stream.read(info.st_size + 1)
        if len(data) != info.st_size:
            raise ValueError("resource changed during read")
        return data


# Use an isolated WebKit world. Only the current document's position crosses
# the reload, never a page script, a DOM reference or a persisted preference.
WORLD = "codex-local-reading-position"
CAPTURE = """
(() => {
    const position = {x: scrollX, y: scrollY};
    if (scrollY > 0) {
        const stack = document.elementsFromPoint(innerWidth / 2, innerHeight / 4);
        for (const element of stack) {
            if (!element.id || element.id.length > 512 ||
                element === document.body || element === document.documentElement ||
                /^(sticky|fixed)$/.test(getComputedStyle(element).position)) continue;
            if (document.getElementById(element.id) !== element) continue;
            position.id = element.id;
            position.top = element.getBoundingClientRect().top;
            break;
        }
    }
    return JSON.stringify(position);
})()
"""
RESTORE = """
const saved = JSON.parse(position);
const anchor = saved.id && document.getElementById(saved.id);
let top = saved.y;
if (anchor && anchor.getClientRects().length &&
    !/^(sticky|fixed)$/.test(getComputedStyle(anchor).position)) {
    top = scrollY + anchor.getBoundingClientRect().top - saved.top;
}
scrollTo({left: saved.x, top, behavior: "instant"});
"""


class LiveReload:
    """Monitor only assets the local reader successfully served for this page."""

    LIMIT = 128

    def __init__(self, root, reload_page, warn, gio, glib):
        self.root = root
        self.reload_page = reload_page
        self.warn = warn
        self.gio = gio
        self.glib = glib
        self.enabled = False
        self.page = None
        self.loading = False
        self.loaded = False
        self.deferred = False
        self.previous = set()
        self.files = set()
        self.overflow = False
        self.monitors = {}
        self.pending = None

    def reset(self, page=None):
        self.stop()
        # A missing HTML file cannot request any subresources. Preserve the
        # last successful load's bounded names across failed or interrupted
        # reloads, so CSS/JS restored after the HTML can still be re-watched.
        page = page.partition("#")[0] if page else None
        if not page or page != self.page:
            self.previous = set()
        elif self.loaded or not self.previous:
            # If even the first load was interrupted, its successful reads
            # are still eligible. Missing paths alone cannot enter this set.
            self.previous = self.files
        self.loaded = False
        self.loading = bool(page)
        self.page = page
        self.files = set()
        self.overflow = False

    def stop(self):
        self.deferred = False
        if self.pending is not None:
            self.glib.source_remove(self.pending)
            self.pending = None
        monitors, self.monitors = self.monitors, {}
        for monitor in monitors.values():
            monitor.cancel()

    def enable(self, active):
        self.enabled = active
        if active:
            for relative in self.files:
                self.watch(relative)
            if self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
        else:
            self.stop()

    def read(self, relative):
        try:
            data = read_asset(self.root, relative)
        except FileNotFoundError:
            # A page cannot start monitoring arbitrary missing paths. Only a
            # previously served file requested again can keep a watch slot.
            if relative in self.previous:
                self.served(relative)
                if relative in self.monitors:
                    self.warn("Waiting for a local file to return")
            raise
        self.served(relative)
        return data

    def served(self, relative):
        if relative in self.files:
            return
        if len(self.files) >= self.LIMIT:
            if self.enabled and not self.overflow:
                self.warn("Live preview limit reached — use Reload for other files")
            self.overflow = True
            return
        self.files.add(relative)
        if self.enabled:
            self.watch(relative)

    def watch(self, relative):
        if relative in self.monitors:
            return
        try:
            file = self.gio.File.new_for_path(str(self.root / relative))
            monitor = file.monitor_file(self.gio.FileMonitorFlags.NONE, None)
        except self.glib.Error:
            self.warn("Live preview unavailable for some files — use Reload")
            return
        self.monitors[relative] = monitor
        monitor.connect("changed", self.changed, relative)

    def changed(self, monitor, _file, _other, event, relative):
        if self.monitors.get(relative) is not monitor:
            return
        events = self.gio.FileMonitorEvent
        if event == events.DELETED:
            # Leave the current content in place until the replacement arrives.
            self.warn("Waiting for a local file to return")
            return
        if event not in (events.CHANGED, events.CHANGES_DONE_HINT, events.CREATED):
            return
        if self.loading:
            # Even saves spaced beyond the debounce interval must not abort
            # a partially rendered page or overwrite its reading position.
            self.deferred = True
            return
        self.schedule()

    def finished(self, status):
        self.loading = False
        self.loaded = status == 200
        if self.deferred:
            self.deferred = False
            self.schedule()

    def schedule(self):
        # Editors may replace a file atomically or save several assets together.
        if self.pending is not None:
            self.glib.source_remove(self.pending)
        self.pending = self.glib.timeout_add(300, self.flush)

    def flush(self):
        self.pending = None
        self.reload_page()
        return False


class PageFind:
    """Keep the query in native controls, scoped to one local document."""

    LIMIT = 1000
    MAX_QUERY_CHARS = 1024

    def __init__(self, view, add_button, gtk, flags):
        self.view = view
        self.finder = view.get_find_controller()
        self.flags = flags
        self.revision = 0
        self.counting = None
        self.available = True
        self.recount_pending = self.pending_edit = self.composing = False
        self.active = self.last_query = ""
        self.bar = gtk.SearchBar(show_close_button=True)
        row = gtk.Box(spacing=6)
        self.bar.add(row)
        # Keep one extra character so GTK cannot turn an overlong paste into
        # a valid search for just its prefix.
        self.entry = gtk.SearchEntry(placeholder_text="Find in page", max_length=self.MAX_QUERY_CHARS + 1)
        self.entry.get_accessible().set_name("Find in page")
        self.bar.connect_entry(self.entry)
        row.add(self.entry)
        self.case = gtk.ToggleButton(label="Aa", focus_on_click=False)
        self.case.set_tooltip_text("Match case")
        self.case.get_accessible().set_name("Match case")
        self.case.connect("toggled", self.case_changed)
        row.add(self.case)
        self.matches = gtk.Label(width_chars=14)
        row.add(self.matches)
        add_button("go-up-symbolic", "Previous match (Shift+F3 or Shift+Enter)", lambda _: self.find(back=True), row=row)
        add_button("go-down-symbolic", "Next match (F3 or Enter)", lambda _: self.find(), row=row)
        self.bar.connect("notify::search-mode-enabled", self.mode_changed)
        self.entry.connect("changed", self.changed)
        self.entry.connect("preedit-changed", self.preedit)
        self.entry.connect("search-changed", lambda _: self.pending_edit and self.find(step=False))
        self.entry.connect("activate", lambda _: self.find())
        self.entry.connect("next-match", lambda _: self.find())
        self.entry.connect("previous-match", lambda _: self.find(back=True))
        self.finder.connect("counted-matches", self.counted)
        view.connect("web-process-terminated", self.process_stopped)

    def options(self):
        flags = self.flags.WRAP_AROUND
        return flags if self.case.get_active() else flags | self.flags.CASE_INSENSITIVE

    def case_changed(self, *_):
        self.reset()
        self.find(step=False)

    def preedit(self, _entry, text):
        self.composing = bool(text)

    def process_stopped(self, *_):
        # WebKit will not reply to outstanding counts or new F3 requests
        # until a fresh document has loaded.
        self.available = False
        self.counting = None
        self.reset()

    def loaded(self):
        self.available = True
        self.recount()

    def reset(self, forget=False):
        self.revision += 1
        self.recount_pending = self.pending_edit = False
        if self.active:
            self.finder.search_finish()
        self.active = ""
        self.matches.set_text("")
        if forget:
            self.last_query = ""
            self.bar.set_search_mode(False)
            self.case.set_active(False)

    def open(self, *_):
        if not self.bar.get_search_mode():
            self.bar.set_search_mode(True)
            self.entry.set_text(self.last_query)
        self.entry.grab_focus()
        self.entry.select_region(0, -1)

    def mode_changed(self, *_):
        if not self.bar.get_search_mode():
            self.composing = False
            self.view.grab_focus()

    def changed(self, entry):
        self.reset()
        # GtkSearchBar clears its entry on close. Retain the term for F3.
        if self.bar.get_search_mode():
            self.last_query = entry.get_text()
            self.pending_edit = self.valid_query(self.last_query)

    def valid_query(self, text):
        if len(text) > self.MAX_QUERY_CHARS:
            self.matches.set_text(f"Max {self.MAX_QUERY_CHARS} chars")
            return False
        return bool(text)

    def find(self, back=False, step=True):
        if not self.bar.get_search_mode():
            if not step:
                return
            self.open()
        text = self.entry.get_text()
        # The delayed edit signal still refers to committed text, even if
        # the next IME candidate is already being composed.
        if not self.valid_query(text) or not self.available or self.view.is_loading():
            return
        if step and self.composing:
            return
        self.pending_edit = False
        if text == self.active and not step:
            return
        # Scripts can add or remove results without loading a new document.
        # WebKit reports only the selected hit on next/previous, not the total.
        self.recount()
        if text != self.active:
            self.active = text
            flags = self.options()
            self.finder.search(text, flags | self.flags.BACKWARDS if back else flags, self.LIMIT)
        else:
            (self.finder.search_previous if back else self.finder.search_next)()

    def recount(self):
        # Live reload should count without moving to the first hit. Suppress
        # delayed GtkSearchEntry notifications from the previous document.
        self.pending_edit = False
        text = self.entry.get_text()
        if not self.bar.get_search_mode() or not self.valid_query(text):
            return
        if not self.available or self.view.is_loading():
            return
        # WebKit replies carry no query id. get_search_text() reports the
        # newest request, even for old results. Allow one outstanding count
        # and collapse subsequent requests to the most recent revision,
        # even when the user steps through the same query repeatedly.
        self.revision += 1
        if self.counting is not None:
            self.recount_pending = True
            return
        self.counting = self.revision
        self.finder.count_matches(text, self.options(), self.LIMIT)

    def counted(self, _controller, count):
        revision, self.counting = self.counting, None
        if revision != self.revision:
            if self.recount_pending:
                self.recount_pending = False
                self.recount()
            return
        if count > self.LIMIT:
            label = f"{self.LIMIT}+ matches"
        elif count > 1:
            label = f"{count} matches"
        else:
            label = "1 match" if count else "No matches"
        self.matches.set_text(label)


def browser(path):
    # Some desktops associate text/html with an editor. Ask for the default
    # web browser explicitly and pass the original file as one encoded URI.
    try:
        from gi.repository import Gio, GLib
    except ImportError:
        return False
    try:
        app = Gio.AppInfo.get_default_for_uri_scheme("https")
        return bool(app and app.launch_uris([path.as_uri()], None))
    except GLib.Error:
        return False


def preview(path):
    import gi
    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    gi.require_version("WebKit2", "4.1")
    gi.require_version("Soup", "3.0")
    from gi.repository import Gdk, Gio, GLib, Gtk, Soup, WebKit2

    if not Gtk.init_check()[0]:
        return False
    root = path.parent.resolve(strict=True)
    uri = ORIGIN + quote(path.name, safe="")
    context = WebKit2.WebContext.new_ephemeral()
    manager = context.get_security_manager()
    manager.register_uri_scheme_as_secure("preview")
    manager.register_uri_scheme_as_cors_enabled("preview")
    window = Gtk.Window()
    window.set_default_size(1120, 760)
    window.set_position(Gtk.WindowPosition.CENTER)
    header = Gtk.HeaderBar(title=path.name, subtitle="Local web preview", show_close_button=True)
    window.set_titlebar(header)
    view = WebKit2.WebView.new_with_context(context)
    settings = view.get_settings()
    settings.set_default_charset("UTF-8")
    settings.set_enable_webgl(True)
    settings.set_javascript_can_open_windows_automatically(False)
    settings.set_javascript_can_access_clipboard(False)
    if hasattr(settings, "set_enable_webrtc"):
        settings.set_enable_webrtc(False)
    settings.set_allow_file_access_from_file_urls(False)
    settings.set_allow_universal_access_from_file_urls(False)
    revision = 0
    saved = None

    def reload_on_save():
        nonlocal revision
        # A new navigation may already be underway before STARTED resets
        # the previous page's monitors and timer.
        if view.is_loading():
            return
        revision += 1
        token, page = revision, view.get_uri()
        # Do not replace a saved reading position with the 404 page's origin.
        if (saved or not live.loaded or not hasattr(view, "evaluate_javascript")
                or not hasattr(view, "call_async_javascript_function")):
            view.reload_bypass_cache()
            return

        def captured(web, result):
            nonlocal saved
            if token != revision or not live.enabled or web.is_loading() or web.get_uri() != page:
                return
            try:
                value = web.evaluate_javascript_finish(result)
                if value.is_string():
                    saved = (page, value.to_string())
            except GLib.Error:
                pass  # WebKit still has its normal scroll restoration.
            web.reload_bypass_cache()

        view.evaluate_javascript(CAPTURE, -1, WORLD, None, None, captured)

    live = LiveReload(root, reload_on_save, header.set_subtitle, Gio, GLib)

    def serve(request):
        try:
            relative, mime = local_asset(request.get_uri(), path.name)
            data = live.read(relative)
            status = 200
        except (ValueError, KeyError, OSError):
            status, mime, data = 404, "text/plain", b"Local resource unavailable"
        stream = Gio.MemoryInputStream.new_from_bytes(GLib.Bytes.new(data))
        response = WebKit2.URISchemeResponse.new(stream, len(data))
        response.set_status(status, None)
        response.set_content_type(mime)
        headers = Soup.MessageHeaders.new(Soup.MessageHeadersType.RESPONSE)
        headers.replace("Content-Type", mime)
        headers.append("Content-Security-Policy", POLICY)
        headers.append("Cache-Control", "no-store")
        headers.append("X-Content-Type-Options", "nosniff")
        response.set_http_headers(headers)
        request.finish_with_response(response)

    def decide(_view, decision, kind):
        if kind == WebKit2.PolicyDecisionType.RESPONSE:
            if decision.is_mime_type_supported():
                return False
        elif kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            target = decision.get_navigation_action().get_request().get_uri()
            if target.startswith(ORIGIN):
                return False
        decision.ignore()
        header.set_subtitle("Local preview only — use the browser for external pages")
        return True

    def open_browser(*_):
        if not browser(path):
            try:
                Gio.AppInfo.launch_default_for_uri(path.as_uri(), None)
            except GLib.Error:
                header.set_subtitle("Could not launch the system browser")

    def add_button(icon, label, callback, end=False, row=None):
        button = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
        button.set_tooltip_text(label)
        button.get_accessible().set_name(label)
        button.connect("clicked", callback)
        if row is not None:
            row.add(button)
        else:
            (header.pack_end if end else header.pack_start)(button)
        return button

    back = add_button("go-previous-symbolic", "Back (Alt+Left)", lambda _: view.go_back())
    forward = add_button("go-next-symbolic", "Forward (Alt+Right)", lambda _: view.go_forward())
    add_button("view-refresh-symbolic", "Reload (Ctrl+R)", lambda _: view.reload_bypass_cache())
    toggle = Gtk.ToggleButton(label="Live")
    toggle.set_tooltip_text("Reload on save (Ctrl+Shift+R)")

    def toggle_live(button):
        nonlocal revision, saved
        revision += 1
        saved = None
        header.set_subtitle("Local web preview")
        live.enable(button.get_active())
        view.grab_focus()

    toggle.connect("toggled", toggle_live)
    toggle.set_active(True)
    header.pack_start(toggle)
    external = add_button("web-browser-symbolic", "Open original file in browser (Ctrl+O)", open_browser, True)
    external.set_label("Open in browser")
    external.set_always_show_image(True)

    search = PageFind(view, add_button, Gtk, WebKit2.FindOptions)
    add_button("edit-find-symbolic", "Find in page (Ctrl+F)", search.open)
    layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    window.add(layout)
    layout.pack_start(search.bar, False, False, 0)
    layout.pack_start(view, True, True, 0)

    def update_history(*_):
        back.set_sensitive(view.can_go_back())
        forward.set_sensitive(view.can_go_forward())

    def loading(_view, event):
        nonlocal revision, saved
        if event == WebKit2.LoadEvent.STARTED:
            revision += 1
            if saved and saved[0] != view.get_uri():
                saved = None
            previous_page = live.page
            live.reset(view.get_uri())
            search.reset(forget=live.page != previous_page)
            header.set_subtitle("Local web preview")
        elif event == WebKit2.LoadEvent.COMMITTED:
            try:
                current, _ = local_asset(view.get_uri(), path.name)
                header.set_title(str(current))
            except (ValueError, KeyError):
                header.set_title(path.name)
        elif event == WebKit2.LoadEvent.FINISHED:
            resource = view.get_main_resource()
            response = resource and resource.get_response()
            status = response.get_status_code() if response else None
            live.finished(status)
            if status == 404:
                # Keep the last good position until this document is restored.
                if not live.monitors:
                    header.set_subtitle("Cannot read page — save it and reload")
                return
            search.loaded()
            if not saved:
                return
            page, position = saved
            saved = None
            if live.enabled and view.get_uri() == page:
                # IDs may contain quotes and Unicode. Pass them as data, never code.
                args = GLib.Variant("a{sv}", {"position": GLib.Variant("s", position)})
                view.call_async_javascript_function(RESTORE, -1, args, WORLD, None, None, None)

    def stopped(*_):
        nonlocal revision
        revision += 1
        # Terminating a busy WebKit process does not emit FINISHED. Allow
        # the next edit to recover instead of leaving it deferred forever.
        if live.loading:
            live.finished(None)
        header.set_subtitle("Page stopped — reload or open in browser")

    def key(window, event):
        if window.get_focus() is search.entry:
            if search.composing:
                return False
            # GtkSearchEntry activates on Return alone. Leave it to the IME.
            if event.keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter) and event.state & Gdk.ModifierType.SHIFT_MASK:
                search.find(back=True)
                return True
        if event.keyval == Gdk.KEY_Escape:
            if search.bar.get_search_mode():
                search.bar.set_search_mode(False)
            else:
                window.destroy()
        elif event.keyval == Gdk.KEY_F3:
            search.find(back=bool(event.state & Gdk.ModifierType.SHIFT_MASK))
        elif event.keyval == Gdk.KEY_F5:
            view.reload_bypass_cache()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Left:
            if view.can_go_back():
                view.go_back()
        elif event.state & Gdk.ModifierType.MOD1_MASK and event.keyval == Gdk.KEY_Right:
            if view.can_go_forward():
                view.go_forward()
        elif event.state & Gdk.ModifierType.CONTROL_MASK:
            k = Gdk.keyval_to_lower(event.keyval)
            if k == Gdk.KEY_f:
                search.open()
            elif k == Gdk.KEY_w:
                window.destroy()
            elif k == Gdk.KEY_r and event.state & Gdk.ModifierType.SHIFT_MASK:
                toggle.set_active(not toggle.get_active())
            elif k == Gdk.KEY_r:
                view.reload_bypass_cache()
            elif k == Gdk.KEY_o:
                open_browser()
            elif k in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus, Gdk.KEY_0):
                factor = 1 / 1.15 if k == Gdk.KEY_minus else 1.15
                zoom = 1 if k == Gdk.KEY_0 else view.get_zoom_level() * factor
                view.set_zoom_level(min(3, max(.3, zoom)))
            else:
                return False
        else:
            return False
        return True

    context.register_uri_scheme("preview", serve)
    context.connect("download-started", lambda _, download: download.cancel())
    view.connect("decide-policy", decide)
    view.connect("permission-request", lambda _, permission: permission.deny() or True)
    view.connect("run-file-chooser", lambda _, request: request.cancel() or True)
    update_history()
    view.get_back_forward_list().connect("changed", update_history)
    view.connect("load-changed", loading)
    view.connect("web-process-terminated", stopped)
    window.connect("key-press-event", key)
    window.connect("destroy", lambda *_: live.enable(False))
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    view.grab_focus()
    view.load_uri(uri)
    Gtk.main()
    return True


def main():
    if len(sys.argv) != 2:
        return 1
    path = Path(sys.argv[1])
    if not path.is_absolute() or path.suffix.lower() not in (".html", ".htm", ".xhtml") or not path.is_file():
        return 1
    try:
        if preview(path):
            return 0
    except (ImportError, ValueError, AttributeError, OSError, RuntimeError, TypeError):
        pass
    if browser(path):
        return 0
    os.execlp("xdg-open", "xdg-open", str(path))


if __name__ == "__main__":
    sys.exit(main())
