#!/usr/bin/python3
"""Set an exact owned GTK editor through its standard accessibility interface."""

import json
import os
from pathlib import Path
import sys
import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

pid = int(sys.argv[1])
name, value = sys.argv[2:]
reading = value == "--read"
root = Path(os.environ["XDG_RUNTIME_DIR"]).resolve(strict=True)
assert f"XDG_RUNTIME_DIR={root}".encode() in Path(
    f"/proc/{pid}/environ"
).read_bytes().split(b"\0")
Atspi.init()
context = GLib.MainContext.default()
for _ in range(16):
    if not context.iteration(False):
        break
desktop = Atspi.get_desktop(0)
matches = []
for i in range(desktop.get_child_count()):
    app = desktop.get_child_at_index(i)
    if app is None or app.get_process_id() != pid:
        continue
    dynamic = Atspi.Cache.STATES | Atspi.Cache.CHILDREN | Atspi.Cache.NAME
    app.set_cache_mask(Atspi.Cache(Atspi.Cache.DEFAULT & ~dynamic))
    pending = [app]
    while pending:
        node = pending.pop()
        if node is None:
            continue
        pending.extend(
            node.get_child_at_index(j) for j in range(node.get_child_count())
        )
        states = node.get_state_set()
        if (
            node.get_name() == name
            and states.contains(Atspi.StateType.SHOWING)
            and (
                (reading and node.get_role() in (Atspi.Role.TEXT, Atspi.Role.ENTRY))
                or (not reading and states.contains(Atspi.StateType.EDITABLE))
            )
        ):
            matches.append(node)
assert len(matches) == 1, (name, len(matches))
node = matches[0]
if not reading:
    assert node.get_state_set().contains(Atspi.StateType.SENSITIVE)
    assert Atspi.EditableText.set_text_contents(node.get_editable_text_iface(), value)
text = Atspi.Text.get_text(
    node.get_text_iface(), 0, Atspi.Text.get_character_count(node.get_text_iface())
)
if not reading:
    assert text == value
print(
    json.dumps({"pid": pid, "name": name, "text": text, "input": "AT-SPI EditableText"})
)
