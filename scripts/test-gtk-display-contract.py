#!/usr/bin/env python3
"""Exercise the actual GTK runner with fake children, never a display.

Checks shell orchestration only. A pass is NOT native GTK acceptance.
"""
import ast
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time

RUNNER = Path(__file__).with_name("test-gtk-display.sh")
DIAGNOSTIC = "ui::organism::tests::live_settings_reuse_body_preserve_focus_and_stop_disabled_timers"
CHAT = "block_view::blocks::tests::chat_pair_keeps_native_surfaces_and_gap_is_not_accumulated"
PALETTE_JUMP = "block_view::find::tests::a_failed_palette_vte_jump_rolls_back_its_partial_selection"
CONTEXT = "ui::workspace_context_ui::tests::rejected_context_paste_restores_field_and_material_buffers"
COMPOSER = "ui::ai_panel::tests::composer_limit_preserves_insert_iter_and_utf8_draft"
CONTEXT_QUEUE = "ui::workspace_context_ui::tests::pending_context_additions_preserve_order_capacity_and_cancellation"
A11Y = {
    DIAGNOSTIC,
    "ui::tasks_panel::tests::approval_details_are_paged_read_only_and_stale_controls_cannot_decide",
    "block_view::blocks::tests::long_context_uses_one_flexible_accessible_summary",
}
IME = {CONTEXT, CONTEXT_QUEUE, COMPOSER, "block_view::tests::native_ime_commit_cancel_and_independent_ptys",
       "block_view::tests::native_ime_send_button_preserves_composition",
       "block_view::tests::native_ime_initial_and_returning_stack_tab_keep_same_owner",
       "block_view::tests::native_ime_notebook_startup_and_return_use_production_focus_queues"}
FAKE_CHILD = r'''
import os, sys, time
name, args = os.path.basename(sys.argv[0]), sys.argv[1:]
e = os.environ
environment = {k: v for k, v in e.items() if k.startswith("XDG_") or k in
               ("G_DEBUG", "GTK_A11Y", "GTK_IM_MODULE", "RUST_TEST_THREADS", "GDK_BACKEND",
                "GSK_RENDERER", "LIBGL_ALWAYS_SOFTWARE", "NO_AT_BRIDGE")}

def record(command, argv):
    with open(e["CONTRACT_LOG"], "a") as log:
        # The private log is read once by the parent. Keep the short-lived
        # fixtures free of JSON and regular-expression imports.
        print({"command": command, "args": argv, "pid": os.getpid(), "env": environment}, file=log)

record(name, args)
if name == "timeout":
    # All three mock wrappers used exec without changing the environment.
    # Validate and record each invocation in the same process, then exec
    # the actual env/test executable (or the diagnostic debugger fixture).
    assert args[:2] == ["--signal=TERM", "--kill-after=10s"], args
    assert args[2] in ("120s", "240s") and args[3] == "dbus-run-session", args
    record(args[3], args[4:])
    args = args[4:]
    assert args[0].startswith("--config-file=") and args[1:3] == ["--", "xvfb-run"], args
    record(args[2], args[3:])
    args = args[3:]
    drag = "ui::sidebar_resize::tests::native_sidebar_drags_preserve_requests_and_input_focus"
    screen = "1600x900x24" if drag in args else "1280x800x24"
    assert args[:2] == ["--auto-servernum", f"--server-args=-screen 0 {screen} -nolisten tcp"], args
    os.execvp(args[2], args[2:])
elif name == "cargo":
    manifest = os.path.join(os.getcwd(), "target/vte-oracle/source/Cargo.toml")
    prefix = ["test", "--manifest-path", str(manifest), "--locked", "--features", "vte-oracle",
              "--lib", "--features", "shared-terminal"]
    assert args[:len(prefix)] == prefix, args
    args = args[len(prefix):]
    assert args == ["--no-run", "--message-format=json-render-diagnostics"], args
    import json
    if e["CONTRACT_MODE"] == "build-failure": sys.exit(41)
    binary = os.path.join(os.path.dirname(sys.argv[0]), "forge-lib-test")
    def artifact(path, kind="lib", package="forge"):
        print(json.dumps({"reason": "compiler-artifact", "executable": path,
                          "profile": {"test": True}, "target": {"name": package, "kind": [kind]}}))
    artifact("/unused/another-library", package="other")
    artifact("/unused/forge-binary", kind="bin")
    if e["CONTRACT_MODE"] != "missing-artifact":
        artifact(binary)
    if e["CONTRACT_MODE"] == "ambiguous-artifact":
        artifact(binary + "-other")
elif name == "forge-lib-test":
    with open(e["CONTRACT_TESTS"]) as inventory:
        tests = inventory.read().splitlines()
    if args == ["--ignored", "--list"]:
        if e["CONTRACT_MODE"] == "list-failure": sys.exit(31)
        for test in tests[:-1] if e["CONTRACT_MODE"] == "missing-test" else tests:
            print(test + ": test")
    else:
        assert args[1:] == ["--ignored", "--exact", "--nocapture"], args
        test = args[0]
        assert test in tests
        if e["CONTRACT_MODE"].startswith("cancel-") and test == tests[0]:
            open(e["CONTRACT_READY"], "a").close()
            deadline = time.monotonic() + 10
            while not os.path.exists(e["CONTRACT_RELEASE"]):
                assert time.monotonic() < deadline, "contract parent did not release child"
                time.sleep(.01)
        failures = dict(line.rsplit("=", 1) for line in e["CONTRACT_FAILURES"].splitlines())
        sys.exit(int(failures.get(test, 0)))
elif name == "gdb":
    if args == ["--version"]: print("fake gdb")
    else: sys.exit(7)
elif name in ("git", "sha256sum"):
    print("fake identity only")
else:
    raise AssertionError("Unexpected fake child " + name)
'''


