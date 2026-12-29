#!/usr/bin/env python3
"""Exercise Find, Quick Select and keyboard focus on native shared terminals."""
import argparse
from contextlib import contextmanager
import ctypes
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from native import Atspi, accessible_text, application_nodes, first_named, start_accessibility, wait_for
from native_jsh import application as native_application, pty_columns, window_for, xdotool


@contextmanager
def hold_x11_display():
    """Keep one X11 client connected across the fixture’s app restarts."""
    x11 = ctypes.CDLL('libX11.so.6')
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    x11.XCloseDisplay.restype = ctypes.c_int
    display = x11.XOpenDisplay(None)
    if not display:
        raise RuntimeError('Could not open the X11 test display')
    try:
        yield
    finally:
        if x11.XCloseDisplay(display) != 0:
            raise RuntimeError('Could not close the X11 test display')


@contextmanager
def application(binary, config, environment, log_path, restore, launch_args=()):
    # The GUI otherwise starts a detached workspace host that outlives the
    # temporary fixture. Own it here and reap it after the GUI, even on failure.
    # Keep the state path under 70 bytes so jterm puts its socket inside it.
    with tempfile.TemporaryDirectory(prefix='forge-ws-', dir='/tmp') as state:
        env = dict(environment, JTERM_WORKSPACE_STATE_DIR=state)
        endpoint = Path(state) / 'run/host.sock'
        with subprocess.Popen([binary, '--jterm-session-host'], cwd=config.parent, env=env,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL) as host:
            def ready():
                if host.poll() is not None:
                    raise RuntimeError(f'Fixture session host exited with {host.returncode}')
                return endpoint.is_socket()

            try:
                wait_for('private session host', ready)
                with native_application(binary, config, env, log_path, restore, launch_args) as process:
                    yield process
            finally:
                host.terminate()
                try:
                    host.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    host.kill()


SHELL = r"""#!/usr/bin/python3
import os
from pathlib import Path
import sys
import time
import tty

root = Path(__file__).parent
(root / 'leader').write_text(str(os.getpid()))
tty.setraw(0)

def emit(text):
    os.write(1, text)

def wait_for_trigger(name):
    # Never manufacture a new match while the driver is still checking the
    # previous state. Its individual UI actions have their own timeouts.
    trigger = root / name
    deadline = time.monotonic() + 120
    while not trigger.exists():
        if time.monotonic() >= deadline:
            raise SystemExit(f'No test driver signal: {name}')
        time.sleep(0.01)

if root.name in ('unified', 'vte'):
    emit(b'shared-find-probe archived\r\n')
    for row in range(90):
        emit(f'{row}\r\n'.encode())
        if row == 44 and (root / 'extra-history-match').exists():
            emit(b'shared-find-probe backup\r\n')
    if (root / 'defer-live-match').exists():
        emit(b'ready-before-narrow-resize\r\n')
        wait_for_trigger('publish-live-match')
    emit(b'shared-find-probe live\r\n')
else:
    emit(b'\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;C;cmdline_url=previous\x07')
    emit(b'shared-find-probe finished\r\n')
    emit(b'\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;C;cmdline_url=current\x07')
    emit(b'shared-find-probe live\r\n')
    wait_for_trigger('enter-alternate')
    emit(b'\x1b[?1049hfull-screen-find-probe\r\n')
    (root / 'alternate-input').write_bytes(os.read(0, 1))
    emit(b'\x1b[?1049l\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07')
if root.name == 'vte':
    wait_for_trigger('extra-output')
    emit(b'shared-find-probe updated\r\n')
    (root / 'ordinary-input').write_bytes(os.read(0, 1))
    time.sleep(30)
else:
    sys.stdin.read(1)
"""

TAB_SHELL = r"""#!/usr/bin/python3
import os
from pathlib import Path
import select
import tty

root = Path(__file__).parent
tty.setraw(0)
pid = os.getpid()
ordinary = not any(root.glob('leader-*'))
(root / f'leader-{pid}').touch()
os.write(1, f'tab-find-probe-first-{pid}\r\ntab-find-probe-second-{pid}\r\n'.encode())
if not ordinary:
    os.write(1, f'tab-find-probe-third-{pid}\r\n'.encode())
with (root / f'input-{pid}').open('ab', buffering=0) as receipt:
    while not (root / f'exit-{pid}').exists():
        if select.select([0], [], [], 0.025)[0]:
            data = os.read(0, 4096)
            if not data:
                break
            receipt.write(data)
"""


def type_query(query):
    xdotool('type', '--clearmodifiers', '--delay', '2', '--', query)


def visible_status(pid):
    return [node for node in application_nodes(pid)
            if node.get_state_set().contains(Atspi.StateType.SHOWING)
            and node.get_role() == Atspi.Role.STATUS_BAR]


def has_status(pid, expected):
    # GTK 4.14 can expose a status label only through AT-SPI Text.
    return any(node.get_name() == expected
               or (node.get_text_iface() and accessible_text(node) == expected)
               for node in visible_status(pid))


def roundtrip_field_clipboard(entry, query):
    wait_for('the focused field contains the original query',
             lambda: accessible_text(entry()) == query)
    xdotool('key', '--clearmodifiers', 'ctrl+a', 'ctrl+shift+c')
    wait_for('Copy uses the focused text field', lambda: subprocess.run(
        ['xclip', '-selection', 'clipboard', '-out'], capture_output=True, timeout=3
    ).stdout == query.encode())
    xdotool('key', '--clearmodifiers', 'ctrl+a')
    type_query('local draft')
    wait_for('the field has a different value before Paste',
             lambda: accessible_text(entry()) == 'local draft')
    xdotool('key', '--clearmodifiers', 'ctrl+a', 'ctrl+shift+v')
    wait_for('Paste restores the query in the focused field',
             lambda: accessible_text(entry()) == query)


def find_actions_fit(pid, width):
    for label in ('Previous search match', 'Next search match', 'Preview', 'Close search'):
        action = first_named(pid, label)
        if action is None:
            return False
        bounds = action.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        if bounds.x < 0 or bounds.width <= 0 or bounds.x + bounds.width > width:
            return False
    return True


def fixture(root, mode, transcript=SHELL):
    root.mkdir(mode=0o700)
    shell = root / 'shell'
    shell.write_text(transcript)
    shell.chmod(0o700)
    config = root / 'forge.toml'
    config.write_text(f'shell = {json.dumps(str(shell))}\nterminal_mode = "{mode}"\n')
    config.chmod(0o600)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(('JSH_', 'JTERM_SHARED_'))
           and key not in ('FORGE_SHELL', 'FORGE_HISTORY_PATH', 'BASH_ENV')}
    for key in ('HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME',
                'XDG_RUNTIME_DIR', 'CODEX_HOME', 'CLAUDE_CONFIG_DIR'):
        directory = root / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    env.update(GDK_BACKEND='x11', GSK_RENDERER='cairo', GTK_A11Y='atspi', GTK_IM_MODULE='simple')
    return config, env


