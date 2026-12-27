#!/usr/bin/env python3
"""Check cross-block match actions, query focus and PTY isolation on X11."""
import argparse
from pathlib import Path
import runpy
import subprocess
import tempfile

from native import Atspi, accessible_text, application_nodes, start_accessibility, wait_for
from native_jsh import send, window_for, xdotool

runtime = runpy.run_path(str(Path(__file__).with_name('test-shared-find-native.py')))
application = runtime['application']
fixture = runtime['fixture']

# A plain canonical reader retains any leaked input and never runs a command.
SHELL = r'''#!/usr/bin/python3
from pathlib import Path
prompt = '\x1b]133;A\x07context> \x1b]133;B\x07'
print(prompt, end='', flush=True)
for i in range(1, 4):
    cmd = input()
    print(f'\x1b]133;C;id=run-{i};cmdline_url={cmd}\x07start-{i}')
    print(f'before-{i}')
    print(f'probe-value-{i}')
    print(f'after-{i}')
    print(f'end-{i}')
    # Flush the next prompt boundary before the driver can type again.
    print(f'\x1b]133;D;0;id=run-{i}\x07{prompt}', end='', flush=True)
    Path(__file__).with_name('completed').write_text(str(i))
Path(__file__).with_name('receipt').write_text(input())
input()
'''


def key(*keys):
    xdotool('key', '--clearmodifiers', *keys)


def check_clipboard(expected):
    def matches():
        result = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], capture_output=True, timeout=5)
        return result.returncode == 0 and result.stdout == expected.encode()
    wait_for(f'clipboard {expected!r}', matches)


def run(binary, root, mode):
    config, env = fixture(root, mode, SHELL)
    with config.open('a') as extra:
        extra.write('jsh_update_check = "never"\n')
    with application(binary, config, env, root / 'forge.log', restore=False) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '720')

        def shown():
            return (node for node in application_nodes(pid)
                    if node.get_state_set().contains(Atspi.StateType.SHOWING))

        def screen():
            return next((node for node in shown() if node.get_description() == 'Shared active terminal'
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)), None)

        def query():
            return next((node for node in shown() if node.get_role() == Atspi.Role.ENTRY
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_attributes().get('placeholder-text', '').startswith('Browse blocks')), None)

        def button(name):
            return next((node for node in shown() if node.get_role() == Atspi.Role.PUSH_BUTTON
                         and node.get_name() == name
                         and node.get_state_set().contains(Atspi.StateType.SENSITIVE)), None)

        wait_for(f'active {mode} shell', lambda: 'context> ' in accessible_text(screen()))
        completed = root / 'completed'
        receipt = root / 'receipt'
        for i in range(1, 4):
            send(f'run-{i}')
            wait_for(f'completed command {i}', lambda: completed.exists() and completed.read_text() == str(i))

        key('ctrl+shift+g')
        entry = wait_for('focused cross-block query', query)
        xdotool('type', '--clearmodifiers', 'probe-')
        wait_for('completed results', lambda: button('Copy matches'))
        key('alt+m')
        check_clipboard('probe-value-1\nprobe-value-2\nprobe-value-3')
        key('F3', 'ctrl+shift+c')
        check_clipboard('probe-value-2')
        key('shift+F3', 'ctrl+shift+c')
        check_clipboard('probe-value-1')
        key('ctrl+End', 'ctrl+shift+c')
        check_clipboard('probe-value-3')

        # Moving the query caret must not move the selected result.
        key('Home', 'shift+Right', 'shift+Right', 'ctrl+shift+c')
        check_clipboard('pr')

        # Open a review without disturbing the query's selected prefix.
        key('alt+k')
        wait_for('context review', lambda: button('Copy context'))
        if mode == 'block':
            xdotool('windowsize', '--sync', window, '400', '640')

            def compact_review():
                control = button('Copy context')
                if control:
                    bounds = control.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
                    return bounds.x >= 0 and bounds.width > 0 and bounds.x + bounds.width <= 400

            wait_for('context action after reallocating the compact sheet', compact_review)
        key('alt+c')
        check_clipboard('start-3\nbefore-3\nprobe-value-3\nafter-3\nend-3')
        key('Escape')
        entry = wait_for('query focus after review', query)
        key('ctrl+shift+c')
        check_clipboard('pr')
        key('Right', 'ctrl+shift+c')
        check_clipboard('probe-value-3')
        key('F5')
        wait_for('fresh results', lambda: button('Copy match'))
        key('alt+m')
        check_clipboard('probe-value-1\nprobe-value-2\nprobe-value-3')
        key('ctrl+shift+c')
        check_clipboard('probe-value-3')
        assert accessible_text(entry) == 'probe-'
        assert not receipt.exists()
        key('Escape')
        wait_for('terminal focus restored', screen)
        if mode in ('block', 'chat'):
            # GTK versions expose either the visible button title or its
            # explicit accessible label. Both must identify the active range.
            def review_count():
                for count in (1, 2):
                    if button(f'Review selection ({count})') or button(f'Review {count} selected blocks'):
                        return count
                return 0

            key('ctrl+Up')
            wait_for('Ctrl+Up enters card selection', lambda: review_count() == 1)
            key('shift+Up')
            wait_for('extend the selected range', lambda: review_count() == 2)
            key('shift+Down')
            wait_for('contract the selected range', lambda: review_count() == 1)
            key('Up', 'shift+Down')
            wait_for('plain Up moves the selection anchor', lambda: review_count() == 2)
            # The first Escape belongs to the input method. Contracting
            # the range proves its original anchor survived composition.
            key('ctrl+shift+u', '4', '1', 'Escape', 'shift+Up')
            wait_for('Escape cancels preedit only', lambda: review_count() == 1)
            key('Escape')
            wait_for('the next Escape leaves card selection', lambda: screen() and not review_count())
        send('deliberate')
        wait_for('only deliberate input', lambda: receipt.exists() and receipt.stat().st_size)
        assert receipt.read_bytes() == b'deliberate', receipt.read_bytes()
        print(f'Forge {mode} preserved the selected result, clipboard and PTY input.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    args = parser.parse_args()
    start_accessibility()
    with tempfile.TemporaryDirectory(prefix='forge-context-') as directory:
        for mode in ('block', 'chat', 'unified'):
            run(args.binary.resolve(strict=True), Path(directory) / mode, mode)
