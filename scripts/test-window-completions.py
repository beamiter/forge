#!/usr/bin/env python3
"""Exercise window ID candidates and command boundaries in real completion engines.

Run from the repository root. Pass --binary target/debug/forge to check the
embedded scripts and saved-window inventory too. Bash and Zsh need pexpect.
"""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

SHELLS = ["bash", "zsh-source", "zsh-autoload", "fish", "pwsh"]


def test_cases(shell):
    # (input, expected candidate, should_complete, should_call_inventory)
    for option in ["--restore-window", "--inspect-window"]:
        yield f"forge {option} 17", "17-21", True, True
        yield f"forge {option}=17", f"{option}=17-21", True, True
    for separator in ["-e", "--execute", "--"]:
        for quote in ["", "'", '"']:
            prefix = f"forge {quote}{separator}{quote} echo"
            yield f"{prefix} --restore-window 17", "17-21", False, False
            yield f"{prefix} --inspect-window=17", "--inspect-window=17-21", False, False
            yield f"{prefix} --restore-tab=1 --restore-window 17", "17-21", False, False
    # Zsh's _arguments inserts an equals sign for this option's value.
    tab = "--restore-tab=" if shell.startswith("zsh-") else "--restore-tab"
    for window in ["--restore-window 17-21", "--restore-window=17-21"]:
        yield f"forge {window} --restore-t", tab, True, False
        yield f"forge {window} --restore-tab 1", "17-21", False, False
        yield f"forge {window} --restore-tab=1", "--restore-tab=17-21", False, False
    # PowerShell must return the typed number to prevent filename fallback.
    yield "forge --restore-tab 12", "12", shell == "pwsh", False
    yield "forge --restore-tab=12", "--restore-tab=12", shell == "pwsh", False
    for start in ["--restore-tab 1", "--restore-tab=1"]:
        yield f"forge {start} --restore-window 17", "17-21", True, True
        yield f"forge {start} --restore-window=17", "--restore-window=17-21", True, True
    yield "forge --list-windows --js", "--json", True, False
    yield "forge --list-windows --ids --js", "--json", False, False
    yield "forge --list-windows --ids", "--ids", True, False
    yield "forge --list-windows --json --ids", "--ids", False, False
    yield "forge --inspect-window 17-21 --json --lay", "--layouts", True, False
    yield "forge --json --inspect-window=17-21 --lay", "--layouts", True, False
    yield "forge --inspect-window 17-21 --lay", "--layouts", False, False
    yield "forge --list-windows --json --lay", "--layouts", False, False


def interactive(shell, cases, env, work, root):
    import pexpect
    bash = shell == "bash"
    args = ["--noprofile", "--norc", "-i"] if bash else ["-f", "-i"]
    child = pexpect.spawn("bash" if bash else "zsh", args, env=env,
                          cwd=str(work), encoding="utf-8", timeout=15, dimensions=(35, 200))
    child.delaybeforesend = 0.01
    if bash:
        setup = r"""source "$FORGE_COMPLETIONS/forge.bash"
_capture() { printf '%s\n' "$READLINE_LINE" > "$BOUNDARY_TMP/result"; READLINE_LINE=""; READLINE_POINT=0; }
bind -x '"\C-x\C-o":_capture'
"""
    else:
        setup = 'bindkey -e; autoload -Uz compinit; '
        if shell == "zsh-autoload":
            setup += 'fpath=("$FORGE_COMPLETIONS" $fpath); compinit -D -i\n'
        else:
            setup += 'compinit -D -i; source "$FORGE_COMPLETIONS/_forge"\n'
        setup += r"""_capture() { print -r -- "$BUFFER" > "$BOUNDARY_TMP/result"; BUFFER=""; zle accept-line; }
zle -N _capture; bindkey '^X^O' _capture
"""
    try:
        child.sendline(setup + 'echo PRO' + '"BE_READY"')
        child.expect(r"PROBE_READY\r?\n")
        for command, *_ in cases:
            result = root / "result"
            if result.exists():
                result.unlink()
            log = root / "calls"
            log.write_text("")
            child.send(command + "\t\x18\x0f")
            end = time.monotonic() + 10
            while not result.exists() or not result.stat().st_size:
                if time.monotonic() > end:
                    raise TimeoutError(f"{shell}: no completion result for {command!r}")
                # Drain redraws so long Zsh sessions cannot block on a full PTY.
                try:
                    child.read_nonblocking(4096, timeout=0.01)
                except pexpect.TIMEOUT:
                    pass
            # Completing an already typed option inserts only a trailing space.
            line = result.read_text().rstrip("\r\n")
            candidates = [] if line == command else [line.rstrip().split(" ")[-1]]
            yield candidates, log.read_text().splitlines()
    finally:
        child.close(force=True)