def run(binary, root, mode, *, find_scenario=None):
    rapid_previous = find_scenario == 'rapid-previous'
    resize_during_find = find_scenario == 'resize-during-find'
    config, env = fixture(root, mode)
    if rapid_previous:
        (root / 'defer-live-match').touch()
    if resize_during_find:
        (root / 'extra-history-match').touch()
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid

        def screen_text():
            screen = next((node for node in application_nodes(pid)
                           if node.get_description() == ('Shared runtime session' if mode == 'vte' else 'Shared active terminal')
                           and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)
            return accessible_text(screen)

        def entry(state=Atspi.StateType.FOCUSED):
            return first_named(pid, 'Find in terminal history', state)

        def status(count):
            return entry() and has_status(pid, count)

        ready_marker = 'ready-before-narrow-resize' if rapid_previous else 'shared-find-probe live'
        wait_for('the live transcript', lambda: ready_marker in screen_text())
        leader = int((root / 'leader').read_text())
        tty_fd = Path(f'/proc/{leader}/fd/0')
        terminal = tty_fd.readlink()
        assert str(terminal).startswith('/dev/pts/')
        if mode in ('unified', 'vte'):
            assert 'shared-find-probe archived' not in screen_text()
        if mode == 'unified':
            initial_columns = pty_columns(leader)
            if not resize_during_find:
                xdotool('windowsize', '--sync', window_for(pid), '390', '690')
            button = wait_for('Unified Find toolbar button', lambda: first_named(pid, 'Find in this terminal'))
            assert Atspi.Action.do_action(button.get_action_iface(), 0)
        else:
            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('application Find with search focus', entry)
        if rapid_previous:
            wait_for('the narrow PTY grid and Find controls', lambda:
                     pty_columns(leader) < initial_columns and find_actions_fit(pid, 390))
            (root / 'publish-live-match').touch()
            wait_for('fresh live match after the resize', lambda: 'shared-find-probe live' in screen_text())
            # Send the text and reverse step together while the edit is pending.
            keys = [character if character.isalpha() else 'minus'
                    for character in 'shared-find-probe']
            xdotool('key', '--clearmodifiers', '--delay', '0', *keys, 'shift+Return')
        else:
            type_query('shared-find-probe')
        wait_for('literal text in the focused Find entry',
                 lambda: (focused := entry()) and accessible_text(focused) == 'shared-find-probe')
        if rapid_previous:
            wait_for('rapid Previous reveals the archived match', lambda:
                     status('2 of 2') and 'shared-find-probe archived' in screen_text())
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('Next wraps to the live match', lambda:
                     status('1 of 2') and 'shared-find-probe live' in screen_text())
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('Next returns to the archived match', lambda:
                     status('2 of 2') and 'shared-find-probe archived' in screen_text())
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('Find closes and restores terminal focus', lambda:
                     not entry(Atspi.StateType.SHOWING)
                     and first_named(pid, 'Shared terminal screen', Atspi.StateType.FOCUSED))
            assert tty_fd.readlink() == terminal
            print('Forge native rapid Previous reveals the archived hit in narrow Unified.')
            return
        total = 3 if resize_during_find else 2
        try:
            wait_for('first match', lambda: status(f'1 of {total}'))
        except RuntimeError:
            labels = [(node.get_name(), accessible_text(node) if node.get_text_iface() else None)
                      for node in visible_status(pid)]
            print(f'Visible Find status in {mode}: {labels!r}', flush=True)
            raise
        if mode == 'unified' and not resize_during_find:
            wait_for('all Find actions fit in a narrow window', lambda: find_actions_fit(pid, 390))
            assert accessible_text(entry()) == 'shared-find-probe'
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('second match on the mounted terminal', lambda: status(f'2 of {total}') and (
            ('shared-find-probe archived' if mode in ('unified', 'vte') else 'shared-find-probe live') in screen_text()
        ))
        if resize_during_find:
            xdotool('windowsize', '--sync', window_for(pid), '390', '690')
            wait_for('the narrower terminal grid is published during Find', lambda:
                     pty_columns(leader) < initial_columns and find_actions_fit(pid, 390))
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('Next advances to the original third match after resize', lambda:
                     status('3 of 3') and 'shared-find-probe backup' in screen_text())
            xdotool('key', '--clearmodifiers', 'Return')
        else:
            xdotool('key', '--clearmodifiers', 'shift+Return')
        wait_for('the first match is selected on the terminal', lambda: status(f'1 of {total}') and (
            mode not in ('unified', 'vte') or 'shared-find-probe live' in screen_text()
        ))
        if mode in ('unified', 'vte'):
            xdotool('key', '--clearmodifiers', 'F3')
            wait_for('F3 reveals the archived hit', lambda:
                     status(f'2 of {total}') and 'shared-find-probe archived' in screen_text())
            xdotool('key', '--clearmodifiers', 'shift+F3')
            wait_for('Shift+F3 returns to the live hit', lambda:
                     status(f'1 of {total}') and 'shared-find-probe live' in screen_text())
            assert accessible_text(entry()) == 'shared-find-probe'
        if mode == 'vte':
            roundtrip_field_clipboard(entry, 'shared-find-probe')
            wait_for('the restored query finds both original results', lambda: status('1 of 2'))
            (root / 'extra-output').touch()
            wait_for('inline Find refreshes after live output', lambda: status('1 of 3'))
        if mode in ('block', 'chat'):
            (root / 'enter-alternate').touch()
            wait_for('the alternate screen', lambda: 'full-screen-find-probe' in screen_text())
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('the old query is outside the alternate screen', lambda: status('No matches'))
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            type_query('full-screen-find-probe')
            wait_for('alternate screen match', lambda: status('1 of 1'))
        if mode == 'unified':
            for _ in range(6):
                if first_named(pid, 'Next search match', Atspi.StateType.FOCUSED):
                    break
                xdotool('key', '--clearmodifiers', '--delay', '80', 'Tab')
            wait_for('keyboard focus on the Next action',
                     lambda: first_named(pid, 'Next search match', Atspi.StateType.FOCUSED))
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('Find bar closes', lambda: not entry(Atspi.StateType.SHOWING))
        if mode == 'unified':
            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
            wait_for('application Find from the workspace shortcut', entry)
        else:
            xdotool('key', '--clearmodifiers', 'x')
            input_file = root / ('ordinary-input' if mode == 'vte' else 'alternate-input')
            wait_for('the same PTY receives input after Find closes',
                     lambda: input_file.exists() and input_file.read_bytes() == b'x')
        assert tty_fd.readlink() == terminal
    print(f'Forge native shared Find passed in {find_scenario or mode} mode.')


def run_standalone_tab_find(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = false\nsidebar_visible = true\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1250', '840')
        entry_name = 'Find in terminal history'
        query = 'tab-find-probe'

        def leaders():
            return {int(marker.name.removeprefix('leader-')) for marker in root.glob('leader-*')}

        def receipt(leader):
            path = root / f'input-{leader}'
            return path.read_bytes() if path.exists() else b''

        def transcript(leader):
            screen = first_named(pid, 'Shared terminal screen')
            return f'{query}-second-{leader}' in accessible_text(screen)

        def focused_entry():
            return next((node for node in application_nodes(pid) if node.get_name() == entry_name
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_text_iface()), None)

        def query_retained():
            inputs = (receipt(ordinary), receipt(shared))
            assert inputs == (b'', b''), f'Find input reached a PTY: {inputs!r}'
            return accessible_text(focused_entry()) == query

        def status(count):
            return has_status(pid, count)

        def match_is_highlighted():
            screen = first_named(pid, 'Shared terminal screen')
            offset = accessible_text(screen).find(query)
            if offset < 0:
                return False
            text = screen.get_text_iface()
            end = offset + len(query)
            highlight, first, last = Atspi.Text.get_attribute_run(text, offset + 1, False)
            after, _, _ = Atspi.Text.get_attribute_run(text, end + 1, False)
            # AT-SPI can return a missing run during a tab or viewport change.
            if highlight is None or after is None:
                return False
            return (first, last) == (offset, end) and highlight.get('bg-color') != after.get('bg-color')

        ordinary, = wait_for('ordinary PTY', leaders)
        wait_for('ordinary transcript', lambda: transcript(ordinary))
        new_tab = wait_for('new shared terminal button',
                           lambda: first_named(pid, 'New shared terminal tab'))
        assert new_tab.do_action(0)
        shared, = wait_for('standalone shared PTY', lambda: leaders() - {ordinary})
        wait_for('standalone shared transcript', lambda: transcript(shared))
        tty = {leader: Path(f'/proc/{leader}/fd/0').readlink() for leader in (ordinary, shared)}

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
        wait_for('ordinary tab selected', lambda: transcript(ordinary))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find entry focused before switching', focused_entry)
        type_query(query[:-1])
        wait_for('ordinary tab matches', lambda: status('1 of 2'))

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Down')
        wait_for('keyboard selection of standalone tab', lambda: transcript(shared))
        type_query(query[-1])
        wait_for('refined query stays in Find', query_retained)
        wait_for('standalone tab matches', lambda: status('1 of 3'))
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('next match is highlighted in standalone tab', lambda: status('2 of 3') and match_is_highlighted())

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
        wait_for('search returns to ordinary tab',
                 lambda: transcript(ordinary) and focused_entry() and status('1 of 2'))
        label = wait_for('standalone tab label', lambda: first_named(pid, 'Shared terminal'))
        button = label.get_parent()
        assert button.get_role() == Atspi.Role.TOGGLE_BUTTON
        assert button.do_action(0)
        wait_for('tab button selection keeps Find focus in standalone tab',
                 lambda: transcript(shared) and accessible_text(focused_entry()) == query
                 and status('1 of 3'))

        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find shortcut closes the open bar', lambda: not first_named(pid, entry_name))
        xdotool('key', '--clearmodifiers', 'x')
        wait_for('standalone PTY receives input when Find is closed', lambda: receipt(shared) == b'x')
        xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
        wait_for('ordinary terminal accepts focus again', lambda: transcript(ordinary)
                 and first_named(pid, 'Shared terminal screen', Atspi.StateType.FOCUSED))
        xdotool('key', '--clearmodifiers', 'y')
        wait_for('ordinary PTY receives only the intended byte', lambda: receipt(ordinary) == b'y')
        assert receipt(shared) == b'x' and leaders() == {ordinary, shared}
        assert {leader: Path(f'/proc/{leader}/fd/0').readlink() for leader in (ordinary, shared)} == tty

        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find is open before switching back to standalone', focused_entry)
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        type_query(query)
        xdotool('key', '--clearmodifiers', 'ctrl+Page_Down')
        wait_for('Find stays open in standalone', lambda: transcript(shared) and focused_entry())
        files_filter = 'Filter loaded files by name'
        for name in ('Files & Code', 'Filter files'):
            action = wait_for(name, lambda: first_named(pid, name))
            assert action.do_action(0)
        focused = Atspi.StateType.FOCUSED
        wait_for('file filter owns focus while Find is open',
                 lambda: first_named(pid, files_filter, focused))
        type_query('draft')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find shortcut closes the open bar', lambda: not first_named(pid, entry_name))
        type_query('suffix')
        wait_for('file editing continues after Find closes',
                 lambda: accessible_text(first_named(pid, files_filter, focused)) == 'draftsuffix')
        assert receipt(ordinary) == b'y' and receipt(shared) == b'x'
    print('Forge native Find keeps query, navigation and PTY ownership across standalone tab switches.')


def run_terminal_exit_keeps_sidebar_focus(binary, root, mode):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = false\nsidebar_visible = true\n'
                       'sidebar_view = "tabs"\neva_companion_enabled = false\njsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1250', '840')

        def leaders():
            return {int(marker.name.removeprefix('leader-')) for marker in root.glob('leader-*')}

        def receipt(leader):
            return (root / f'input-{leader}').read_bytes()

        def screen_has(leader, state):
            return any(node.get_name() == 'Shared terminal screen'
                       and node.get_state_set().contains(state)
                       and f'tab-find-probe-second-{leader}' in accessible_text(node)
                       for node in application_nodes(pid))

        def activate(name):
            button = wait_for(name, lambda: first_named(pid, name))
            assert button.do_action(0), name

        def focused_filter():
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Filter loaded files by name'
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_text_iface()), None)

        focused = Atspi.StateType.FOCUSED
        showing = Atspi.StateType.SHOWING
        first, = wait_for('first PTY created', leaders)
        wait_for('first PTY focused', lambda: screen_has(first, focused))
        if mode == 'tab-exit':
            activate('New shared terminal tab')
        else:
            xdotool('key', '--clearmodifiers', 'ctrl+shift+e')
        second, = wait_for('second PTY created', lambda: leaders() - {first})
        wait_for('second PTY focused', lambda: screen_has(second, focused))
        if mode == 'tab-exit':
            xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
            surviving, exiting = second, first
        else:
            xdotool('key', '--clearmodifiers', 'ctrl+alt+h')
            surviving, exiting = first, second
        wait_for('first PTY selected', lambda: screen_has(first, focused))
        if mode == 'zoomed-split-exit':
            xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
            wait_for('background PTY hidden by zoom', lambda: not screen_has(exiting, showing))

        tty_fd = Path(f'/proc/{surviving}/fd/0')
        tty = tty_fd.readlink()
        assert str(tty).startswith('/dev/pts/')
        activate('Files & Code')
        activate('Filter files')
        wait_for('file filter focused before exit', focused_filter)
        type_query('active')
        wait_for('draft entered in the file filter',
                 lambda: accessible_text(focused_filter()) == 'active')
        (root / f'exit-{exiting}').touch()
        wait_for('shell exits and the surviving screen is shown',
                 lambda: not Path(f'/proc/{exiting}').exists()
                 and screen_has(surviving, showing) and not screen_has(exiting, showing))
        # Let any deferred frame-clock or idle focus request run before typing.
        time.sleep(0.4)
        type_query('-foo')

        def query_retained():
            inputs = (receipt(surviving), receipt(exiting))
            assert inputs == (b'', b''), f'File filter input reached a PTY: {inputs!r}'
            return accessible_text(focused_filter()) == 'active-foo'

        wait_for('file filter retains keyboard focus and draft', query_retained)
        xdotool('key', '--clearmodifiers', 'Escape')
        activate('Files & Code')
        xdotool('mousemove', '--window', window, '820', '510', 'click', '1')
        wait_for('surviving PTY can take focus', lambda: screen_has(surviving, focused))
        type_query('k')
        wait_for('only intended input reaches the surviving PTY', lambda: receipt(surviving) == b'k')
        assert tty_fd.readlink() == tty and receipt(exiting) == b''
    print(f'Forge native file filter retains keyboard focus in {mode} mode.')


