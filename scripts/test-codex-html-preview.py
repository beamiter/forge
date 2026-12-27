#!/usr/bin/env python3
"""Test the embedded viewer, optionally with a real WebKitGTK window.

CODEX_TEST_WEBKIT=1 xvfb-run -a /usr/bin/python3 -I scripts/test-codex-html-preview.py
"""
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
if (ROOT / "src-tauri").is_dir():
    ROOT /= "src-tauri"
spec = importlib.util.spec_from_file_location("viewer", ROOT / "src/codex_preview/html_preview.py")
viewer = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(viewer)


def preview_windows(gtk, webkit):
    for window in gtk.Window.list_toplevels():
        layout = window.get_child()
        if isinstance(layout, gtk.Box):
            for child in layout.get_children():
                if isinstance(child, webkit.WebView):
                    yield window, child


class HtmlPreview(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.page = self.root / "天文 100% #1 '图'.HTML"
        self.page.write_bytes(b"<h1>Preview</h1>")

    def test_local_files_and_mime_types(self):
        for name, mime in [
            (self.page.name, "text/html"),
            ("页.xhtml", "application/xhtml+xml"),
            ("资源/样式 #1%.css", "text/css"),
            ("assets/chart.mjs", "text/javascript"),
            ("data.json", "application/json"),
            ("images/景色.svg", "image/svg+xml"),
        ]:
            with self.subTest(name=name):
                relative, kind = viewer.local_asset(viewer.ORIGIN + quote(name) + "?v=1#title")
                self.assertEqual((relative, kind), (Path(name), mime))
                path = self.root / name
                path.parent.mkdir(exist_ok=True)
                path.write_bytes(b"first")
                self.assertEqual(viewer.read_asset(self.root, relative), b"first")
                path.write_bytes(b"next")
                self.assertEqual(viewer.read_asset(self.root, relative), b"next")

    def test_only_the_selected_page_can_be_hidden(self):
        uri = viewer.ORIGIN + ".draft.html"
        self.assertEqual(viewer.local_asset(uri, ".draft.html")[0], Path(".draft.html"))
        with self.assertRaises(ValueError):
            viewer.local_asset(uri, "index.html")

    def test_reject_outside_or_unsupported_assets(self):
        for name in [
            "../a.js", "%2e%2e/a.js", "a/%2Ftest.css", "%2Ffile.js", ".config/app.json",
            "dir%5Cfile.js", "file.txt", "a/%ff.js", "",
        ]:
            with self.subTest(name=name), self.assertRaises((ValueError, KeyError)):
                viewer.local_asset(viewer.ORIGIN + name)
        for uri in ["file:///tmp/index.html", "https://example.invalid/", "preview://other/x.js"]:
            with self.subTest(uri=uri), self.assertRaises(ValueError):
                viewer.local_asset(uri)

    def test_reject_symlinks_pipes_and_oversized_files(self):
        (self.root / "link.js").symlink_to(self.page)
        (self.root / "dir").symlink_to(self.root)
        os.mkfifo(self.root / "pipe.js")
        with (self.root / "large.png").open("wb") as stream:
            stream.truncate(64 * 1024 * 1024 + 1)
        for path in ["link.js", "dir/link.js", "pipe.js", "large.png"]:
            with self.subTest(path=path), self.assertRaises((ValueError, OSError)):
                viewer.read_asset(self.root, Path(path))

    def test_launch_order_and_no_fallback_after_normal_close(self):
        with patch.object(sys, "argv", ["-c", str(self.page)]), \
                patch.object(viewer, "preview", return_value=True) as preview, \
                patch.object(viewer, "browser", return_value=True) as browser, \
                patch.object(os, "execlp") as desktop:
            self.assertEqual(viewer.main(), 0)
            preview.assert_called_once_with(self.page)
            browser.assert_not_called()
            preview.side_effect = ImportError
            self.assertEqual(viewer.main(), 0)
            browser.assert_called_once_with(self.page)
            desktop.assert_not_called()
            browser.return_value = False
            viewer.main()
            desktop.assert_called_once_with("xdg-open", "xdg-open", str(self.page))

    def test_invalid_page_never_launches(self):
        with patch.object(viewer, "preview") as preview, patch.object(viewer, "browser") as browser:
            for path in ["relative.html", self.root, self.root / "missing.htm", Path(__file__)]:
                with patch.object(sys, "argv", ["-c", str(path)]):
                    self.assertEqual(viewer.main(), 1)
            preview.assert_not_called()
            browser.assert_not_called()

    def test_live_reload_is_bounded_and_cancels_pending_work(self):
        gio, glib, refresh, warn = Mock(), Mock(), Mock(), Mock()
        monitor = gio.File.new_for_path.return_value.monitor_file.return_value
        live = viewer.LiveReload(self.root, refresh, warn, gio, glib)
        live.LIMIT = 1
        relative = Path("a.css")
        live.served(relative)
        gio.File.new_for_path.assert_not_called()
        live.enable(True)
        live.served(relative)
        live.served(Path("other.js"))
        gio.File.new_for_path.assert_called_once_with(str(self.root / relative))
        warn.assert_called_once()
        changed = gio.FileMonitorEvent.CHANGED
        live.changed(monitor, None, None, changed, relative)
        live.changed(monitor, None, None, changed, relative)
        glib.source_remove.assert_called_once_with(glib.timeout_add.return_value)
        self.assertFalse(live.flush())
        refresh.assert_called_once()
        live.changed(monitor, None, None, changed, relative)
        live.enable(False)
        monitor.cancel.assert_called_once()
        self.assertIsNone(live.pending)
        self.assertEqual(glib.source_remove.call_count, 2)
        live.changed(monitor, None, None, changed, relative)
        self.assertIsNone(live.pending)
        live.enable(True)
        live.reset()
        self.assertFalse(live.files)
        self.assertFalse(live.monitors)

    def test_recovery_requires_a_previous_read_on_the_same_page(self):
        gio, glib, refresh, warn = Mock(), Mock(), Mock(), Mock()
        live = viewer.LiveReload(self.root, refresh, warn, gio, glib)
        live.enable(True)
        name = Path("theme.css")
        css = self.root / name
        css.write_bytes(b"before")
        live.reset("index.html")
        self.assertEqual(live.read(name), b"before")
        old = live.monitors[name]
        css.unlink()
        events = gio.FileMonitorEvent
        live.changed(old, None, None, events.DELETED, name)
        self.assertIsNone(live.pending)
        warn.assert_called_once()

        # Even an interrupted first load should keep a previously served
        # file eligible. Unserved paths and stale events stay ignored.
        live.reset("index.html#chapter")
        old.cancel.assert_called_once()
        gio.File.new_for_path.return_value.monitor_file.return_value = Mock()
        for missing in [name, Path("unknown.css")]:
            with self.assertRaises(FileNotFoundError):
                live.read(missing)
        self.assertEqual(set(live.monitors), {name})
        live.changed(old, None, None, events.CREATED, name)
        self.assertIsNone(live.pending)
        live.changed(live.monitors[name], None, None, events.CREATED, name)
        self.assertIsNone(live.pending)
        live.finished(200)
        self.assertIsNotNone(live.pending)
        live.reset("other.html")
        self.assertIsNone(live.pending)
        with self.assertRaises(FileNotFoundError):
            live.read(name)
        self.assertFalse(live.monitors)
        refresh.assert_not_called()

    def test_saves_during_load_coalesce_and_cancel_on_pause_or_navigation(self):
        gio, glib, refresh = Mock(), Mock(), Mock()
        live = viewer.LiveReload(self.root, refresh, Mock(), gio, glib)
        name = Path("index.html")
        live.enable(True)
        for action in ("pause", "navigate", "finish", "terminate"):
            glib.timeout_add.reset_mock()
            refresh.reset_mock()
            live.reset("index.html")
            live.served(name)
            old = live.monitors[name]
            for _ in range(3):
                live.changed(old, None, None, gio.FileMonitorEvent.CHANGED, name)
            glib.timeout_add.assert_not_called()
            if action == "pause":
                live.enable(False)
                live.enable(True)
            elif action == "navigate":
                live.reset("other.html")
                live.changed(old, None, None, gio.FileMonitorEvent.CREATED, name)
            live.finished(None if action == "terminate" else 200)
            refresh.assert_not_called()
            if action in ("pause", "navigate"):
                glib.timeout_add.assert_not_called()
            else:
                glib.timeout_add.assert_called_once_with(300, live.flush)
                self.assertFalse(live.flush())
                refresh.assert_called_once()

    def test_missing_page_preserves_only_the_last_successful_dependencies(self):
        live = viewer.LiveReload(self.root, Mock(), Mock(), Mock(), Mock())
        live.enable(True)
        page, style = Path("index.html"), Path("theme.css")
        (self.root / page).write_text("before")
        (self.root / style).write_text("body {}")
        live.reset("index.html")
        live.read(page)
        live.finished(200)
        live.read(style)  # A dependency requested after load completion.
        (self.root / page).unlink()
        (self.root / style).unlink()
        for _ in range(2):
            live.reset("index.html#chapter")
            with self.assertRaises(FileNotFoundError):
                live.read(page)
            live.finished(404)
            self.assertEqual(set(live.monitors), {page})

        (self.root / page).write_text("after")
        live.reset("index.html")
        live.read(page)
        for missing in [style, Path("never-served.js")]:
            with self.assertRaises(FileNotFoundError):
                live.read(missing)
        self.assertEqual(set(live.monitors), {page, style})
        live.finished(200)

        # A successful page version that drops the stylesheet retires it.
        live.reset("index.html")
        live.read(page)
        live.finished(200)
        live.reset("index.html")
        with self.assertRaises(FileNotFoundError):
            live.read(style)
        self.assertFalse(live.monitors)

    def test_recovery_never_watches_a_symlink_replacement(self):
        live = viewer.LiveReload(self.root, Mock(), Mock(), Mock(), Mock())
        live.enable(True)
        name = Path("theme.css")
        css = self.root / name
        css.write_bytes(b"before")
        live.reset("index.html")
        live.read(name)
        live.finished(200)
        css.unlink()
        css.symlink_to(self.page)
        live.reset("index.html")
        with self.assertRaises(OSError):
            live.read(name)
        self.assertFalse(live.monitors)

    def page_search(self, match_case=False):
        view, gtk = Mock(), Mock()
        view.is_loading.return_value = False
        flags = Mock(CASE_INSENSITIVE=1, WRAP_AROUND=2, BACKWARDS=4)
        search = viewer.PageFind(view, Mock(), gtk, flags)
        search.case.get_active.return_value = match_case
        search.bar.get_search_mode.return_value = True
        return search

    def test_find_coalesces_requests_and_ignores_stale_counts(self):
        search = self.page_search()
        finder, entry, flags = search.finder, search.entry, search.flags
        handlers = dict(call.args for call in entry.connect.call_args_list)

        for text in ("a", "ab", "abc"):
            entry.get_text.return_value = text
            handlers["changed"](entry)
            handlers["search-changed"](entry)
        finder.count_matches.assert_called_once_with("a", flags.CASE_INSENSITIVE | flags.WRAP_AROUND, search.LIMIT)
        search.case.get_active.return_value = True
        search.case_changed()
        search.counted(finder, 99)
        search.matches.set_text.assert_called_with("")
        self.assertEqual(finder.count_matches.call_count, 2)
        finder.count_matches.assert_called_with("abc", flags.WRAP_AROUND, search.LIMIT)

        # Even the same query on a new document needs a fresh count. A
        # delayed entry notification must leave the restored scroll alone.
        search.reset()
        search.loaded()
        finder.search.reset_mock()
        handlers["search-changed"](entry)
        finder.search.assert_not_called()
        search.counted(finder, 55)
        search.matches.set_text.assert_called_with("")
        self.assertEqual(finder.count_matches.call_count, 3)
        search.counted(finder, search.LIMIT + 1)
        search.matches.set_text.assert_called_with("1000+ matches")

    def test_find_coalesces_totals_without_dropping_navigation(self):
        search = self.page_search()
        finder = search.finder
        search.entry.get_text.return_value = "needle"
        search.loaded()  # A Live recount does not move to the first match.
        finder.search.assert_not_called()
        search.find()
        search.find()
        search.find(back=True)
        finder.search.assert_called_once()
        finder.search_next.assert_called_once()
        finder.search_previous.assert_called_once()
        self.assertEqual(finder.count_matches.call_count, 1)
        search.counted(finder, 0)  # Predates the navigation, even for the same term.
        search.matches.set_text.assert_not_called()
        self.assertEqual(finder.count_matches.call_count, 2)
        search.counted(finder, 3)
        search.matches.set_text.assert_called_once_with("3 matches")

    def test_find_rejects_overflow_until_edited_even_after_live_reload(self):
        search = self.page_search()
        finder, entry = search.finder, search.entry
        entry.get_text.return_value = "earlier"
        search.find()
        finder.search.reset_mock()
        finder.count_matches.reset_mock()

        term = "章节" * 512
        entry.get_text.return_value = term + "尾"
        search.changed(entry)
        finder.search_finish.assert_called_once_with()
        search.matches.set_text.assert_called_with("Max 1024 chars")
        search.find()
        search.find(back=True)
        search.case_changed()
        search.reset()
        search.loaded()
        search.counted(finder, 99)  # Late count for the earlier valid term.
        search.matches.set_text.assert_called_with("Max 1024 chars")
        finder.search.assert_not_called()
        finder.search_next.assert_not_called()
        finder.search_previous.assert_not_called()
        finder.count_matches.assert_not_called()

        entry.get_text.return_value = term
        search.changed(entry)
        search.find()
        finder.search.assert_called_once_with(term, search.options(), search.LIMIT)
        finder.count_matches.assert_called_once_with(term, search.options(), search.LIMIT)
        search.counted(finder, 1)
        search.matches.set_text.assert_called_with("1 match")

    def test_find_recovers_if_f3_is_pressed_while_webkit_is_stopped(self):
        search = self.page_search(match_case=True)
        search.entry.get_text.return_value = "first"
        search.recount()
        search.process_stopped()
        search.entry.get_text.return_value = "second"
        search.changed(search.entry)
        search.find()
        search.finder.search.assert_not_called()
        self.assertEqual(search.finder.count_matches.call_count, 1)
        search.reset()
        search.loaded()
        search.finder.count_matches.assert_called_with("second", search.flags.WRAP_AROUND, search.LIMIT)
        search.counted(search.finder, 1)
        search.matches.set_text.assert_called_with("1 match")

    def test_find_keeps_committed_text_when_input_method_is_cancelled(self):
        search = self.page_search(match_case=True)
        finder, entry = search.finder, search.entry
        entry.get_text.return_value = "章"
        handlers = dict(call.args for call in entry.connect.call_args_list)
        handlers["changed"](entry)
        handlers["preedit-changed"](entry, "jie")
        handlers["activate"](entry)
        finder.search.assert_not_called()
        handlers["search-changed"](entry)
        finder.search.assert_called_once_with("章", search.flags.WRAP_AROUND, search.LIMIT)
        handlers["activate"](entry)
        finder.search_next.assert_not_called()
        handlers["preedit-changed"](entry, "")
        handlers["activate"](entry)
        finder.search_next.assert_called_once_with()

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_shortcuts_focus_navigation_and_live_recount(self):
        from gi.repository import GLib

        source = (
            '<!doctype html><title>top</title><body>章节 A Sample'
            '<div style="height:3000px"></div>章节 b sample'
            '<script>addEventListener("scroll", () => document.title = scrollY > 500 ? "end" : "top")</script>'
        )
        self.page.write_text(source)
        (self.root / "next.html").write_text("<title>next</title>")
        deadline = time.monotonic() + 20
        errors = []
        stage = 0
        status = case = None

        def check_page():
            nonlocal stage, status, case
            from gi.repository import Gdk, Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                def key(symbol, modifiers=0):
                    event = Gdk.Event.new(Gdk.EventType.KEY_PRESS)
                    event.keyval, event.state = symbol, modifiers
                    self.assertTrue(window.emit("key-press-event", event))

                try:
                    title = view.get_title()
                    count = status.get_text() if status else ""
                    self.assertLess(time.monotonic(), deadline, (stage, title, count))
                    if stage == 0 and title == "top" and not view.is_loading():
                        key(Gdk.KEY_f, Gdk.ModifierType.CONTROL_MASK)
                        entry = window.get_focus()
                        self.assertIsInstance(entry, Gtk.SearchEntry)
                        row = entry.get_parent().get_children()
                        status = next(w for w in row if isinstance(w, Gtk.Label))
                        case = next(w for w in row if isinstance(w, Gtk.ToggleButton))
                        # Exercise GTK's real entry truncation, including F3
                        # restoring the rejected term after the bar closes.
                        entry.set_text("章节" * 512 + "missing suffix")
                        self.assertEqual(len(entry.get_text()), 1025)
                        self.assertEqual(status.get_text(), "Max 1024 chars")
                        key(Gdk.KEY_Escape)
                        key(Gdk.KEY_F3)
                        self.assertEqual(status.get_text(), "Max 1024 chars")
                        self.assertFalse(view.get_find_controller().get_search_text())
                        entry.set_text("absent")
                    elif stage == 1 and count == "No matches":
                        window.get_focus().set_text("章节")
                    elif stage == 2 and count == "2 matches":
                        key(Gdk.KEY_F3)
                    elif stage == 3 and title == "end":
                        self.assertEqual(count, "2 matches")
                        key(Gdk.KEY_F3, Gdk.ModifierType.SHIFT_MASK)
                    elif stage == 4 and title == "top":
                        key(Gdk.KEY_F3)
                    elif stage == 5 and title == "end":
                        self.page.write_text(source + " 章节 c")
                    elif stage == 6 and title == "end" and count == "3 matches":
                        key(Gdk.KEY_Escape)
                        self.assertIs(window.get_focus(), view)
                        key(Gdk.KEY_F3)
                        self.assertEqual(window.get_focus().get_text(), "章节")
                    elif stage == 7 and title == "top" and count == "3 matches":
                        key(Gdk.KEY_Return, Gdk.ModifierType.SHIFT_MASK)
                    elif stage == 8 and title == "end":
                        # Change terms before WebKit can deliver the first reply.
                        entry = window.get_focus()
                        entry.set_text("absent")
                        key(Gdk.KEY_F3)
                        entry.set_text("sample")
                        key(Gdk.KEY_F3)
                    elif stage == 9 and count == "2 matches":
                        case.set_active(True)
                    elif stage == 10 and count == "1 match":
                        key(Gdk.KEY_Escape)
                        key(Gdk.KEY_F3)
                        self.assertTrue(case.get_active())
                    elif stage == 11 and count == "1 match":
                        view.load_uri(viewer.ORIGIN + "next.html")
                    elif stage == 12 and title == "next":
                        key(Gdk.KEY_f, Gdk.ModifierType.CONTROL_MASK)
                        self.assertEqual(window.get_focus().get_text(), "")
                        self.assertFalse(case.get_active())
                        key(Gdk.KEY_Escape)
                        key(Gdk.KEY_Escape)
                        return False
                    else:
                        return True
                    stage += 1
                except Exception as exc:
                    errors.append(exc)
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(80, check_page)
        self.assertTrue(viewer.preview(self.page))
        if errors:
            raise errors[0]
        self.assertEqual(stage, 12)

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_find_steps_refresh_script_rendered_matches_without_reloading(self):
        from gi.repository import GLib

        # Only the fixture observes the native selection, so the assertions
        # check both the actual destination and the independently counted total.
        self.page.write_text("""<!doctype html><title>ready</title><main></main><script>
            function update(n) {
                document.querySelector("main").innerHTML = Array.from({length: n},
                    (_, i) => '<div id="hit' + i + '">needle</div>').join("");
                document.title = "ready" + n;
            }
            document.addEventListener("selectionchange", () => {
                const selection = getSelection();
                if (selection.toString() === "needle")
                    document.title = selection.anchorNode.parentElement.id;
            });
        </script>""")
        deadline = time.monotonic() + 15
        status = None
        stage = 0

        def check_page():
            nonlocal status, stage
            from gi.repository import Gdk, Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                def key(symbol=Gdk.KEY_F3, modifiers=0):
                    event = Gdk.Event.new(Gdk.EventType.KEY_PRESS)
                    event.keyval, event.state = symbol, modifiers
                    window.emit("key-press-event", event)

                title = view.get_title()
                count = status.get_text() if status else ""
                if time.monotonic() >= deadline:
                    window.destroy()
                    return False
                if stage == 0 and title == "ready" and not view.is_loading():
                    key(Gdk.KEY_f, Gdk.ModifierType.CONTROL_MASK)
                    entry = window.get_focus()
                    status = next(w for w in entry.get_parent().get_children() if isinstance(w, Gtk.Label))
                    entry.set_text("needle")
                elif stage == 1 and count == "No matches":
                    view.evaluate_javascript("update(3)", -1, None, None, None, None)
                elif stage == 2 and title == "ready3":
                    key()
                elif stage == 3 and title == "hit0" and count == "3 matches":
                    key(modifiers=Gdk.ModifierType.SHIFT_MASK)
                elif stage == 4 and title == "hit2" and count == "3 matches":
                    key()
                elif stage == 5 and title == "hit0" and count == "3 matches":
                    view.evaluate_javascript("update(0)", -1, None, None, None, None)
                elif stage == 6 and title == "ready0":
                    key()
                elif stage == 7 and count == "No matches":
                    stage += 1
                    window.destroy()
                    return False
                else:
                    return True
                stage += 1
            return True

        GLib.timeout_add(75, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertEqual(stage, 8)

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_finishes_rendering_before_reloading_the_latest_save(self):
        import gi
        gi.require_version("WebKit2", "4.1")
        from gi.repository import GLib, WebKit2

        (self.root / "gate.js").write_text("document.title = 'released'")
        source = '<!doctype html><body style="height:4000px"><script>history.scrollRestoration = "manual";'
        self.page.write_text(
            source + 'scrollTo(0, 900); document.title = "reading/" + scrollY;'
            '</script><script src="gate.js"></script>'
        )

        # Hold a real local subresource open while the HTML is already
        # readable. Both edits are spaced beyond the normal debounce.
        finish = WebKit2.URISchemeRequest.finish_with_response
        held, events, saves, seen = [], [], [], []
        deadline = time.monotonic() + 15

        def respond(request, response):
            if request.get_uri() == viewer.ORIGIN + "gate.js":
                held.append((request, response))
            else:
                finish(request, response)

        def check_page():
            from gi.repository import Gtk

            for window, view in preview_windows(Gtk, WebKit2):
                now, title = time.monotonic(), view.get_title()
                if not saves and held and title == "reading/900" and view.is_loading():
                    view.connect("load-changed", lambda _, event: events.append(event))
                    self.page.write_text("<title>intermediate</title>")
                    saves.append(now)
                elif len(saves) == 1 and now - saves[-1] > 0.65:
                    self.page.write_text(
                        source + 'setTimeout(() => document.title = "latest/" + scrollY, 450);</script>'
                    )
                    saves.append(now)
                elif len(saves) == 2 and held and now - saves[-1] > 0.65:
                    finish(*held.pop())
                elif title and title.startswith("latest/"):
                    seen.append(title)
                if seen or now >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(50, check_page)
        with patch.object(WebKit2.URISchemeRequest, "finish_with_response", respond):
            self.assertTrue(viewer.preview(self.page))
        self.assertEqual(events.count(WebKit2.LoadEvent.STARTED), 1)
        self.assertEqual(seen, ["latest/900"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_recovers_after_reloading_without_a_stylesheet_or_page(self):
        from gi.repository import GLib

        css = self.root / "theme.css"
        css.write_text("body { color: rgb(1, 2, 3) }")
        source = (
            '<!doctype html><style>body { color: black }</style>'
            '<link rel="stylesheet" href="theme.css?v=1">'
            '<body style="height:4000px"><script>'
            'history.scrollRestoration = "manual";'
            'const color = getComputedStyle(document.body).color;'
            'if (color === "rgb(1, 2, 3)") scrollTo(0, 900);'
            'setTimeout(() => document.title = color + "/" + scrollY, 450);'
            '</script></body>'
        )
        self.page.write_text(source)
        deadline = time.monotonic() + 20
        seen = []

        def check_page():
            from gi.repository import Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                title = view.get_title()
                if not seen and title == "rgb(1, 2, 3)/900":
                    seen.append("initial")
                    css.unlink()
                    self.page.write_text(source)
                elif len(seen) == 1 and title == "rgb(0, 0, 0)/900":
                    seen.append("missing style")
                    css.write_text("body { color: rgb(4, 5, 6) }")
                elif len(seen) == 2 and title == "rgb(4, 5, 6)/900":
                    seen.append("new style")
                    self.page.unlink()
                    css.write_text("body { color: rgb(7, 8, 9) }")
                elif len(seen) == 3 and not view.is_loading():
                    response = view.get_main_resource().get_response()
                    if response and response.get_status_code() == 404:
                        seen.append("missing page")
                        # A staged rebuild may restore the page first and
                        # publish its old assets only after the next load.
                        css.unlink()
                        self.page.write_text(source)
                elif len(seen) == 4 and title == "rgb(0, 0, 0)/900":
                    seen.append("page before style")
                    temp = css.with_suffix(".tmp")
                    temp.write_text("body { color: rgb(7, 8, 9) }")
                    temp.replace(css)
                elif len(seen) == 5 and title == "rgb(7, 8, 9)/900":
                    seen.append("complete")
                if len(seen) == 6 or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertEqual(seen, [
            "initial", "missing style", "new style", "missing page", "page before style", "complete",
        ])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_live_updates_keep_scroll_and_follow_atomic_saves(self):
        from gi.repository import GLib

        css = self.root / "theme.css"
        css.write_text("body { color: rgb(1, 2, 3) }")
        self.page.write_text(
            '<!doctype html><link rel="stylesheet" href="theme.css?v=1">'
            '<body style="height:4000px"><script>'
            'const color = getComputedStyle(document.body).color;'
            'if (color === "rgb(1, 2, 3)") scrollTo(0, 900);'
            'setTimeout(() => document.title = color + "/" + scrollY, 450);'
            '</script></body>'
        )
        deadline = time.monotonic() + 15
        titles = []
        saved = 0

        def check_page():
            nonlocal saved
            from gi.repository import Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                title = view.get_title()
                if title and title.startswith("rgb(") and title not in titles:
                    titles.append(title)
                if not saved and title == "rgb(1, 2, 3)/900":
                    for button in window.get_titlebar().get_children():
                        if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                            if not button.get_active():
                                window.destroy()
                                return False
                            saved = 1
                            temp = css.with_suffix(".tmp")
                            temp.write_text("body { color: rgb(11, 22, 33) }")
                            temp.replace(css)
                if saved == 1 and title == "rgb(11, 22, 33)/900":
                    saved = 2
                    self.page.write_text(self.page.read_text().replace(
                        "const color = getComputedStyle(document.body).color;",
                        "const color = 'rgb(7, 8, 9)';"
                    ))
                if len(titles) == 3 or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertEqual(titles, ["rgb(1, 2, 3)/900", "rgb(11, 22, 33)/900", "rgb(7, 8, 9)/900"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_reading_anchor_survives_insertions_above_it_and_live_can_pause(self):
        from gi.repository import GLib

        def write_page(height):
            self.page.write_text(
                '<!doctype html><body style="margin:0">'
                f'<div style="height:{height}px"></div>'
                '<section id="章节 &quot;A&quot;" style="height:3000px">Reading</section>'
                '<script>history.scrollRestoration = "manual";'
                f'const height = {height};'
                'if (height === 800) scrollTo(0, 900);'
                'setTimeout(() => document.title = height + "/" + scrollY, 450);'
                '</script></body>'
            )

        write_page(800)
        deadline = time.monotonic() + 15
        titles = []
        paused = None

        def check_page():
            nonlocal paused
            from gi.repository import Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                title = view.get_title()
                if title and title[:1].isdigit() and title not in titles:
                    titles.append(title)
                    if title == "800/900":
                        write_page(1100)
                    elif title == "1100/1200":
                        for button in window.get_titlebar().get_children():
                            if isinstance(button, Gtk.ToggleButton) and button.get_label() == "Live":
                                button.set_active(False)
                                paused = time.monotonic()
                                write_page(1400)
                if (paused and time.monotonic() - paused > 1.4) or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertIsNotNone(paused, titles)
        self.assertEqual(titles, ["800/900", "1100/1200"])

    @unittest.skipUnless(os.environ.get("CODEX_TEST_WEBKIT") == "1", "needs WebKitGTK and a display")
    def test_webkit_renders_local_styles_scripts_and_utf8(self):
        from gi.repository import GLib

        # Deliberately omit charset. The external script must see both the
        # original UTF-8 title and a style supplied by the custom URI scheme.
        self.page.write_text(
            '<!doctype html><title>测试</title><link rel="stylesheet" href="chart.css">'
            '<body><script src="chart.js"></script>', encoding="utf-8"
        )
        (self.root / "chart.css").write_text("body { color: rgb(15, 66, 88) }")
        (self.root / "chart.js").write_text(
            "document.title += getComputedStyle(document.body).color"
        )
        expected = "测试rgb(15, 66, 88)"
        deadline = time.monotonic() + 15
        titles = []

        def check_page():
            from gi.repository import Gtk, WebKit2

            for window, view in preview_windows(Gtk, WebKit2):
                titles.append(view.get_title())
                if titles[-1] == expected or time.monotonic() >= deadline:
                    window.destroy()
                    return False
            if time.monotonic() >= deadline:
                Gtk.main_quit()
                return False
            return True

        GLib.timeout_add(100, check_page)
        self.assertTrue(viewer.preview(self.page))
        self.assertIn(expected, titles)


if __name__ == "__main__":
    unittest.main()
