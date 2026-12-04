#!/usr/bin/env python3
"""Pure command/source contracts: no apt, sudo, network, or installed Ubuntu keyring."""
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = (ROOT / 'scripts/install-native-ci-dependencies.sh').read_text()
KEYRING = '/usr/share/keyrings/ubuntu-archive-keyring.gpg'
PACKAGES = ['pkg-config', 'libgtk-4-dev', 'libadwaita-1-dev', 'libpcre2-dev']


@unittest.skipUnless(sys.platform.startswith('linux'), 'Ubuntu bootstrap uses GNU mktemp/timeout')
class Bootstrap(unittest.TestCase):
    def invoke(self, *, release='ID=ubuntu\nVERSION_CODENAME=noble\n', arch='amd64', budget='390', fail='', delay=False):
        self.assertIn('keyring=' + KEYRING, SOURCE)
        with tempfile.TemporaryDirectory(prefix="forge-apt-quote'$()-`-") as directory:
            root = Path(directory)
            release_path, keyring = root / 'os-release', root / 'keyring'
            release_path.write_text(release)
            keyring.write_text('mock keyring for command contracts only')
            script = root / 'install.sh'
            script.write_text(SOURCE.replace('/etc/os-release', shlex.quote(str(release_path)))
                              .replace(KEYRING, shlex.quote(str(keyring))))
            def executable(name, text):
                path = root / name
                path.write_text(text)
                path.chmod(0o700)
            executable('dpkg', '#!/bin/sh\nprintf "%s\\n" ' + shlex.quote(arch) + '\n')
            executable('sudo', '#!/bin/sh\n[ "$1" != -n ] || shift\nexec "$@"\n')
            executable('timeout', f'''#!{sys.executable}
import json, os, subprocess, sys
args=sys.argv[1:]
with open(os.environ['FIXTURE_LOG'],'a') as out: out.write(json.dumps({{'timeout':args[:2]}})+'\\n')
sys.exit(subprocess.call(args[2:]))
''')
            executable('apt-get', f'''#!{sys.executable}
import json, os, pathlib, sys, time
args=sys.argv[1:]
path=next(arg.split('=',1)[1] for arg in args if arg.startswith('Dir::Etc::sourcelist='))
with open(os.environ['FIXTURE_LOG'],'a') as out:
 out.write(json.dumps({{'args':args,'path':path,'sources':pathlib.Path(path).read_text()}})+'\\n')
if os.environ['FIXTURE_DELAY']=='1' and 'update' in args: time.sleep(1.1)
sys.exit(42 if os.environ['FIXTURE_FAIL'] and os.environ['FIXTURE_FAIL'] in args else 0)
''')
            # Probe the absolute mock first. A noexec TMPDIR must never make
            # PATH silently fall through to the developer's real sudo.
            try:
                subprocess.run([str(root / 'sudo'), 'true'], check=True, timeout=2)
            except PermissionError:
                self.skipTest('command fixture requires an executable temporary directory')
            log = root / 'calls'
            env = dict(os.environ, PATH=str(root) + ':' + os.environ['PATH'], TMPDIR=str(root),
                       FIXTURE_LOG=str(log), FIXTURE_FAIL=fail, FIXTURE_DELAY=str(int(delay)),
                       FORGE_NATIVE_APT_BUDGET_SECONDS=budget)
            result = subprocess.run(['bash', str(script), *PACKAGES], env=env, capture_output=True, text=True, timeout=10)
            calls = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
            for call in calls:
                if 'path' in call:
                    self.assertFalse(Path(call['path']).exists(), 'temporary source must be unlinked')
            return result, calls, keyring

    def test_signed_official_sources_bounded_commands_and_exact_packages(self):
        result, calls, keyring = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        apt = [call for call in calls if 'args' in call]
        self.assertEqual(len(apt), 2)
        self.assertEqual(apt[0]['path'], apt[1]['path'])
        self.assertEqual(apt[0]['sources'], apt[1]['sources'])
        sources = apt[0]['sources']
        self.assertIn('URIs: https://archive.ubuntu.com/ubuntu\nSuites: noble noble-updates noble-backports', sources)
        self.assertIn('URIs: https://security.ubuntu.com/ubuntu\nSuites: noble-security', sources)
        for field in ['Components: main restricted universe multiverse', 'Architectures: amd64', 'Signed-By: ' + str(keyring)]:
            self.assertEqual(sources.count(field), 2)
        self.assertNotRegex(sources, r'azure|trusted=|http:')
        for call in apt:
            for option in ['Dir::Etc::sourceparts=-', 'Acquire::Retries=1', 'Acquire::http::Timeout=15',
                           'Acquire::https::Timeout=15', 'Acquire::AllowInsecureRepositories=false',
                           'Acquire::AllowDowngradeToInsecureRepositories=false', 'APT::Get::AllowUnauthenticated=false']:
                self.assertIn(option, call['args'])
        self.assertIn('APT::Update::Error-Mode=any', apt[0]['args'])
        self.assertEqual(apt[1]['args'][apt[1]['args'].index('install'):],
                         ['install', '--yes', '--no-install-recommends', '--', *PACKAGES])
        self.assertEqual(calls[0]['timeout'], ['--kill-after=5s', '390s'])
        self.assertLessEqual(int(calls[-2]['timeout'][1][:-1]), 390)

    def test_invalid_platform_budget_and_update_failure_never_install(self):
        for options in [dict(release='ID=debian\nVERSION_CODENAME=noble\n'),
                        dict(release='ID=ubuntu\nVERSION_CODENAME=other\n'), dict(arch='arm64'),
                        dict(budget='0'), dict(budget='631'), dict(budget='390;false')]:
            with self.subTest(options=options):
                result, calls, _ = self.invoke(**options)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [])
        result, calls, _ = self.invoke(fail='update')
        self.assertEqual(result.returncode, 42)
        self.assertEqual(len([call for call in calls if 'args' in call]), 1)

    def test_update_time_is_deducted_from_one_shared_deadline(self):
        result, calls, _ = self.invoke(budget='30', delay=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls[0]['timeout'][1], '30s')
        self.assertLess(int(calls[-2]['timeout'][1][:-1]), 30)

    def test_only_the_four_pinned_jobs_use_the_helper_and_keep_packages(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        jobs = dict(re.findall(r'^  ([a-z0-9-]+):\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)', workflow, re.M | re.S))
        self.assertEqual(workflow.count('name: Install GTK build dependencies'), 4)
        for job in ['clippy', 'rustdoc', 'test', 'release-build']:
            section = jobs[job]
            self.assertIn('runs-on: ubuntu-24.04\n', section)
            self.assertRegex(section, r'name: Install GTK build dependencies\n        timeout-minutes: 7\n')
            command = re.search(r'          bash scripts/install-native-ci-dependencies.sh \\\n((?:            .*(?:\n|$))+)', section).group(0)
            actual = shlex.split(command.replace('\\\n', ' '))[2:]
            expected = PACKAGES.copy()
            if job != 'release-build': expected.insert(3, 'libvte-2.91-gtk4-dev')
            self.assertEqual(actual, expected)


if __name__ == '__main__':
    unittest.main()