def run_terminal_exit_keeps_workspace_focus(binary, root, surface, exit_kind):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = true\nagent_tasks_enabled = true\nai_enabled = true\n'
                       'eva_companion_enabled = false\nsidebar_visible = true\njsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1250', '840')
        focused = Atspi.StateType.FOCUSED
        showing = Atspi.StateType.SHOWING

        def leaders():
            return {int(marker.name.removeprefix('leader-')) for marker in root.glob('leader-*')}

        def live_screen(leader, state):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Shared terminal screen'
                         and node.get_state_set().contains(state)
                         and f'tab-find-probe-second-{leader}' in accessible_text(node)), None)

        def editor_field(state=focused):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == editor_name and node.get_text_iface()
                         and node.get_state_set().contains(state)), None)

        def click(node, vertical_offset=0):
            bounds = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            xdotool('mousemove', '--window', window,
                    str(bounds.x + bounds.width // 2),
                    str(bounds.y + bounds.height // 2 + vertical_offset), 'click', '1')

        first, = wait_for('first PTY started', leaders)
        wait_for('first PTY visible', lambda: live_screen(first, showing))
        if not live_screen(first, focused):
            xdotool('mousemove', '--window', window, '840', '515', 'click', '1')
            wait_for('first PTY focused', lambda: live_screen(first, focused))
        if exit_kind == 'last':
            exiting = first
            surviving = None
        else:
            shortcut = 'ctrl+shift+t' if exit_kind == 'tab' else 'ctrl+shift+e'
            xdotool('key', '--clearmodifiers', shortcut)
            exiting, = wait_for('second PTY started', lambda: leaders() - {first})
            wait_for('second PTY focused', lambda: live_screen(exiting, focused))
            surviving = first
            if exit_kind == 'zoom':
                xdotool('key', '--clearmodifiers', 'ctrl+alt+h')
                wait_for('first PTY focused before zoom', lambda: live_screen(first, focused))
                xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
                wait_for('exiting pane hidden by zoom', lambda: not live_screen(exiting, showing))

        tty_fd = Path(f'/proc/{surviving}/fd/0') if surviving else None
        tty = tty_fd.readlink() if tty_fd else None
        if surface == 'chats':
            shortcut, editor_name = 'ctrl+alt+shift+a', 'AI message'
        else:
            shortcut, editor_name = 'ctrl+alt+shift+t', 'Search agent tasks'
        xdotool('key', '--clearmodifiers', shortcut)
        if surface == 'tasks':
            drawer = wait_for('task overview and filters', lambda: first_named(pid, 'Task overview and filters'))
            assert drawer.do_action(0)
        editor = wait_for('workspace editor visible', lambda: editor_field(showing))
        if not editor.get_state_set().contains(focused):
            click(editor)
        wait_for('workspace editor focused', editor_field)
        type_query('draft stays')
        wait_for('workspace draft entered', lambda: accessible_text(editor_field()) == 'draft stays')
        assert not live_screen(first, showing)

        (root / f'exit-{exiting}').touch()
        wait_for('shell exits in the background', lambda: not Path(f'/proc/{exiting}').exists())
        # Give the Notebook replacement and its deferred focus requests time to settle.
        time.sleep(0.4)
        assert process.poll() is None, 'The window closed with a workspace editor open'
        assert editor_field(), 'A background terminal exit took focus from the workspace editor'
        assert surviving is None or not live_screen(surviving, showing)
        type_query(' with me')
        wait_for('editing continues in the same workspace',
                 lambda: accessible_text(editor_field()) == 'draft stays with me')
        assert all((root / f'input-{leader}').read_bytes() == b'' for leader in leaders())

        if surface == 'tasks':
            shell = wait_for('Shell navigation control', lambda: first_named(pid, 'Shell'))
            assert shell.do_action(0)
        elif exit_kind == 'last':
            xdotool('key', '--clearmodifiers', 'ctrl+shift+t')
        elif exit_kind == 'split':
            tab = wait_for('surviving terminal tab', lambda: next((node for node in application_nodes(pid)
                           if node.get_name() == '~' and node.get_role() == Atspi.Role.TOGGLE_BUTTON
                           and node.get_state_set().contains(showing)), None))
            click(tab)
            if not live_screen(surviving, showing):
                # Some GTK X11 versions report controls without the window's shadow inset.
                click(tab, vertical_offset=24)
        else:
            shortcut = 'ctrl+Page_Down' if exit_kind == 'zoom' else 'ctrl+1'
            xdotool('key', '--clearmodifiers', shortcut)

        if surviving is None:
            surviving, = wait_for('new terminal created from the workspace', lambda: leaders() - {exiting})
        screen = wait_for('explicit terminal navigation reveals the PTY', lambda: live_screen(surviving, showing))
        if not screen.get_state_set().contains(focused):
            click(screen)
        wait_for('terminal can be focused explicitly', lambda: live_screen(surviving, focused))
        type_query('k')
        wait_for('only explicit terminal input reaches the PTY',
                 lambda: (root / f'input-{surviving}').read_bytes() == b'k')
        if tty_fd:
            assert tty_fd.readlink() == tty
        else:
            (root / f'exit-{surviving}').touch()
            wait_for('last shell still closes the terminal window', lambda: process.poll() == 0)
    print(f'Forge native {surface} workspace retains keyboard focus after {exit_kind} exit.')


def run_compact_command_center(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = true\nai_enabled = true\neva_companion_enabled = false\n'
                       'chrome_font_scale = 1.7\nfont = "DejaVu Sans Mono 17"\njsh_update_check = "never"\n'
                       '[keybindings]\ntoggle_command_palette = "F9"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        focused = Atspi.StateType.FOCUSED

        def found(name, state=Atspi.StateType.SHOWING):
            return first_named(pid, name, state)

        def terminal_leaders():
            return {int(marker.name.removeprefix('leader-')) for marker in root.glob('leader-*')}

        def click_titlebar_control(node):
            bounds = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            xdotool('mousemove', '--window', window,
                    str(bounds.x + bounds.width // 2 + 5),
                    str(bounds.y + bounds.height // 2 + 5), 'click', '1')

        def palette_fits(width):
            for name in ('Command Palette', 'Search commands', 'Close', 'New tab',
                         '↑↓ Navigate  ·  ↵ Select  ·  Esc Close'):
                node = found(name)
                if node is None:
                    return False
                box = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
                if box.x < -5 or box.width <= 0 or box.x + box.width > width:
                    return False
            return True

        original, = wait_for('initial PTY', terminal_leaders)
        tty_fd = Path(f'/proc/{original}/fd/0')
        tty = tty_fd.readlink()
        xdotool('windowsize', '--sync', window, '390', '690')
        xdotool('key', '--clearmodifiers', 'ctrl+alt+shift+a')
        wait_for('Chats composer focused at portrait size', lambda: found('AI message', focused))
        type_query('retained draft')
        wait_for('Chats draft entered', lambda: accessible_text(found('AI message', focused)) == 'retained draft')
        button = wait_for('compact command center button', lambda: found('Open command center'))
        click_titlebar_control(button)
        wait_for('compact palette header, entry, row and footer fit', lambda: palette_fits(390))
        wait_for('palette search receives keyboard focus', lambda: found('Search commands', focused))
        type_query('?')
        wait_for('AI guidance has no selectable result', lambda: (
            found('Type a natural-language request after ?') and found('0 results')))
        xdotool('key', '--clearmodifiers', 'Return')
        type_query(' list files')
        wait_for('Return on the guidance leaves the query ready for a draft', lambda: (
            found('Search commands', focused) and found('Ask AI: list files')
            and found('↑↓ Navigate  ·  ↵ Draft command  ·  Esc Close')))
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        type_query('> New tab')
        roundtrip_field_clipboard(lambda: found('Search commands', focused), '> New tab')

        for width in (760, 390):
            xdotool('windowsize', '--sync', window, str(width), '690')
            wait_for(f'palette stays usable after resizing to {width}px',
                     lambda: palette_fits(width) and accessible_text(found('Search commands', focused)) == '> New tab')
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('closing the palette returns to the draft', lambda: not found('Command Palette')
                 and accessible_text(found('AI message', focused)) == 'retained draft')
        xdotool('key', '--clearmodifiers', 'F9')
        wait_for('the configured shortcut opens the palette', lambda: found('Search commands', focused))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+p')
        time.sleep(.25)
        assert found('Search commands', focused), 'the retired shortcut dismissed the palette'
        xdotool('key', '--clearmodifiers', 'F9')
        wait_for('the configured shortcut dismisses the palette and restores the draft',
                 lambda: not found('Command Palette')
                 and accessible_text(found('AI message', focused)) == 'retained draft')
        mode = wait_for('compact terminal presentation menu', lambda: found('Terminal presentation'))
        click_titlebar_control(mode)
        chat = wait_for('compact Chat presentation action', lambda: found('Chat'))
        assert chat.do_action(0)
        new, = wait_for('Chat action opens a second live PTY', lambda: terminal_leaders() - {original})
        wait_for('new terminal starts accepting input', lambda: (root / f'input-{new}').exists())
        assert tty_fd.readlink() == tty
        for leader in (original, new):
            assert (root / f'input-{leader}').read_bytes() == b''
        xdotool('windowsize', '--sync', window, '1250', '690')
        wait_for('wide toolbar shows the configured shortcut and both direct presentation controls',
                 lambda: not found('Terminal presentation') and found('F9')
                 and found('Open command center') and found('Block') and found('Chat'))
    print('Forge native compact command center fits and preserves the draft and terminal presentation controls.')


def run_compact_tab_filter(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('sidebar_visible = false\nsidebar_view = "files"\n'
                       'agent_workspace_enabled = true\neva_companion_enabled = false\n'
                       'jsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '720')
        focused = Atspi.StateType.FOCUSED
        wait_for('a terminal is focused', lambda: first_named(pid, 'Shared terminal screen', focused))
        receipt, = wait_for('terminal input receipt', lambda: list(root.glob('input-*')))
        xdotool('windowsize', '--sync', window, '415', '680')
        wait_for('navigation is closed before the shortcut', lambda:
                 not first_named(pid, 'Filter tabs') and first_named(pid, 'Shared terminal screen', focused))

        def entry():
            field = first_named(pid, 'Filter tabs', focused)
            return field if field and field.get_text_iface() else None

        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('compact tab filter is mapped and focused', entry)
        type_query('partial tab name')
        wait_for('typed text remains in the filter',
                 lambda: entry() and accessible_text(entry()) == 'partial tab name')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('repeated shortcut keeps the filter and its draft',
                 lambda: entry() and accessible_text(entry()) == 'partial tab name')
        assert receipt.read_bytes() == b''
        assert 'sidebar_visible = false' in config.read_text()
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('compact drawer closes and terminal regains focus', lambda:
                 not first_named(pid, 'Filter tabs') and first_named(pid, 'Shared terminal screen', focused))
        xdotool('key', '--clearmodifiers', 'r')
        wait_for('only post-drawer input reaches the PTY', lambda: receipt.read_bytes() == b'r')
        # A unique result transfers focus to the terminal before Enter is
        # released. Repeats must not submit input to the newly focused PTY.
        expected = b'r'
        for key, letter in [('Return', 'x'), ('KP_Enter', 'y')]:
            xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
            wait_for('reopen the tab filter', entry)
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            type_query('is:current')
            wait_for('the filter matches the current tab',
                     lambda: entry() and accessible_text(entry()) == 'is:current')
            xdotool('keydown', key)
            try:
                wait_for('activation focuses the terminal while Enter is held',
                         lambda: first_named(pid, 'Shared terminal screen', focused))
                time.sleep(1.3)
            finally:
                xdotool('keyup', key)
            assert receipt.read_bytes() == expected, (key, receipt.read_bytes())
            xdotool('key', '--clearmodifiers', '--delay', '75', letter, key)
            expected += letter.encode() + b'\r'
            wait_for('a fresh Enter reaches the PTY', lambda: receipt.read_bytes() == expected)
    print('Forge native compact tab filtering opens the drawer and returns focus to the original PTY.')


def run_tab_button_activation(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('sidebar_visible = true\nsidebar_view = "tabs"\n'
                       'agent_workspace_enabled = false\neva_companion_enabled = false\n'
                       'jsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        xdotool('windowsize', '--sync', window_for(pid), '1200', '720')
        focused = Atspi.StateType.FOCUSED

        def receipts():
            return set(root.glob('input-*'))

        def focused_terminal(receipt):
            screen = first_named(pid, 'Shared terminal screen', focused)
            leader = receipt.name.removeprefix('input-')
            return f'tab-find-probe-second-{leader}' in accessible_text(screen)

        def focus_first_button():
            xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
            wait_for('tab filter is focused', lambda: first_named(pid, 'Filter tabs', focused))
            xdotool('key', '--clearmodifiers', 'Tab')
            wait_for('traversal reaches a tab button', lambda: any(
                node.get_role() == Atspi.Role.TOGGLE_BUTTON and node.get_state_set().contains(focused)
                for node in application_nodes(pid)))

        first, = wait_for('first terminal starts', receipts)
        wait_for('first terminal takes focus', lambda: focused_terminal(first))
        # Reselecting an existing page has no Notebook switch signal to move focus.
        focus_first_button()
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('current tab takes back focus', lambda: focused_terminal(first))
        xdotool('key', '--clearmodifiers', 'a')
        expected = b'a'
        wait_for('only deliberate input reaches the current PTY', lambda: first.read_bytes() == expected)

        def find_entry():
            return first_named(pid, 'Find in terminal history', focused)

        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find opens on the current tab', find_entry)
        query = 'tab-find-probe-second'
        type_query(query)
        wait_for('Find query entered', lambda: find_entry() and accessible_text(find_entry()) == query)
        focus_first_button()
        xdotool('key', '--clearmodifiers', 'space')
        wait_for('current tab restores Find and its query',
                 lambda: find_entry() and accessible_text(find_entry()) == query)
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('dismissing Find refocuses the terminal', lambda: focused_terminal(first))
        assert first.read_bytes() == expected

        xdotool('key', '--clearmodifiers', 'ctrl+shift+t')
        second, = wait_for('new tab starts its own PTY', lambda: receipts() - {first})
        wait_for('new tab takes focus', lambda: focused_terminal(second))
        for key, fresh in [('Return', b'x\r'), ('KP_Enter', b'x\r'), ('space', b'x ')]:
            focus_first_button()
            # The button transfers focus on press, before X11 starts repeating.
            xdotool('keydown', key)
            try:
                wait_for('activation focuses the first terminal', lambda: focused_terminal(first))
                time.sleep(1.3)
            finally:
                xdotool('keyup', key)
            assert first.read_bytes() == expected, (key, first.read_bytes())
            xdotool('key', '--clearmodifiers', '--delay', '75', 'x', key)
            expected += fresh
            wait_for('fresh input reaches the selected tab', lambda: first.read_bytes() == expected)
            xdotool('key', '--clearmodifiers', 'ctrl+2')
            wait_for('shortcut restores second tab focus', lambda: focused_terminal(second))
            assert second.read_bytes() == b'', (key, second.read_bytes())
    print('Forge tab button activation keeps held Enter, keypad Enter and Space out of both PTYs.')


def run_find_follows_pane_shortcut(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('sidebar_visible = false\nagent_workspace_enabled = false\n'
                       'eva_companion_enabled = false\njsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1100', '730')
        focused = Atspi.StateType.FOCUSED

        def leaders():
            return {int(path.name.removeprefix('leader-')) for path in root.glob('leader-*')}

        def focused_pane(leader):
            return f'tab-find-probe-second-{leader}' in accessible_text(
                first_named(pid, 'Shared terminal screen', focused))

        first, = wait_for('first pane starts', leaders)
        wait_for('first pane takes input focus', lambda: focused_pane(first))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+e')
        second, = wait_for('split starts its own PTY', lambda: leaders() - {first})
        wait_for('second pane takes input focus', lambda: focused_pane(second))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')

        def entry():
            return first_named(pid, 'Find in terminal history', focused)

        wait_for('Find entry takes input focus', entry)
        query = f'tab-find-probe-second-{second}'
        type_query(query)
        wait_for('Find matches in the opening pane', lambda: entry() and has_status(pid, '1 of 1'))
        xdotool('key', '--clearmodifiers', 'ctrl+alt+Left')
        wait_for('shortcut retargets Find while keeping its query and focus', lambda:
                 accessible_text(entry()) == query and has_status(pid, 'No matches'))
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        type_query(f'tab-find-probe-second-{first}')
        wait_for('Find now matches in the selected sibling', lambda: entry() and has_status(pid, '1 of 1'))
        assert (root / f'input-{first}').read_bytes() == b''
        xdotool('key', '--clearmodifiers', 'Escape', 'r')
        wait_for('closing Find gives input to its selected sibling PTY', lambda:
                 (root / f'input-{first}').read_bytes() == b'r' and focused_pane(first))
        assert (root / f'input-{second}').read_bytes() == b''

        xdotool('key', '--clearmodifiers', 'ctrl+alt+Right', 'ctrl+shift+d')
        third, = wait_for('nested split starts', lambda: leaders() - {first, second})
        wait_for('nested pane takes input focus', lambda: focused_pane(third))
        xdotool('key', '--clearmodifiers', 'ctrl+alt+Up')
        wait_for('previous sibling takes input focus', lambda: focused_pane(second))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find opens again', entry)
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        type_query(f'tab-find-probe-second-{third}')
        xdotool('key', '--clearmodifiers', 'ctrl+alt+Down')
        wait_for('Find matches in the nested pane', lambda: entry() and has_status(pid, '1 of 1'))
        (root / f'exit-{third}').touch()
        wait_for('nested terminal exits and Find retains focus', lambda:
                 not Path(f'/proc/{third}').exists() and entry())
        type_query('x')
        wait_for('Find reports that its captured pane retired',
                 lambda: has_status(pid, 'The search pane is no longer available'))
        xdotool('key', '--clearmodifiers', 'Escape', 'l')
        wait_for('dismissal restores the retained sibling', lambda:
                 (root / f'input-{second}').read_bytes() == b'l' and focused_pane(second))
        assert (root / f'input-{first}').read_bytes() == b'r'
        assert (root / f'input-{third}').read_bytes() == b''
    print('Forge native split Find retains query focus and restores a surviving pane after its target exits.')


def run_zoomed_close_preserves_pane(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = false\neva_companion_enabled = false\n'
                       'jsh_update_check = "never"\n[keybindings]\nclose_tab = "F8"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '760')
        showing = Atspi.StateType.SHOWING
        focused = Atspi.StateType.FOCUSED

        def key(chord):
            xdotool('key', '--clearmodifiers', chord)

        def leaders():
            return {int(path.name.removeprefix('leader-')) for path in root.glob('leader-*')}

        def received(leader):
            return (root / f'input-{leader}').read_bytes()

        def screen(leader, state):
            return any(node.get_name() == 'Shared terminal screen'
                       and node.get_state_set().contains(state)
                       and f'tab-find-probe-second-{leader}' in accessible_text(node)
                       for node in application_nodes(pid))

        first, = wait_for('first PTY started', leaders)
        wait_for('first PTY focused', lambda: screen(first, focused))
        key('ctrl+shift+e')
        second, = wait_for('second PTY started', lambda: leaders() - {first})
        wait_for('both panes in the split', lambda: screen(first, showing) and screen(second, focused))
        first_tty = Path(f'/proc/{first}/fd/0').readlink()
        second_tty = Path(f'/proc/{second}/fd/0').readlink()
        key('ctrl+shift+z')
        wait_for('active pane is zoomed', lambda: not screen(first, showing) and screen(second, focused))

        pane_heading = 'Close pane with running process?'
        for number, (chord, heading) in enumerate((
            ('ctrl+shift+w', pane_heading),
            ('F8', 'Close tab with running process?'),
            (None, 'Close window with running processes?'),
        ), 1):
            if chord:
                key(chord)
            else:
                close = wait_for('window close button', lambda: first_named(pid, 'Close window'))
                assert close.do_action(0)
            wait_for('close confirmation', lambda: first_named(pid, heading, showing))
            if heading != pane_heading:
                wait_for('confirmation lists both split panes', lambda: any(
                    'Pane 1:' in node.get_name() and 'Pane 2:' in node.get_name()
                    for node in application_nodes(pid)))
            cancel = wait_for('cancel button', lambda: first_named(pid, 'Cancel', showing))
            assert cancel.do_action(0)
            wait_for('confirmation dismissed', lambda: not first_named(pid, heading, showing))
            xdotool('windowfocus', '--sync', window)
            wait_for('active pane remains zoomed after cancel',
                     lambda: not screen(first, showing) and screen(second, focused))
            key('q')
            wait_for('only the zoomed PTY receives fresh input',
                     lambda: received(second) == b'q' * number and received(first) == b'')
            assert Path(f'/proc/{second}/fd/0').readlink() == second_tty

        key('ctrl+shift+w')
        wait_for('close pane confirmation', lambda: first_named(pid, pane_heading, showing))
        close = wait_for('close pane action', lambda: first_named(pid, 'Close Pane', showing))
        assert close.do_action(0)
        wait_for('confirmed close removes only the zoomed pane',
                 lambda: not first_named(pid, pane_heading, showing)
                 and screen(first, showing) and not screen(second, showing))
        # Xvfb has no window manager to activate the parent after dismissal.
        xdotool('windowfocus', '--sync', window)
        wait_for('surviving pane is focused', lambda: screen(first, focused))
        key('r')
        wait_for('surviving PTY receives fresh input', lambda: received(first) == b'r')
        assert Path(f'/proc/{first}/fd/0').readlink() == first_tty
    print('Forge native pane, tab and window close cancellation preserve zoom and PTY ownership.')


def run_remote_reconnect_keeps_background_tab(binary, root):
    config, env = fixture(root, 'unified', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = false\neva_companion_enabled = false\n'
                       'jsh_update_check = "never"\n[keybindings]\nconnect_remote_1 = "F9"\n'
                       '[[remote_hosts]]\nname = "Reconnect fixture"\n'
                       'host = "test-ssh.invalid"\nremote_shell = "bash"\n'
                       'multiplex = false\nlogin_shell = false\ndeploy = "off"\n')
    mock_ssh = root / 'ssh'
    mock_ssh.write_text(r'''#!/usr/bin/python3
from pathlib import Path
import os
import signal
import sys
import tty

assert '-t' in sys.argv and 'test-ssh.invalid' in sys.argv
root = Path(__file__).parent
attempt = 2 if (root / 'remote-1.pid').exists() else 1
with (root / f'remote-{attempt}.pid').open('x') as marker:
    marker.write(str(os.getpid()))
signal.signal(signal.SIGUSR1, lambda *_: sys.exit(255))
tty.setraw(0)
os.write(1, f'\x1b]133;A\x07reconnect-fixture-{attempt}> \x1b]133;B\x07'.encode())
with (root / f'remote-{attempt}.input').open('ab', buffering=0) as receipt:
    while packet := os.read(0, 4096):
        receipt.write(packet)
''')
    mock_ssh.chmod(0o700)
    env['PATH'] = f'{root}:{env["PATH"]}'
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '760')
        focused = Atspi.StateType.FOCUSED

        def key(chord):
            xdotool('key', '--clearmodifiers', chord)

        def focused_terminal(marker):
            return any(node.get_name() == 'Shared terminal screen'
                       and node.get_state_set().contains(focused)
                       and marker in accessible_text(node)
                       for node in application_nodes(pid))

        def canvas_location(location):
            wait_for(f'canvas identifies the {location.lower()} session', lambda: any(
                node.get_role() == Atspi.Role.LABEL
                and node.get_state_set().contains(Atspi.StateType.SHOWING)
                and node.get_name().endswith(f' session · {location}')
                for node in application_nodes(pid)))

        def leaders():
            return {int(path.name.removeprefix('leader-')) for path in root.glob('leader-*')}

        def input_bytes(path):
            return path.read_bytes() if path.exists() else b''

        first, = wait_for('first local terminal', leaders)
        wait_for('first local terminal owns focus', lambda: focused_terminal(f'tab-find-probe-second-{first}'))
        canvas_location('Local')
        key('F9')
        wait_for('first remote terminal', lambda: focused_terminal('reconnect-fixture-1'))
        canvas_location('Remote')
        first_remote = int((root / 'remote-1.pid').read_text())
        key('ctrl+shift+t')
        last, = wait_for('local tab after the remote tab', lambda: leaders() - {first})
        wait_for('last local tab owns focus', lambda: focused_terminal(f'tab-find-probe-second-{last}'))
        key('ctrl+Page_Up')
        key('ctrl+Page_Up')
        wait_for('first local tab selected', lambda: focused_terminal(f'tab-find-probe-second-{first}'))

        os.kill(first_remote, signal.SIGUSR1)

        def countdown_keeps_tab_title():
            labels = {node.get_name() for node in application_nodes(pid)
                      if node.get_role() == Atspi.Role.LABEL
                      and node.get_state_set().contains(Atspi.StateType.SHOWING)}
            return 'Reconnect fixture' in labels and any(
                label.startswith('Retry ') and label.endswith('s') for label in labels)

        wait_for('retry countdown is visible beside the same tab title', countdown_keeps_tab_title)
        second_remote = root / 'remote-2.input'
        wait_for('second remote PTY started', second_remote.exists)
        time.sleep(.4)
        key('q')
        wait_for('unrelated local tab receives input across the reconnect',
                 lambda: input_bytes(root / f'input-{first}') == b'q')
        canvas_location('Local')
        assert not input_bytes(second_remote)
        key('ctrl+Page_Down')
        wait_for('remote tab kept its middle position', lambda: focused_terminal('reconnect-fixture-2'))
        canvas_location('Remote')
        key('r')
        wait_for('intended input reaches replacement', lambda: input_bytes(second_remote) == b'r')
        key('ctrl+Page_Down')
        wait_for('original last tab kept its position', lambda: focused_terminal(f'tab-find-probe-second-{last}'))
    print('Forge native SSH reconnect preserves the active local PTY and tab order.')


def run_quick_select(binary, root):
    config, env = fixture(root, 'vte', r"""#!/usr/bin/python3
import os
from pathlib import Path
import tty

tty.setraw(0)
os.write(1, b'Compiler diagnostics\r\n'
            b'./src/ui/a.rs:7:2\r\n'
            b'./src/ui/b.rs#L7C2-L9C4\r\n'
            b'./src/ui/c.rs#L7C4-L9C2\r\n'
            b'./src/ui-old/d.rs:7:2\r\n'
            b'\x1b[8m./src/ui/hidden.rs:7:2\x1b[0m\r\n'
            b'https://Api.Example.org:443/health\r\n'
            b'https://api.example.org:443/intermediate\r\n'
            b'https://api.example.org:443/ready\r\n'
            b'wss://api.example.org:443/stream\r\n'
            b'http://api.example.org:443/plain\r\n'
            b'https://api.example.org:8443/other\r\n'
            b'https://api.example.org/implicit\r\n'
            b'https://other.test:443/?next=api.example.org\r\n'
            b'https://api.example.org@other.test:443/path\r\n'
            b'picker-ready\r\n')
Path(__file__).with_name('receipt').write_bytes(os.read(0, 1) + os.read(0, 1))
os.read(0, 1)
""")
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        def focused(name):
            return first_named(process.pid, name, Atspi.StateType.FOCUSED)

        wait_for('diagnostics in the active terminal',
                 lambda: 'picker-ready' in accessible_text(focused('Shared terminal screen')))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
        field = 'Filter Quick Select results'
        wait_for('Quick Select takes focus', lambda: focused(field))
        query = 'dir:src/ui line:7 col:2'
        type_query(query)
        wait_for('Quick Select receives the filter', lambda: accessible_text(focused(field)) == query)
        # Lift Shift first. Repeats of the same physical Return must not
        # become unmodified submissions after focus returns to the shell.
        xdotool('keydown', 'Shift_L', 'keydown', 'Return', 'keyup', 'Shift_L',
                'sleep', '1.3', 'keyup', 'Return')
        wait_for('Quick Select returns focus to the terminal', lambda: focused('Shared terminal screen'))
        copied = subprocess.check_output(['xclip', '-selection', 'clipboard', '-out'], timeout=3)
        assert json.loads(copied) == ['./src/ui/b.rs#L7C2-L9C4', './src/ui/a.rs:7:2'], copied
        xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
        wait_for('second Quick Select', lambda: focused(field))
        type_query('source:grid')
        wait_for('the source filter', lambda: accessible_text(focused(field)) == 'source:grid')
        xdotool('key', '--clearmodifiers', 'F1')
        wait_for('filter examples', lambda: focused('Type, type:path'))
        # The inserted example has copyable matches. Holding the confirmation
        # must not activate the result or send a repeated Enter to the PTY.
        xdotool('keydown', 'Return', 'sleep', '1.3', 'keyup', 'Return')
        wait_for('example appended to the original filter', lambda:
                 accessible_text(focused(field)) == 'source:grid type:path')
        replacement = 'url scheme:https host:api.example.org port:443'
        url_query = 'source:grid type:' + replacement
        type_query(replacement)
        wait_for('typing replaces just the selected value', lambda:
                 accessible_text(focused(field)) == url_query)

        ready = 'https://api.example.org:443/ready'
        middle = 'https://api.example.org:443/intermediate'
        health = 'https://Api.Example.org:443/health'

        def choices(expected=(ready, middle, health)):
            visible = [(node.get_name().removeprefix('Mark '), node)
                       for node in application_nodes(process.pid)
                       if node.get_role() == Atspi.Role.CHECK_BOX
                       and node.get_state_set().contains(Atspi.StateType.SHOWING)
                       and node.get_name().startswith('Mark ')]
            if tuple(value for value, _ in visible) == expected:
                return dict(visible)

        rows = wait_for('only the three HTTPS URLs with the exact host and explicit port', choices)

        def marked():
            return [value for value, node in rows.items()
                    if node.get_state_set().contains(Atspi.StateType.CHECKED)]

        assert not marked()
        # Release F2 in the filter popover. The next Shift+F2 back in the
        # entry must be a fresh gesture, not a repeat of this one.
        xdotool('keydown', 'F2')
        try:
            wait_for('F2 marks all current matches', lambda: marked() == [ready, middle, health])
            xdotool('key', 'F1')
            wait_for('filter menu while F2 is held', lambda: focused('Type, type:path'))
        finally:
            xdotool('keyup', 'F2')
        xdotool('key', 'Escape')
        wait_for('filter focus after releasing F2 in the menu', lambda: focused(field))
        # Releasing Shift during a held clear must not turn repeats into
        # unmodified F2 presses that immediately mark everything again.
        xdotool('keydown', 'Shift_L', 'keydown', 'F2', 'keyup', 'Shift_L',
                'sleep', '1.3', 'keyup', 'F2')
        wait_for('Shift+F2 clears the batch once', lambda: not marked())
        xdotool('key', '--clearmodifiers', 'Insert')
        wait_for('Insert marks just the first result', lambda: marked() == [ready])
        # Emptying review in bulk must not fall back to the underlying
        # three matches, even for keyboard actions that bypass the buttons.
        xdotool('key', '--clearmodifiers', 'F3')
        wait_for('review of one URL', lambda: choices((ready,)))
        xdotool('key', '--clearmodifiers', 'ctrl+F2')
        wait_for('empty review', lambda: first_named(process.pid, 'No marks left. Press F3 to return to your filter.'))
        xdotool('key', '--clearmodifiers', 'ctrl+Return', 'shift+Return', 'alt+1', 'alt+n', 'F3')
        rows = wait_for('still open with the original matches', choices)
        assert not marked()
        xdotool('key', '--clearmodifiers', 'Insert')
        wait_for('first row selected again after review', lambda: marked() == [ready])
        bounds = rows[health].get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        # GTK may omit the dialog's inner padding from the AT-SPI origin.
        # Aim inside the lower-right quadrant of the checkbox.
        xdotool('mousemove', '--window', window_for(process.pid),
                str(bounds.x + bounds.width * 3 // 4), str(bounds.y + bounds.height * 3 // 4), 'click', '1')
        wait_for('mouse marks the third result without the middle one', lambda: marked() == [ready, health])
        # Narrow a full batch to one row. Releasing Ctrl before F2 must
        # neither re-mark it nor discard either hidden mark.
        xdotool('key', '--clearmodifiers', 'F2', 'End')
        wait_for('the full URL batch', lambda: marked() == [ready, middle, health])
        type_query(' intermediate')
        wait_for('only the middle URL matches', lambda:
                 accessible_text(focused(field)) == url_query + ' intermediate')
        xdotool('keydown', 'Control_L', 'keydown', 'F2', 'keyup', 'Control_L',
                'sleep', '1.3', 'keyup', 'F2')
        wait_for('Ctrl+F2 unmarks the middle URL', lambda:
                 not rows[middle].get_state_set().contains(Atspi.StateType.CHECKED))

        def open_mark_actions():
            menu = wait_for('mark actions arrow', lambda: first_named(process.pid, 'More mark actions'))
            bounds = menu.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            xdotool('mousemove', '--window', window_for(process.pid),
                    str(bounds.x + bounds.width // 2 + 5),
                    str(bounds.y + bounds.height // 2 + 5), 'click', '1')
            wait_for('mark menu focuses inversion', lambda: focused('Invert matches'))

        # Confirming a menu choice transfers focus back to the filter.
        # A held Return must neither repeat the action nor copy the row.
        open_mark_actions()
        xdotool('keydown', 'Return', 'sleep', '1.3', 'keyup', 'Return')
        wait_for('menu marks only the matching URL', lambda:
                 focused(field) and rows[middle].get_state_set().contains(Atspi.StateType.CHECKED))
        open_mark_actions()
        unmark = wait_for('unmark action', lambda: first_named(process.pid, 'Unmark matches'))
        assert unmark.do_action(0)
        wait_for('menu unmarks the visible URL', lambda:
                 focused(field) and not rows[middle].get_state_set().contains(Atspi.StateType.CHECKED))
        # A physical hold must not toggle review back off. All and only the
        # marks are now visible, even though the entry still names the middle row.
        xdotool('keydown', 'F3', 'sleep', '1.3', 'keyup', 'F3')
        wait_for('review reveals both hidden marks', lambda: choices((ready, health)))
        assert accessible_text(focused(field)) == url_query + ' intermediate'
        open_mark_actions()
        back = wait_for('return to the saved filter', lambda: first_named(process.pid, 'Back to filter'))
        assert back.do_action(0)
        wait_for('original result after review', lambda: focused(field) and choices((middle,)))
        # With the remaining marks hidden no batch shortcut may copy or close.
        xdotool('key', '--clearmodifiers', 'ctrl+Return', 'shift+Return', 'alt+n', 'ctrl+a')
        type_query(url_query)
        rows = wait_for('all three URLs return after blocked batch copy', choices)
        wait_for('only the hidden marks survived Ctrl+F2', lambda: marked() == [ready, health])
        # Releasing a modifier before F2 must not clear, re-invert or
        # expand the batch during key repeat.
        xdotool('keydown', 'Control_L', 'keydown', 'Shift_L', 'keydown', 'F2',
                'keyup', 'Shift_L', 'keyup', 'Control_L', 'sleep', '1.3', 'keyup', 'F2')
        wait_for('Ctrl+Shift+F2 inverts the visible marks once', lambda: marked() == [middle])
        xdotool('key', '--clearmodifiers', 'ctrl+shift+F2')
        wait_for('a second inversion restores the batch', lambda: marked() == [ready, health])
        wait_for('batch copy targets the marked rows', lambda: first_named(process.pid, 'Copy marked'))
        xdotool('key', '--clearmodifiers', 'shift+Return')
        wait_for('focus after copying marked URLs', lambda: focused('Shared terminal screen'))
        copied = subprocess.check_output(['xclip', '-selection', 'clipboard', '-out'], timeout=3)
        assert json.loads(copied) == [ready, health], copied
        # Verify the full opening prefix and the exact marked subset on a
        # bottom sheet. Repeats of N after Alt comes up cannot reach the PTY.
        xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
        type_query(query)
        wait_for('opening query prefix', lambda: accessible_text(focused(field)) == query)
        xdotool('key', '--clearmodifiers', 'Insert')
        wait_for('one marked file', lambda: first_named(process.pid, 'Copy marked'))
        type_query(' a.rs')
        wait_for('the only visible file is unmarked', lambda: choices(('./src/ui/a.rs:7:2',)))
        xdotool('key', '--clearmodifiers', 'alt+n', 'ctrl+a')
        type_query(query)
        wait_for('the hidden mark survived', lambda:
                 accessible_text(focused(field)) == query and first_named(process.pid, 'Copy marked'))
        assert subprocess.check_output(['xclip', '-selection', 'clipboard', '-out'], timeout=3) == copied
        window = window_for(process.pid)
        xdotool('windowsize', '--sync', window, '320', '410')

        def compact_query():
            node = focused(field)
            if not node or accessible_text(node) != query:
                return False
            # Some libadwaita versions enforce a 360 px application minimum.
            # Check both edges against the actual narrow window. The GTK
            # fixture separately exercises a dialog constrained to 320 px.
            geometry = xdotool('getwindowgeometry', '--shell', window)
            width = int(dict(line.split('=', 1) for line in geometry.splitlines())['WIDTH'])
            bounds = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            return (320 <= width <= 360 and bounds.x >= 0 and bounds.width > 0
                    and bounds.x + bounds.width <= width and first_named(process.pid, 'Marked'))

        wait_for('compact query with both paths', compact_query)
        xdotool('key', '--clearmodifiers', 'ctrl+F1')
        wait_for('compact shortcuts guide', lambda: first_named(process.pid, 'Keyboard shortcuts'))
        xdotool('key', '--clearmodifiers', 'Page_Down', 'Escape')
        wait_for('filter after shortcuts', compact_query)
        xdotool('keydown', 'Alt_L', 'keydown', 'n', 'keyup', 'Alt_L', 'sleep', '1.3', 'keyup', 'n')
        wait_for('focus after copying one file name', lambda: focused('Shared terminal screen'))
        copied = subprocess.check_output(['xclip', '-selection', 'clipboard', '-out'], timeout=3)
        assert copied == b'b.rs', copied
        receipt = root / 'receipt'
        xdotool('key', '--clearmodifiers', 'k', 'Return')
        wait_for('the shell receives a fresh Return after copying',
                 lambda: receipt.exists() and receipt.stat().st_size == 2)
        assert receipt.read_bytes() == b'k\r'
    print('Forge native Quick Select copies locations, marked URLs and file names without typing into the PTY.')


def run_workspace_find_reveals_original_terminal(binary, root):
    config, env = fixture(root, 'vte', TAB_SHELL)
    with config.open('a') as settings:
        settings.write('agent_workspace_enabled = true\nagent_tasks_enabled = true\n'
                       'eva_companion_enabled = false\njsh_update_check = "never"\n'
                       '[keybindings]\ntoggle_search = "F9"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '760')
        focused, showing = Atspi.StateType.FOCUSED, Atspi.StateType.SHOWING
        owner, = wait_for('original terminal process',
                          lambda: [int(path.name.removeprefix('leader-'))
                                   for path in root.glob('leader-*')])
        query = f'tab-find-probe-second-{owner}'
        pty = Path(f'/proc/{owner}/fd/0').readlink()
        receipt = root / f'input-{owner}'

        def terminal(state=showing):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Shared terminal screen'
                         and node.get_state_set().contains(state)
                         and query in accessible_text(node)), None)

        def find():
            return first_named(pid, 'Find in terminal history', focused)

        def key(chord):
            xdotool('key', '--clearmodifiers', chord)

        wait_for('original terminal input', lambda: terminal(focused))
        key('F9')
        wait_for('terminal Find is active', find)
        type_query(query)
        wait_for('original query is entered', lambda: accessible_text(find()) == query)
        key('ctrl+alt+shift+t')
        wait_for('Tasks hides the terminal', lambda: not terminal()
                 and first_named(pid, 'Task overview and filters', showing))
        key('F9')
        wait_for('Find returns to the same terminal and query',
                 lambda: terminal() and accessible_text(find()) == query)
        assert receipt.read_bytes() == b''
        key('Escape')
        wait_for('the original terminal receives focus after Find', lambda: terminal(focused))
        type_query('k')
        wait_for('the original PTY receives the intended byte', lambda: receipt.read_bytes() == b'k')
        assert Path(f'/proc/{owner}/fd/0').readlink() == pty
    print('Forge native workspace Find returns to its original terminal and query.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    exit_modes = ('split-exit', 'zoomed-split-exit', 'tab-exit')
    workspace_exit_modes = ('chats-split', 'chats-zoom', 'chats-tab', 'chats-last', 'tasks-split', 'tasks-last')
    modes = ('unified', 'block', 'chat', 'vte', 'rapid-previous', 'resize-during-find', 'standalone-tab', 'find-pane-shortcut',
             *exit_modes, *workspace_exit_modes,
             'compact-command-center', 'compact-tab-filter', 'tab-button-activation', 'zoomed-close-cancel',
             'remote-reconnect-focus', 'workspace-find', 'quick-select')
    parser.add_argument('--mode', choices=modes, action='append')
    args = parser.parse_args()
    start_accessibility()
    with hold_x11_display(), tempfile.TemporaryDirectory(prefix='forge-shared-find-') as directory:
        binary = args.binary.resolve(strict=True)
        for mode in args.mode or modes:
            if mode == 'standalone-tab':
                run_standalone_tab_find(binary, Path(directory) / mode)
            elif mode in ('rapid-previous', 'resize-during-find'):
                root = Path(directory) / mode
                root.mkdir()
                run(binary, root / 'unified', 'unified', find_scenario=mode)
            elif mode == 'find-pane-shortcut':
                run_find_follows_pane_shortcut(binary, Path(directory) / mode)
            elif mode in exit_modes:
                run_terminal_exit_keeps_sidebar_focus(binary, Path(directory) / mode, mode)
            elif mode in workspace_exit_modes:
                surface, exit_kind = mode.split('-', 1)
                run_terminal_exit_keeps_workspace_focus(binary, Path(directory) / mode, surface, exit_kind)
            elif mode == 'compact-command-center':
                run_compact_command_center(binary, Path(directory) / mode)
            elif mode == 'compact-tab-filter':
                run_compact_tab_filter(binary, Path(directory) / mode)
            elif mode == 'tab-button-activation':
                run_tab_button_activation(binary, Path(directory) / mode)
            elif mode == 'zoomed-close-cancel':
                run_zoomed_close_preserves_pane(binary, Path(directory) / mode)
            elif mode == 'remote-reconnect-focus':
                run_remote_reconnect_keeps_background_tab(binary, Path(directory) / mode)
            elif mode == 'workspace-find':
                run_workspace_find_reveals_original_terminal(binary, Path(directory) / mode)
            elif mode == 'quick-select':
                run_quick_select(binary, Path(directory) / mode)
            else:
                run(binary, Path(directory) / mode, mode)
