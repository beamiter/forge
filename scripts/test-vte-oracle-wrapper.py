#!/usr/bin/env python3
"""Check the real oracle wrapper's source links and Cargo argv without building GTK."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def oracle_checkout():
    with tempfile.TemporaryDirectory(prefix="forge-oracle-contract-") as tmp:
        repo = Path(tmp)
        oracle = repo / "tools" / "vte-oracle"
        oracle.mkdir(parents=True)
        for name in ("run.py", "lock-packages.toml"):
            shutil.copyfile(ROOT / "tools" / "vte-oracle" / name, oracle / name)
        for name in ("Cargo.toml", "Cargo.lock"):
            shutil.copyfile(ROOT / name, repo / name)

        cargo = repo / "cargo"
        cargo.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "print(json.dumps(sys.argv[1:]))\n"
            "sys.exit(23)\n"
        )
        cargo.chmod(0o700)
        env = {**os.environ, "PATH": str(repo)}
        yield repo, oracle, env


class OracleWrapper(unittest.TestCase):
    def test_reused_overlay_reads_only_the_current_checkout(self):
        with oracle_checkout() as (repo, oracle, env):
            old = repo / "previous checkout"
            overlay = repo / "target/vte-oracle/source"
            overlay.mkdir(parents=True)
            for name in ("src", "tests"):
                (old / name).mkdir(parents=True)
                (overlay / name).symlink_to(old / name, target_is_directory=True)
            (old / "src/lib.rs").write_text("stale")
            (repo / "src").mkdir()
            (repo / "src/lib.rs").write_text("current")
            (repo / "build.rs").write_text("current build")
            (overlay / "build.rs").symlink_to(old / "missing build.rs")

            # A copied target directory can contain valid absolute links to
            # another checkout as well as dangling links after a move.
            result = subprocess.run(
                [sys.executable, str(oracle / "run.py"), "test", "--lib"],
                env=env, capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 23, result.stderr)
            self.assertEqual((overlay / "src/lib.rs").read_text(), "current")
            self.assertEqual((overlay / "build.rs").read_text(), "current build")
            self.assertFalse((overlay / "tests").is_symlink())
            self.assertEqual((old / "src/lib.rs").read_text(), "stale")

    def test_locked_is_added_once_before_harness_arguments(self):
        with oracle_checkout() as (repo, oracle, env):
            manifest = str(repo / "target/vte-oracle/source/Cargo.toml")
            for subcommand, args, cargo_args, harness in (
                ("test", ["--lib"], ["--lib"], []),
                ("test", ["--lib", "--features", "shared-terminal", "--locked", "--no-run"],
                 ["--lib", "--features", "shared-terminal", "--no-run"], []),
                ("test", ["--lib", "--features", "shared-terminal", "--locked", "--", "--ignored", "--list"],
                 ["--lib", "--features", "shared-terminal"], ["--", "--ignored", "--list"]),
                ("test", ["--lib", "--", "--locked"], ["--lib"], ["--", "--locked"]),
                ("test", ["--locked", "--", "--locked"], [], ["--", "--locked"]),
                ("check", ["--locked"], [], []),
                ("clippy", ["--", "-D", "warnings"], [], ["--", "-D", "warnings"]),
            ):
                with self.subTest(subcommand=subcommand, args=args):
                    result = subprocess.run(
                        [sys.executable, str(oracle / "run.py"), subcommand, *args],
                        env=env, capture_output=True, text=True, timeout=10,
                    )
                    self.assertEqual(result.returncode, 23, result.stderr)
                    self.assertEqual(json.loads(result.stdout), [
                        subcommand, "--manifest-path", manifest, "--locked", "--features",
                        "vte-oracle", *cargo_args, *harness,
                    ])


if __name__ == "__main__":
    unittest.main()
