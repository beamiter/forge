#!/usr/bin/env python3
"""Real private GTK plan authoring and exact coordinator IPC witness."""

import argparse
import json
import os
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace

p = argparse.ArgumentParser(description=__doc__)
for name in ("binary", "daemon", "wm", "core-source", "coordinator-source", "output"):
    p.add_argument("--" + name, type=Path, required=True)
p.add_argument("--app", choices=("anvil", "forge"), default="forge")
a = p.parse_args()
a.output.mkdir(mode=0o700, parents=True, exist_ok=False)
sys.dont_write_bytecode = True
sys.path.insert(0, str(a.coordinator_source / "tests"))
from native_windows import NativeSession, edit_setting
from native_eva_work_card import configure_provider
from native_eva_graphical_api import wire_frames

creation = a.core_source / "tests/terminal-family/eva-draft/creation"
sys.path.insert(0, str(creation))
from gtk_ui import GtkCreationUI, configure_session, start_accessibility

support = runpy.run_path(str(creation.parent / "native.py"))
wait = support["wait_for"]
session = support["private_session_type"](NativeSession, edit_setting)(
    SimpleNamespace(
        host=[(a.app, a.binary)],
        daemon=a.daemon,
        wm=a.wm,
        shell=None,
        renderer="cairo",
        compositor="glx",
        screen="1600x1050",
        frame_sync=True,
        task_canvas=False,
        performance_run=True,
        aether_fixtures=None,
    )
)
report = {"passed": False, "scope": __doc__, "binaries": session.binary_hashes}
try:
    configure_session(session, a.app)
    requests = configure_provider(session)
    session.start_display()
    start_accessibility(session)
    wire = a.output / "coordinator-ipc.strace"
    session.daemon = session.launch(
        "daemon",
        [
            "/usr/bin/strace",
            "-f",
            "-yy",
            "-s",
            "65536",
            "-e",
            "trace=recvfrom,sendto,read,write",
            "-o",
            str(wire),
            str(session.binaries["jcompaniond"]),
            str(requests.parent),
        ],
    )
    wait("coordinator listener", (session.root / "eva.sock").is_socket)
    session.launch_host(0, instance="original")
    ui = GtkCreationUI(session, a.app, instance="original")
    if a.app == "anvil":

        def current_failure_status():
            node = ui._visible("Failed", role="label")
            return {
                "label": node["name"],
                "role": node["role"],
                "observed_exit_code": None,
            }

        ui._source_failure_status = current_failure_status

    repo = session.root / "project"
    repo.mkdir(mode=0o700)
    ui.run_failed_command(repo, profile=requests.parent)
    ui.wait_failed_fact(requests.parent)
    ui.open_work_card()

    def activate(name):
        node = wait(
            "enabled " + name,
            lambda: (
                found
                if (found := ui._probe({"name": name, "kind": "button"}))
                and found.get("sensitive")
                else None
            ),
        )
        ui._click(node, label="activate_" + name)

    def text(name, value):
        ui._assert_live()
        ui._visible(name, kind="editable")
        result = session.command(
            "/usr/bin/python3",
            str(Path(__file__).with_name("gtk-plan-editor.py")),
            str(ui.pid),
            name,
            value,
            timeout=10,
            check=False,
        )
        assert result.returncode == 0, result.stderr
        observed = json.loads(result.stdout)
        assert (
            observed["pid"] == ui.pid
            and observed["name"] == name
            and observed["text"] == value
        )

    activate("Memory and appearance")
    activate("Memory · inspect / propose / review")
    text("Eva project scope ID", f"{a.app}-plan-native-fixture")
    activate("Assign named project to current pane context")
    activate("Project plans")
    activate("Refresh plans")
    activate("Author a plan")
    text("Plan task ID", "build")
    text("Plan task goal", "Build the reviewed fixture")
    activate("Add task")
    text("Plan task ID", "verify")
    text("Plan task goal", "Verify the reviewed fixture")
    text("Plan dependencies", "build")
    activate("Add task")
    activate("Save plan")
    wait(
        "saved plan frame",
        lambda: any(
            frame.get("type") == "plan_result" and frame.get("status") == "plan_saved"
            for _, _, frame in wire_frames(
                wire.read_text(errors="replace").splitlines()
            )
        ),
    )
    activate("Review plan")
    wait(
        "visible reviewed two-node graph",
        lambda: any(
            "build · ready" in node.get("name", "")
            and "verify ·" in node.get("name", "")
            and "Depends on build" in node.get("name", "")
            for node in ui._probe_state({})["nodes"]
        ),
    )
    frames = [
        frame
        for _, _, frame in wire_frames(wire.read_text(errors="replace").splitlines())
    ]
    creates = [frame for frame in frames if frame.get("type") == "plan_create"]
    assert len(creates) == 1
    graph = json.loads(creates[0]["plan_json"])
    assert [node["id"] for node in graph["tasks"]] == ["build", "verify"]
    assert graph["tasks"][1]["dependencies"] == ["build"]
    assert creates[0]["context"]["project_id"] == f"{a.app}-plan-native-fixture"
    assert not requests.exists() or not requests.read_text().strip()
    session.command("import", "-window", "root", str(a.output / "reviewed-plan.png"))
    report.update(
        passed=True,
        project_id=creates[0]["context"]["project_id"],
        provider_requests=0,
        app=a.app,
        visible_review=True,
        graph=graph,
    )
    (a.output / "plan-ipc.json").write_text(json.dumps(creates[0], indent=2) + "\n")
except Exception as error:
    report["error"] = repr(error)
    if "ui" in globals():
        ui.screenshot("failure")
    raise
finally:
    session.close()
    (a.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
