#!/usr/bin/env python3
"""Check the committed production source identity without resolving dependencies.

This is a source-consistency gate, not a build or runtime acceptance test.
The runtime helper shared-core-path.py additionally checks Cargo metadata.
"""
import argparse
import json
from pathlib import Path
import re
import tomllib


def require(condition: bool, message: str) -> None:
    """Enforce a source invariant even when Python assertions are disabled."""
    if not condition:
        raise ValueError(message)


def check(root: Path) -> str:
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    dep = manifest["dependencies"]["jterm_core"]
    rev = dep.get("rev", "")
    require(isinstance(rev, str) and re.fullmatch(r"[0-9a-f]{40}", rev), "core requires a full commit SHA")
    require(dep.get("git") == "https://github.com/beamiter/jterm_core.git", "unexpected core repository")
    require("path" not in dep, "production core cannot use a path dependency")
    dev = manifest["dev-dependencies"]["jterm_core"]
    require(all(dev.get(key) == dep.get(key) for key in ("git", "rev", "version")), "test and runtime core pins differ")
    linux_dependencies = manifest["target"]['cfg(target_os = "linux")']["dependencies"]
    siblings = {
        "jterm_engine": manifest["dependencies"]["jterm_engine"],
        "jterm_gtk_view": manifest["dependencies"]["jterm_gtk_view"],
        "jterm_runtime": linux_dependencies["jterm_runtime"],
    }
    for name, dependency in siblings.items():
        require(
            "path" not in dependency and all(dependency.get(key) == dep[key] for key in ("git", "rev")),
            f"{name} pin differs from Core",
        )
    configs = [manifest]
    config = root / ".cargo/config.toml"
    if config.exists():
        configs.append(tomllib.loads(config.read_text()))
    for config in configs:
        require(
            not any(
                {"jterm_core", *siblings} & entries.keys()
                for entries in config.get("patch", {}).values()
            ),
            "committed core patch overrides the production pin",
        )
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    cores = [package for package in packages if package["name"] == "jterm_core"]
    require(len(cores) == 1, "lockfile must contain exactly one core")
    source = f"git+{dep['git']}?rev={rev}#{rev}"
    require(cores[0].get("source") == source, "locked core source differs from manifest")
    for name in siblings:
        locked = [package for package in packages if package["name"] == name]
        require(len(locked) == 1 and locked[0].get("source") == source,
                f"locked {name} source differs from Core")
    policy = tomllib.loads((root / "deny.toml").read_text())
    require(f"{dep['git']}?rev={rev}" in policy["sources"]["allow-git"], "dependency policy does not allow the exact core pin")
    flatpak = json.loads((root / "packaging/flatpak/cargo-sources.json").read_text())
    sources = [entry for entry in flatpak if entry.get("url", "").removesuffix(".git") == dep["git"].removesuffix(".git")]
    require(len(sources) == 1 and sources[0].get("commit") == rev, "Flatpak does not fetch the exact locked core")
    nix = (root / "flake.nix").read_text()
    require(source in nix and '"jterm_core-0.2.0"' in nix, "Nix lacks the pinned core source hash")
    require("jterm-core-src.tar.gz" not in nix, "Nix substitutes a bundled core for the production pin")
    receipt = json.loads((root / "packaging/jterm-core-production.json").read_text())
    require(receipt.get("repository") == dep["git"] and receipt.get("revision") == rev,
            "production source receipt differs from manifest")
    nar = receipt.get("source_nar_sha256", "")
    require(isinstance(nar, str) and re.fullmatch(r"sha256-[A-Za-z0-9+/]{43}=", nar),
            "production source receipt lacks a valid NAR hash")
    nix_hashes = re.findall(r'"jterm_core-0\.2\.0"\s*=\s*"([^"]+)"', nix)
    require(nix_hashes == [nar], "Nix source hash differs from production receipt")
    harness = root / "scripts/mission-acceptance/harness"
    fixture = tomllib.loads((harness / "Cargo.toml").read_text())["dependencies"]["jterm_core"]
    require(fixture.get("git") == dep["git"] and fixture.get("rev") == rev and "path" not in fixture, "mission harness core pin differs")
    fixture_packages = tomllib.loads((harness / "Cargo.lock").read_text())["package"]
    fixture_cores = [p for p in fixture_packages if p["name"] == "jterm_core"]
    require(len(fixture_cores) == 1 and fixture_cores[0].get("source") == source, "mission harness locked source differs")
    return rev


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    try:
        revision = check(args.root)
    except (AttributeError, IndexError, KeyError, TypeError, ValueError, OSError) as error:
        raise SystemExit(f"Shared-core pin mismatch: {error}") from error
    print(f"Production core source is consistent: {revision}")