def batch(shell, cases, env, work, root):
    commands = [row[0] for row in cases]
    if shell == "fish":
        code = r"""
source "$FORGE_COMPLETIONS/forge.fish"
for cmd in $argv
    printf '' > "$BOUNDARY_TMP/calls"
    set -l values (complete -C "$cmd" | string split -f1 \t)
    printf '%s\t%s\n' "$(string join '|' -- $values)" "$(string join '|' < "$BOUNDARY_TMP/calls")"
end
"""
        args = ["fish", "--no-config", "-c", code, *commands]
    else:
        (root / "cases.json").write_text(json.dumps(commands))
        code = r"""
. "$env:FORGE_COMPLETIONS/forge.ps1"
$commands = Get-Content -Raw "$env:BOUNDARY_TMP/cases.json" | ConvertFrom-Json
$log = "$env:BOUNDARY_TMP/calls"
foreach ($cmd in $commands) {
    [IO.File]::WriteAllText($log, "")
    $rows = (TabExpansion2 $cmd $cmd.Length).CompletionMatches.CompletionText -join '|'
    $calls = [IO.File]::ReadAllLines($log) -join '|'
    [Console]::WriteLine($rows + [char]9 + $calls)
}
"""
        (root / "probe.ps1").write_text(code)
        args = ["pwsh", "-NoProfile", "-NonInteractive", "-File", str(root / "probe.ps1")]
    lines = subprocess.check_output(args, env=env, cwd=work, text=True, timeout=45).splitlines()
    if len(lines) != len(cases):
        raise RuntimeError(f"{shell}: returned {len(lines)} results for {len(cases)} cases")
    for line in lines:
        rows, calls = line.split("\t", 1)
        yield rows.split("|") if rows else [], calls.split("|") if calls else []


def verify(shell, folder, binary):
    cases = list(test_cases(shell))
    failed = 0
    with tempfile.TemporaryDirectory(prefix="forge-boundary-") as temp:
        root = Path(temp)
        work = root / "work"
        work.mkdir()
        (work / "12-report.log").touch()
        home = root / "home"
        home.mkdir()
        # Only the inventory command should ever run while pressing Tab.
        wrapper = root / "forge"
        wrapper.write_text(r"""#!/bin/sh
printf '%s\n' "$*" >> "$BOUNDARY_TMP/calls"
[ "$#" = 2 ] && [ "$1" = --list-windows ] && [ "$2" = --ids ] || exit 2
if [ -n "$TEST_FORGE_BIN" ]; then
    exec "$TEST_FORGE_BIN" "$@"
fi
printf '%s\n' 17-21 2-4-6 invalid 17-oops 17-1-2-3
""")
        wrapper.chmod(0o700)
        env = dict(os.environ, PATH=temp + os.pathsep + os.environ["PATH"],
                   TEST_FORGE_BIN=str(binary) if binary else "",
                   BOUNDARY_TMP=temp, FORGE_COMPLETIONS=str(folder), HOME=str(home),
                   TERM="xterm-256color", PS1="PROBE> ", ZDOTDIR=str(home), HISTFILE=os.devnull,
                   XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
                   XDG_DATA_HOME=str(home / "data"), XDG_STATE_HOME=str(home / "state"),
                   POWERSHELL_TELEMETRY_OPTOUT="1", POWERSHELL_UPDATECHECK="Off")
        if binary:
            kind = shell.split("-")[0]
            filename = {"bash": "forge.bash", "zsh": "_forge", "fish": "forge.fish",
                        "pwsh": "forge.ps1"}[kind]
            generated = subprocess.check_output(
                [binary, "--generate-completion", kind], env=env, timeout=15
            )
            if generated != (folder / filename).read_bytes():
                raise RuntimeError(f"{binary} embeds a different {filename}")
            windows = home / "config" / "forge" / "windows"
            windows.mkdir(parents=True)
            for name in ("17-21.state", "2-4-6.state", "17-22.active"):
                (windows / ("window-" + name)).write_text("tab=/tmp\n")
            (windows / "window-17-23.state").symlink_to("window-17-21.state")
            before = {p: p.lstat() for p in windows.iterdir()}
        probe = batch if shell in ("pwsh", "fish") else interactive
        results = list(probe(shell, cases, env, work, root))
        if binary and before != {p: p.lstat() for p in windows.iterdir()}:
            raise RuntimeError(f"{shell}: completion modified the saved windows")
        if len(results) != len(cases):
            raise RuntimeError(f"{shell}: missing results")
        for (command, value, expected, inventory), (rows, calls) in zip(cases, results):
            correct = (value in rows) == expected and bool(calls) == inventory
            correct &= all(call == "--list-windows --ids" for call in calls)
            if not correct:
                print(f"  FAIL {command!r}, candidates={rows!r}, calls={calls!r}")
                failed += 1
        print(f"{shell}: {len(cases) - failed}/{len(cases)} passed", flush=True)
    return failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, nargs="?", default=Path.cwd())
    parser.add_argument("--shell", choices=SHELLS, action="append")
    parser.add_argument("--binary", type=Path, help="Built Forge executable to use for queries")
    args = parser.parse_args()
    folder = args.repo.resolve() / "scripts" / "completions"
    if not (folder / "forge.bash").is_file():
        parser.error("provide the forge repository directory")
    selected = args.shell or SHELLS
    for name in selected:
        if not shutil.which(name.split("-")[0]):
            parser.error(f"{name} is not available on PATH")
    binary = args.binary.resolve() if args.binary else None
    failures = sum(verify(name, folder, binary) for name in selected)
    return int(failures != 0)


if __name__ == "__main__":
    raise SystemExit(main())
