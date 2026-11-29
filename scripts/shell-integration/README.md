# forge shell integration

Source the file matching your shell from its rc file:

| Shell | File | Source from |
|---|---|---|
| bash | `forge.bash` | `~/.bashrc` |
| zsh | `forge.zsh` | `~/.zshrc` |
| fish | `forge.fish` | `~/.config/fish/config.fish` |
| PowerShell | `forge.ps1` | `$PROFILE` |

The easiest setup does not require locating these files:

```bash
source <(forge --shell-integration bash)
```

Replace `bash` with `zsh`, `fish`, or `pwsh`. The source installer also places
these files under `${prefix}/share/forge/shell-integration/`; the Flatpak copy
is under `/app/share/forge/shell-integration/`.

Flatpak terminals launch the interactive shell on the host, where the sandbox's
`/app` path is not a dependable rc-file source. Use the application ID from the
host rc instead:

```bash
[[ $TERM_PROGRAM == forge || $TERM_PROGRAM == forge-kitty ]] && \
    source <(flatpak run io.github.beamiter.forge --shell-integration bash)
```

For fish, use
`flatpak run io.github.beamiter.forge --shell-integration fish | source` inside
the equivalent `TERM_PROGRAM` guard.

Each script emits OSC 133 (FTCS) command lifecycle marks and OSC 7 working
directory updates. Those marks let Block mode attribute output to commands and
record exact exit codes. Other terminals silently ignore the sequences.
