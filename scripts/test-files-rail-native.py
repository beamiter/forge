#!/usr/bin/env python3
"""Drive the actual Forge Files rail with X11 pointer and key input."""
import os
from pathlib import Path
import sys
import tempfile
import time

from native import Atspi, first_named, start_accessibility, wait_for
from native_jsh import application, window_for, xdotool


FILES_RAIL = "Toggle Files sidebar"
FILE_LIST = "Files in current directory"


def exercise(binary, root):
    env = os.environ.copy()
    for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
                "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"):
        private = root / key
        private.mkdir(mode=0o700)
        env[key] = str(private)
    env.pop("WAYLAND_DISPLAY", None)
    env.update(GDK_BACKEND="x11", GSK_RENDERER="cairo", GTK_A11Y="atspi",
               GTK_IM_MODULE="simple", FORGE_SHELL="/bin/bash", JTERM_REFERENCE_FIXTURE="0")
    cfg = root / "forge.toml"
    cfg.write_text('shell = "/bin/bash"\nterminal_mode = "block"\njsh_update_check = "never"\n')

    with application(binary, cfg, env, root / "forge.log", restore=False) as proc:
        pid = proc.pid
        window = wait_for("Forge X11 window", lambda: window_for(pid))
        xdotool("windowsize", "--sync", window, "1356", "704")
        xdotool("windowfocus", "--sync", window)

        def visible(name):
            return first_named(pid, name)

        def expect(name):
            return wait_for(name, lambda: visible(name))

        def click(name):
            button = expect(name)
            rect = Atspi.Component.get_extents(button.get_component_iface(), Atspi.CoordType.WINDOW)
            assert rect.width > 0 and rect.height > 0, name
            xdotool("mousemove", "--window", window, str(rect.x + rect.width // 2),
                    str(rect.y + rect.height // 2))
            xdotool("click", "1")

        # At a wide width, switching from the existing inspector's Context
        # must not treat the already visible inspector as an active Files tab.
        expect(FILES_RAIL)
        # A fresh production profile starts with its right inspector closed.
        # Establish the Context baseline through the normal toggle first.
        click("Show right sidebar")
        expect("Hide right sidebar")
        click("Context")
        expect("Session context")
        click(FILES_RAIL)
        expect(FILE_LIST)
        click(FILES_RAIL)
        expect("Session context")
        wait_for("Files no longer showing", lambda: not visible(FILE_LIST))
        expect(FILES_RAIL)

        # When the inspector was already closed, the same rail button should
        # open Files and then return to the closed baseline, not reopen Agent.
        click("Hide right sidebar")
        expect("Show right sidebar")
        click(FILES_RAIL)
        expect(FILE_LIST)
        click(FILES_RAIL)
        expect("Show right sidebar")
        wait_for("Files hidden with the inspector", lambda: not visible(FILE_LIST))
        expect(FILES_RAIL)

        print("Forge native Files rail pointer: open/close, Context restoration and hidden baseline pass",
              flush=True)

        # GTK's AT-SPI bridge does not support Component.GrabFocus here.
        # Start from a focusable inspector tab, then traverse with real keys.
        click("Show right sidebar")
        click("Context")
        expect("Session context")

        def focus_rail():
            for _ in range(60):
                if first_named(pid, FILES_RAIL, Atspi.StateType.FOCUSED):
                    return
                xdotool("key", "--clearmodifiers", "Shift+Tab")
                time.sleep(0.06)
            raise AssertionError("keyboard traversal did not focus the Files rail")

        focus_rail()
        xdotool("key", "--clearmodifiers", "space")
        expect(FILE_LIST)
        focus_rail()
        xdotool("key", "--clearmodifiers", "space")
        expect("Session context")
        wait_for("keyboard closed Files", lambda: not visible(FILE_LIST))
        expect(FILES_RAIL)
        print("Forge native Files rail keyboard: Shift+Tab focus and Space open/close pass", flush=True)


if __name__ == "__main__":
    start_accessibility()
    with tempfile.TemporaryDirectory(prefix="forge-files-rail-") as directory:
        exercise(str(Path(sys.argv[1]).resolve(strict=True)), Path(directory))
