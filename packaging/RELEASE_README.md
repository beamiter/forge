# forge relocatable Linux bundle

This archive contains a prebuilt `forge` binary plus its desktop metadata,
shell integrations, example workflows, documented configuration, and welcome
notebook. It installs into the current user's `~/.local` prefix; root access is
not required. Existing configs are adopted unchanged. Later installs compare the
bundled fields with `.config.toml.installed-defaults`; only template field
changes cause a private backup and replacement. Value changes keep your config.
Use `--no-config` to skip configuration updates.

## License

forge is dual-licensed under `MIT OR Apache-2.0`. The archive includes both
canonical license texts under `share/doc/forge/`.

## Runtime requirements

This is not a statically linked or self-contained portable application. A
compatible graphical Linux system with GTK 4, libadwaita, and PCRE2
runtime libraries is required. Optional integrations include `notify-send`,
OpenSSH, Git, and a configured AI provider.

## Verify, extract, and install

From the directory containing the archive and checksum:

```bash
sha256sum --check forge-*.tar.gz.sha256
tar -xzf forge-*.tar.gz
cd forge-*/
./install.sh
```

The extracted `./uninstall.sh` uses the same `~/.local` default as the bundle
installer, removes the binary and installed assets, and preserves configuration
and state by default. Add `--purge-config` only when those user files should
also be removed; explicit `--prefix` / `--bin-dir` overrides are forwarded.
First-run configuration publication is atomic: an existing file or symlink and
a configuration created concurrently with installation are never overwritten.
Binary and support-tool upgrades are also staged beside their destinations and
renamed atomically, so an interruption keeps the previous executable intact.
The desktop entry is validated, safely quotes non-standard HOME paths, and is
published by the same no-symlink-following rename pattern.
All remaining public assets are preflighted before executable replacement and
published as `0644` files atomically; installed documentation includes both
license texts and the configuration example carried by the archive.

A running Forge process keeps the executable and GTK libraries it already
loaded. After upgrading or returning to the standard system-GTK bundle, exit
Forge normally and open it again to use the updated installation.

After installation:

```bash
forge --doctor
forge --doctor --json
forge --check-config
forge --safe-mode
forge
```

For support, `forge-support-bundle [OUTPUT_DIRECTORY]` creates a
privacy-preserving archive without network access. Review it before sharing.

## Optional Ubuntu Noble GTK runtime

The `-noble-gtk` archive carries an application-local GTK runtime that selects
Cairo automatically when GTK detects llvmpipe on X11. It's available for amd64
systems with the exact Ubuntu Noble GTK runtime and common package versions
listed by the installer. Explicit renderer choices still apply. The installer
places the library next to the Forge installation under `~/.local/lib/forge`,
and the Forge executable finds it through its own relative RUNPATH. This
keeps the shell environment and other applications on their usual library
search paths.

Use the standard bundle to return Forge to the system GTK runtime, including
after a system GTK update if a matching private build is unavailable. Private
libraries are retained across application upgrades and removed by the
uninstaller when their install receipt and contents match.

Build the optional archive from a verified downstream GTK `.deb` using
`patchelf`, `dpkg-deb` and `readelf`:

```bash
JTERM_GTK_X11_DEB=/absolute/path/to/libgtk-4-1_noble+jterm1_amd64.deb \
    TARGET=x86_64-unknown-linux-gnu \
    bash scripts/package-release.sh target/release/forge
```

Provide the matching corresponding GTK source alongside any distribution of
the optional archive. The archive includes GTK's copyright alongside Forge's
license texts.

## BUILDINFO scope

`share/doc/forge/BUILDINFO` describes the packaging context: the declared version
and target, archive timestamp, packaging checkout commit, and `rustc` found on
the packager's PATH. It is not proof of the prebuilt binary's source revision or
build compiler. The standard archive copies the prebuilt ELF as supplied.
With an explicit TARGET, packaging without an available compiler records
`rustc=unknown` and emits a warning. The existing five metadata keys are retained.

## Durable Eva handoff build profile

Normal Cargo defaults include `shared-terminal` and `eva-handoff-recovery`.
The ordinary source installer, `make build`, `make package`, `make run`, and
tagged release builds therefore retain Eva operation-to-task associations and
wait for Workspace Save acknowledgement. This does not enable the Agent Tasks
setting, approve a request, start a Provider, or change owner/admission policy.

The explicit legacy compatibility profile is
`cargo build --no-default-features --features shared-terminal --locked`; its
in-memory Eva draft path does not provide restart-safe handoff acknowledgement.
Default production and explicit compatibility profiles require separate adapter
tests. Prebuilt `--binary` installation and `package-release.sh` do not rebuild
or certify input features: retain the actual Cargo artifact receipt. Nix-built
binaries require their Nix runtime closure; portable archives require a system
GTK toolchain.
