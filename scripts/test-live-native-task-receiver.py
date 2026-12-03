#!/usr/bin/python3
"""Inspect an official fake-Codex approval in a native GTK receiver.

The default receiver is Forge. Use --app anvil or FORGE_NATIVE_RECEIVER_APP=anvil
with an exact Anvil binary to exercise the same lease and approval checks.

Use this executable with Aether's --native-device-runner seam. The four
FORGE_NATIVE_RECEIVER_* environment defaults let that seam pass its original
three arguments while keeping receiver inputs explicit. CLI flags override the
defaults. The output directory must be new.
"""

import argparse
import ast
import hashlib
import json
import os
from pathlib import Path
import signal
import shutil
import socket
import subprocess
import sys
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument(
    "--app",
    choices=("forge", "anvil"),
    default=os.environ.get("FORGE_NATIVE_RECEIVER_APP", "forge"),
    help="GTK receiver application (FORGE_NATIVE_RECEIVER_APP, default forge)",
)
parser.add_argument(
    "--binary",
    type=Path,
    default=os.environ.get("FORGE_NATIVE_RECEIVER_BINARY"),
    required="FORGE_NATIVE_RECEIVER_BINARY" not in os.environ,
    help="exact GTK receiver executable (FORGE_NATIVE_RECEIVER_BINARY)",
)
parser.add_argument(
    "--sha256",
    default=os.environ.get("FORGE_NATIVE_RECEIVER_SHA256"),
    required="FORGE_NATIVE_RECEIVER_SHA256" not in os.environ,
    help="expected receiver executable SHA-256 (FORGE_NATIVE_RECEIVER_SHA256)",
)
parser.add_argument(
    "--gtk-probe",
    type=Path,
    default=os.environ.get("FORGE_NATIVE_RECEIVER_GTK_PROBE"),
    required="FORGE_NATIVE_RECEIVER_GTK_PROBE" not in os.environ,
    help="frozen jterm_core gtk_ui.py (FORGE_NATIVE_RECEIVER_GTK_PROBE)",
)
parser.add_argument(
    "--output",
    type=Path,
    default=os.environ.get("FORGE_NATIVE_RECEIVER_OUTPUT"),
    required="FORGE_NATIVE_RECEIVER_OUTPUT" not in os.environ,
    help="new private evidence directory (FORGE_NATIVE_RECEIVER_OUTPUT)",
)
parser.add_argument(
    "aether_binary",
    type=Path,
    help="source executable passed by the official fixture seam",
)
parser.add_argument("workspace_state", type=Path)
parser.add_argument("conversation", help="exact source Workspace conversation")
args = parser.parse_args()
assert args.app in ("forge", "anvil")
RECEIVER = args.binary.resolve(strict=True)
close_confirm = {"forge": "Close Window", "anvil": "Close"}[args.app]
PROBE = args.gtk_probe.resolve(strict=True)
assert PROBE.name == "gtk_ui.py" and (PROBE.parent / "rust_ui.py").is_file()
actual_sha256 = hashlib.sha256(RECEIVER.read_bytes()).hexdigest()
assert actual_sha256 == args.sha256, "receiver binary differs from the frozen cohort"
assert args.aether_binary.is_file()
conversation = args.conversation
workspace = args.workspace_state.resolve(strict=True)
official = workspace.parent
assert official.name.startswith("aether-native-two-")
assert official.stat().st_uid == os.geteuid() and not official.stat().st_mode & 0o077
assert Path(os.environ["CODEX_HOME"]).resolve().is_relative_to(official)
auth = json.loads((Path(os.environ["CODEX_HOME"]) / "auth.json").read_text())
assert auth["tokens"]["access_token"] == "native-fixture-placeholder"
display = os.environ["DISPLAY"]
assert display.startswith(":") and os.environ.get("XAUTHORITY")
root = args.output.resolve()
root.mkdir(mode=0o700, parents=False, exist_ok=False)
runtime = Path(tempfile.mkdtemp(prefix=args.app + "-native-", dir="/tmp"))
report = {
    "passed": False,
    "scope": "same live fake-Codex approval observed in a separate native GUI",
    "root": str(root),
    "runtime": str(runtime),
    "conversation": conversation,
    "receiver_app": args.app,
    args.app + "_binary": str(RECEIVER),
    args.app + "_sha256": actual_sha256,
    "gtk_probe": {
        "path": str(PROBE),
        "sha256": hashlib.sha256(PROBE.read_bytes()).hexdigest(),
    },
    "source_binary": {
        "path": str(args.aether_binary.resolve()),
        "sha256": hashlib.sha256(args.aether_binary.read_bytes()).hexdigest(),
    },
    "receiver_script_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
}
children = []
app = None
witness_control = None