def main():
    source = RUNNER.read_text()
    tests = re.search(r"^tests=\(\n(.*?)\n\)", source, re.M | re.S).group(1).split()
    assert len(tests) == len(set(tests)) and {CHAT, PALETTE_JUMP, DIAGNOSTIC, *A11Y, *IME}.issubset(tests)
    bash = shutil.which("bash")
    with tempfile.TemporaryDirectory(prefix="forge-gtk-contract-") as directory:
        root = Path(directory)
        bindir = root / "bin"
        bindir.mkdir()
        (root / "scripts").mkdir()
        runner = root / "scripts" / RUNNER.name
        runner.write_text(source)
        source_root = RUNNER.resolve().parents[1]
        oracle = Path("tools/vte-oracle")
        (root / oracle).mkdir(parents=True)
        for relative in (Path("Cargo.toml"), Path("Cargo.lock"), oracle / "run.py", oracle / "lock-packages.toml"):
            shutil.copyfile(source_root / relative, root / relative)
        policy = root / "share/dbus-1/session.conf"
        policy.parent.mkdir(parents=True)
        policy.write_text("fake policy: never starts a daemon\n")
        # Closed PATH: no real Cargo/display/debugger can be used accidentally.
        for command in ("dirname", "mktemp", "mkdir", "chmod", "rm", "grep", "tee", "cat", "env", "cp", "ln"):
            (bindir / command).symlink_to(shutil.which(command))
        # The real oracle also uses only the standard library. Retain its
        # argv and process identity without importing user site hooks.
        python = bindir / "python3"
        python.write_text(f'#!{bash}\nexec {shlex.quote(sys.executable)} -S "$@"\n')
        python.chmod(0o755)
        fake_commands = ("cargo", "forge-lib-test", "dbus-run-session", "dbus-daemon", "xvfb-run", "xdotool",
                         "timeout", "gdb", "git", "sha256sum")
        for command in fake_commands:
            child = bindir / command
            # Each display case execs several of these stdlib-only fixtures.
            # Do not run arbitrary site initialization thousands of times.
            child.write_text(f"#!{sys.executable} -S\n" + FAKE_CHILD)
            child.chmod(0o755)
        inventory = root / "tests.txt"
        inventory.write_text("\n".join(tests))
        env = dict(os.environ)
        for key in ("BASH_ENV", "FORGE_NATIVE_CRASH_DIAGNOSTICS", "GTK_PAINT_DIAGNOSTICS_DIR"):
            env.pop(key, None)
        env.update(PATH=str(bindir), TMPDIR=str(root), GTK_IM_MODULE="inherited", G_DEBUG="gc-friendly",
                   CONTRACT_TESTS=str(inventory), GTK_PAINT_DIAGNOSTICS_DIR=str(root / "diagnostics"))
        cases = [
            ("success", {}, 0),
            ("early-failure", {tests[0]: 17}, 17),
            ("multiple-failures", {tests[0]: 17, CHAT: 23, tests[-1]: 29}, 17),
            ("child-timeout", {tests[0]: 124}, 124),
            ("child-signal", {tests[0]: 143}, 143),
            ("diagnostic", {DIAGNOSTIC: 53}, 53),
            ("focused", {}, 0),
            ("copy-fallback", {}, 0),
            ("unknown", {}, 1),
            ("duplicate", {}, 1),
            ("build-failure", {}, 41),
            ("missing-artifact", {}, 1),
            ("ambiguous-artifact", {}, 1),
            ("list-failure", {}, 31),
            ("missing-test", {}, 1),
            ("cancel-INT", {}, -signal.SIGINT),
            ("cancel-TERM", {}, -signal.SIGTERM),
            ("missing-wrapper", {}, 1),
        ]
        for mode, failures, status in cases:
            log = root / f"{mode}.log"
            ready, release = root / f"{mode}.ready", root / f"{mode}.release"
            if mode == "missing-wrapper": (bindir / "xvfb-run").unlink()
            if mode == "copy-fallback":
                (bindir / "ln").unlink()
                (bindir / "ln").symlink_to(shutil.which("false"))
            run_env = {**env, "CONTRACT_MODE": mode, "CONTRACT_LOG": str(log),
                       "CONTRACT_FAILURES": "\n".join(f"{k}={v}" for k, v in failures.items()),
                       "CONTRACT_READY": str(ready),
                       "CONTRACT_RELEASE": str(release),
                       "FORGE_NATIVE_CRASH_DIAGNOSTICS": "1" if mode == "diagnostic" else "0"}
            requested = {"focused": [CHAT, PALETTE_JUMP, tests[0]], "copy-fallback": [CHAT],
                         "unknown": [CHAT, "unknown::test"],
                         "duplicate": [CHAT, CHAT], "missing-test": [CHAT]}.get(mode, [])
            if mode == "focused":
                run_env.pop("GTK_IM_MODULE", None)
            process = subprocess.Popen([bash, str(runner), *requested], env=run_env, text=True,
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                if mode.startswith("cancel-"):
                    deadline = time.monotonic() + 10
                    while not ready.exists():
                        if process.poll() is not None or time.monotonic() >= deadline:
                            raise AssertionError("first test did not start")
                        time.sleep(.01)
                    # Terminal cancellation reaches the whole foreground group.
                    # Do not release the stalled child: cancellation itself must
                    # terminate it promptly and must not start another case.
                    os.killpg(process.pid, signal.SIGINT if mode == "cancel-INT" else signal.SIGTERM)
                stdout, stderr = process.communicate(timeout=3 if mode.startswith("cancel-") else 90)
            except BaseException:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.communicate()
                raise
            output = stdout + stderr
            if mode == "copy-fallback":
                (bindir / "ln").unlink()
                (bindir / "ln").symlink_to(shutil.which("ln"))
            assert process.returncode == status, (mode, process.returncode, output)
            records = [ast.literal_eval(line) for line in log.read_text().splitlines()] if log.exists() else []
            builds = [r for r in records if r["command"] == "cargo"]
            assert len(builds) == (0 if mode == "missing-wrapper" else 1), mode
            calls = [r for r in records if r["command"] == "forge-lib-test" and "--list" not in r["args"]]
            if mode.startswith("cancel-"):
                assert len(calls) == 1 and "GTK display regressions passed:" not in output, (mode, output)
            elif mode in ("list-failure", "missing-test", "missing-wrapper", "build-failure",
                          "missing-artifact", "ambiguous-artifact", "duplicate", "unknown"):
                assert not calls and "GTK display regressions passed:" not in output, (mode, output)
            else:
                selected = requested or tests
                assert [r["args"][0] for r in calls] == selected, mode
                assert len({r["pid"] for r in calls}) == len(selected), mode
                deadlines = [r for r in records if r["command"] == "timeout"]
                assert sum(r["args"][2] == "120s" for r in deadlines) == len(selected), mode
                assert sum(r["args"][2] == "240s" for r in deadlines) == (mode == "diagnostic"), mode
                for call, test in zip(calls, selected):
                    for key, value in {"G_DEBUG": "gc-friendly,fatal-warnings" if test in {CONTEXT, CONTEXT_QUEUE, COMPOSER} else "gc-friendly",
                                       "GTK_A11Y": "test" if test in A11Y else "none",
                                       "GTK_IM_MODULE": "simple" if test in IME else run_env.get("GTK_IM_MODULE"),
                                       "RUST_TEST_THREADS": "1", "GDK_BACKEND": "x11",
                                       "GSK_RENDERER": "cairo", "LIBGL_ALWAYS_SOFTWARE": "1",
                                       "NO_AT_BRIDGE": "1"}.items():
                        assert call["env"].get(key) == value, (mode, test, key)
                assert f"GTK display regressions passed: {len(selected)-len(failures)}/{len(selected)}." in output, mode
                for name, code in failures.items():
                    assert f"  {name} (exit {code})" in output, (mode, output)
                if mode == "diagnostic":
                    assert "diagnostic replay exit status: 7; original status remains: 53" in output, output
                    assert sum(r["command"] == "gdb" and "--batch" in r["args"] for r in records) == 1
                if not failures:
                    assert "Failed GTK display regressions" not in output
            if not mode.startswith("cancel-"):
                assert not list(bindir.glob(".gtk-display.*")), mode
            # Preserve the original shell's signal semantics. EXIT cleanup is
            # asserted for every ordinary result, not promised for SIGTERM.
            for record in records if not mode.startswith("cancel-") else []:
                for key in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"):
                    assert not Path(record["env"][key]).exists(), (mode, "XDG cleanup", key)
            print(f"PASS: fake-command GTK runner contract: {mode}")
    print(f"{len(cases)} scenarios, {len(tests)} registered cases; no native GUI execution.")


if __name__ == "__main__":
    main()
