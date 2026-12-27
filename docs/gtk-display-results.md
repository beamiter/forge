# Complete isolated GTK regression results

`bash scripts/test-gtk-display.sh` runs the full GTK registry. The runner
builds the library tests once, reads the current executable from Cargo's
artifact stream, and keeps a private hard link for the duration of the run.
Filesystems without hard links use a private copy instead.
It checks every registered name against that executable before running any
display case. A failed build, missing or ambiguous executable, or stale test
name stops the run immediately.

To repeat specific failures, pass their exact registered names in the order
you want to run them. Unknown and duplicate names fail before any case runs.

```sh
bash scripts/test-gtk-display.sh \
  ui::command_palette::tests::compact_palette_opening_preserves_edits_and_explicit_focus \
  quick_select_dialog::interaction_tests::filtered_navigation_and_preedit_keep_the_current_row
```

Each registered case retains its fresh process, Xvfb display, session bus,
accessibility/IME environment, and exact libtest filter. A failed case is
recorded and later cases still execute. This prevents an unrelated early failure
from hiding later Chat layout and input regressions. The final report includes
passing/total counts and every failed case's original exit status. The runner
exits with the **first original nonzero status**: later successes or optional
crash diagnostics cannot turn the job green. Cases are not retried by this change.

The optional F08 diagnostic replay uses the same executable and keeps the
original build's artifact stream. Each case has a 120-second timeout and
the replay has a 240-second timeout. A cancelled overall job may still lack
results for later cases and must not be reported as a complete run.

Run `python3 scripts/test-gtk-display-contract.py` to exercise the actual runner
with fake tools on a closed PATH. It checks single-build reuse, exact case
selection, artifact validation, all-success, early/multiple failures,
child timeout/signal statuses, diagnostic failure preservation, preflight
failures, environment isolation and foreground-group cancellation. This test
uses no GTK, D-Bus, Xvfb, GDB, or real Cargo. Its pass validates shell control
flow only, **not native GUI behavior**.