def command(*argv, check=True, timeout=5):
    return subprocess.run(
        argv,
        env=env,
        cwd=root,
        capture_output=True,
        text=True,
        check=check,
        timeout=timeout,
    )


def wait(label, callback, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = callback()
        if value:
            return value
        if app is not None and app.poll() is not None:
            raise RuntimeError(f"{args.app.title()} exited while waiting for {label}")
        time.sleep(0.1)
    raise RuntimeError("Timed out waiting for " + label)


def wire_reply(value):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(5)
        stream.connect(str(workspace / "run/host.sock"))
        stream.sendall(
            json.dumps({"Command": {"version": 2, "command": value}}).encode() + b"\n"
        )
        with stream.makefile("rb") as reader:
            reply = json.loads(reader.readline(12 * 1024 * 1024 + 1))
    return reply["Reply"]


def request(value):
    reply = wire_reply(value)
    assert "Ok" in reply, reply
    return reply["Ok"]


def snapshot():
    return request({"InspectNative": {"id": conversation}})["Native"]["snapshot"]


def probe(query):
    result = command(
        "/usr/bin/python3",
        "-B",
        str(PROBE),
        "--probe",
        str(app.pid),
        json.dumps(query),
        timeout=15,
    )
    return json.loads(result.stdout)


def button(name):
    matches = probe({"name": name, "kind": "button"})["nodes"]
    assert len(matches) <= 1, (name, matches)
    return matches[0] if matches and matches[0]["sensitive"] else None


def activate(name):
    wait(name, lambda: button(name))
    receipt = probe({"name": name, "kind": "button", "request_activate": True})
    assert receipt["activated"], receipt
    report.setdefault("actions", []).append(
        {"control": name, "native_activation": True}
    )


env = {
    k: v
    for k, v in os.environ.items()
    if k in ("DISPLAY", "XAUTHORITY", "PATH", "CODEX_HOME", "JTERM_WORKSPACE_STATE_DIR")
}
for key in (
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
):
    path = runtime / key.lower()
    path.mkdir(mode=0o700)
    env[key] = str(path)
env["XDG_RUNTIME_DIR"] = str(runtime)
env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=" + str(runtime / "bus")
env.update(
    GDK_BACKEND="x11",
    GSK_RENDERER="cairo",
    GTK_A11Y="atspi",
    GTK_IM_MODULE="simple",
    GTK_USE_PORTAL="0",
    LIBGL_ALWAYS_SOFTWARE="1",
    EVA_COMPANION_MODE="off",
    GSETTINGS_BACKEND="memory",
    GIO_USE_VFS="local",
    NO_AT_BRIDGE="0",
    LC_ALL="C.UTF-8",
    ENV="/dev/null",
    BASH_ENV="/dev/null",
)
config = Path(env["XDG_CONFIG_HOME"]) / args.app / "config.toml"
config.parent.mkdir(mode=0o700)
config.write_text(
    'shell = "/bin/sh"\nagent_tasks_enabled = true\nai_enabled = true\nai_share_command_context = true\neva_companion_enabled = false\njsh_update_check = "never"\n'
)
config.chmod(0o600)
shutil.copy2(config, root / "configuration.toml")


def interrupted(signum, frame):
    raise InterruptedError("receiver supervision requested cleanup")


signal.signal(signal.SIGTERM, interrupted)
try:
    before = snapshot()
    report["before"] = {
        "task": before["task"]["id"],
        "incarnation": before["incarnation"],
        "sequence": before["sequence"],
    }
    assert before["task"]["title"] == "Isolated native approval fixture"
    assert Path(before["task"]["repo_root"]).resolve().is_relative_to(official)
    assert (
        Path(before["source_profile"]).resolve()
        == Path(os.environ["CODEX_HOME"]).resolve()
    )
    pending = before["view"]["pending_approvals"]
    assert len(pending) == 1 and before["live"], before
    starts = (official / "native-provider-starts").read_bytes()
    report["original_provider_launch"] = json.loads(starts.splitlines()[0])
    assert len(starts.splitlines()) == 1
    with (root / "dbus.log").open("wb") as log:
        bus = subprocess.Popen(
            [
                "dbus-daemon",
                "--session",
                "--nofork",
                "--address=" + env["DBUS_SESSION_BUS_ADDRESS"],
            ],
            env=env,
            cwd=root,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
        children.append(bus)
    wait("private DBus socket", lambda: (runtime / "bus").is_socket())
    with (root / "accessibility.log").open("wb") as log:
        accessibility = subprocess.Popen(
            ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"],
            env=env,
            cwd=root,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
        children.append(accessibility)

    def accessibility_address():
        response = command(
            "gdbus",
            "call",
            "--session",
            "--dest",
            "org.a11y.Bus",
            "--object-path",
            "/org/a11y/bus",
            "--method",
            "org.a11y.Bus.GetAddress",
            check=False,
        )
        return (
            ast.literal_eval(response.stdout)[0] if response.returncode == 0 else None
        )

    env["AT_SPI_BUS_ADDRESS"] = wait("private accessibility bus", accessibility_address)
    with (root / (args.app + ".log")).open("wb") as log:
        app = subprocess.Popen(
            [str(RECEIVER), "--config", str(config), "--no-restore"],
            env=env,
            cwd=root,
            stdout=log,
            stderr=log,
            start_new_session=True,
        )
        children.append(app)

    def window():
        response = command(
            "xdotool", "search", "--onlyvisible", "--pid", str(app.pid), check=False
        )
        values = response.stdout.splitlines()
        return values[0] if len(values) == 1 else None

    xid = wait("owned GTK native window", window)
    command("xdotool", "windowsize", xid, "1590", "1040")
    command("xdotool", "windowmove", xid, "0", "0")
    time.sleep(0.4)
    report["pid"], report["window"] = app.pid, xid
    assert Path(f"/proc/{app.pid}/exe").samefile(RECEIVER)
    wait(
        "owned accessibility app",
        lambda: probe({"name": "Agent Tasks", "kind": "button"})["application_found"],
    )
    (root / "initial.json").write_text(
        json.dumps(probe({"name": "Agent Tasks", "kind": "button"}), indent=2)
    )
    activate("Agent Tasks")
    wait("native task panel", lambda: button("Close Tasks panel"))
    (root / "panel.json").write_text(
        json.dumps(
            probe({"name": "Isolated native approval fixture", "role": "label"}),
            indent=2,
        )
    )
    from PIL import Image, ImageOps

    sys.path.insert(0, str(PROBE.parent))
    from rust_ui import phrase_boxes, unique_box

    image_path = root / "panel.png"
    processed = root / "panel-ocr.png"
    command("import", "-window", xid, str(image_path))
    with Image.open(image_path) as image:
        width, height = image.size
        gray = ImageOps.autocontrast(ImageOps.invert(ImageOps.grayscale(image)))
        gray.resize((width * 2, height * 2)).save(processed)
    tsv = command(
        "tesseract",
        str(processed),
        "stdout",
        "--psm",
        "11",
        "-c",
        "tessedit_create_tsv=1",
    ).stdout
    (root / "panel.tsv").write_text(tsv)
    panel_labels = probe({"name": "Isolated native approval fixture", "role": "label"})[
        "nodes"
    ]
    assert panel_labels
    task_label = max(panel_labels, key=lambda node: node["bounds"]["x"])
    label_left = task_label["bounds"]["x"]
    boxes = [
        box
        for box in phrase_boxes(tsv, "Isolated native approval fixture")
        if box[0] >= label_left - 24
    ]
    box = unique_box(boxes, width, height)
    assert box, "the exact rendered task-panel title was not unique"
    command("xdotool", "windowfocus", xid)
    command(
        "xdotool",
        "mousemove",
        "--window",
        xid,
        str(round((box[0] + box[2]) / 2)),
        str(round((box[1] + box[3]) / 2)),
        "click",
        "1",
    )
    wait("exact native approval", lambda: button("Approve") and button("Deny"))
    view = probe({"name": "run: printf fixture-only", "role": "label"})
    (root / "approval.json").write_text(json.dumps(view, ensure_ascii=False, indent=2))
    strings = "\n".join(n["name"] for n in view["nodes"])
    assert "printf fixture-only" in strings, strings
    command("import", "-window", xid, str(root / "approval.png"))
    after = snapshot()
    assert (
        after["task"]["id"] == before["task"]["id"]
        and after["incarnation"] == before["incarnation"]
    )
    assert after["view"]["pending_approvals"] == pending
    assert (official / "native-provider-starts").read_bytes() == starts
    assert not (official / "native-approval-receipts").exists()
    competing = wire_reply(
        {
            "AttachNative": {
                "id": conversation,
                "incarnation": before["incarnation"],
                "view": "private-forge-competing-view",
            }
        }
    )
    if "Ok" in competing:
        witness_control = competing["Ok"]["Native"].get("control")
    assert "another live view" in competing.get("Err", "").lower(), competing
    report["native_receiver_holds_control"] = True
    activate("Close Tasks panel")
    wait("task controls closed", lambda: button("Approve") is None)
    report.update(
        pending_approval_unchanged=True,
        provider_starts=1,
        provider_decisions=0,
        native_panel_closed=True,
    )

    # A temporary read controller can attach only after the native panel
    # released its lease. It is immediately detached without a task action.
    def detached_control():
        try:
            return request(
                {
                    "AttachNative": {
                        "id": conversation,
                        "incarnation": before["incarnation"],
                        "view": "private-forge-detach-witness",
                    }
                }
            )["Native"]
        except AssertionError:
            return None

    detached = wait("authoritative native panel detach", detached_control)
    witness_control = detached["control"]
    assert detached["snapshot"]["live"]
    assert detached["snapshot"]["view"]["pending_approvals"] == pending
    assert detached["control"]
    assert request({"DetachNative": {"control": witness_control}}) == "Ack"
    witness_control = None
    report["native_lease_released_before_receiver_exit"] = True
    activate("Close window")
    wait("own local shell close review", lambda: button(close_confirm))
    close_body = {
        "forge": "The following panes have running work or unverified shell activity:\n\n~ — Pane 1: Shell is not at a verified empty prompt\n\nClosing will terminate them.",
        "anvil": "Running work or unverified shell activity remains here:\n\n~ — Shell is not at a verified empty prompt\n\nClose anyway?",
    }[args.app]
    review = probe({"name": close_body, "role": "label"})
    assert len(review["nodes"]) == 1, review
    (root / "receiver-close-review.json").write_text(
        json.dumps(review, ensure_ascii=False, indent=2)
    )
    activate(close_confirm)
    app.wait(timeout=8)
    assert app.returncode == 0, app.returncode
    retained = snapshot()
    assert retained["live"] and retained["view"]["pending_approvals"] == pending
    assert (official / "native-provider-starts").read_bytes() == starts
    report["receiver_graceful_exit"] = True
    report["gui_cleanup"] = (
        "ordinary native Close window action after verified task detach"
    )
    report["task_live_after_receiver_cleanup"] = True
    report["passed"] = True
except BaseException as error:
    report["error"] = repr(error)
    if app is not None and app.poll() is None:
        try:
            (root / "failure.json").write_text(
                json.dumps(probe({}), ensure_ascii=False, indent=2)
            )
            command("import", "-window", "root", str(root / "failure.png"))
        except Exception:
            pass
    raise
finally:
    # Complete owned cleanup even if a second supervision signal arrives.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    if witness_control is not None:
        try:
            request({"DetachNative": {"control": witness_control}})
            report["witness_control_released_during_cleanup"] = True
        except (OSError, KeyError, AssertionError, ValueError) as error:
            report["witness_control_cleanup_error"] = str(error)
    for child in reversed(children):
        if child.poll() is None:
            if child is app:
                report["forced_gui_cleanup"] = True
            os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()
    shutil.rmtree(runtime)
    report["private_runtime_removed"] = True
    (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(
        json.dumps({"passed": report["passed"], "report": str(root / "report.json")}),
        flush=True,
    )
