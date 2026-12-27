# forge Architecture

## Process entry and headless commands

`src/bin/forge.rs` is intentionally tiny and delegates to the library application. `src/cli.rs` handles help, version, human/JSON config validation and diagnostics, config initialization/backup recovery, shell-integration output, and launch overrides before GTK initialization. Headless operations therefore remain usable over SSH and in CI. A normal launch enters `src/main.rs`, which builds the libadwaita application and the shared `UiState`.

## Font resolution

`src/font.rs` checks the display's Pango family catalog after GTK initialization.
Only an unavailable, standalone default `JetBrainsMono Nerd Font Mono` family is
replaced with `Monospace` at rendering time, before icon fallback is appended. Generated Pango family-list separators contain no added whitespace: `set_family` treats that whitespace as part of the fallback name. CSS quoting/separators remain a separate path.
The availability result is cached for the process lifetime; restart after installing
a new font. The Pango description retains its size, weight and style, and config
is never rewritten. Custom family names and lists keep their existing behavior.

Font zoom has two independently persisted effective scales: content `font_scale`
and top-bar/sidebar `chrome_font_scale`. UI base size is stored independently as
`chrome_font_size`, a size-only Pango description retaining fractional points or
absolute pixels. Both UI values inherit legacy values once during config loading.
Capture-phase scroll controllers attach to disjoint region roots (top handle,
left sidebar, right AI/Tasks stack, center notebook/search column, bottom bar), so pointer ancestry
selects the group and consumes Ctrl+wheel before Block/VTE handlers. Window-level overlays and separate dialogs have no
underlying-region zoom handler. Native popup routing and GTK visual behavior
require a display-backed acceptance pass; headless routing guards do not prove them. Surface deltas normalize through the pinned shared
wheel constant, preserving fractional steps. Separate idle slots coalesce rendering;
the existing config debounce persists both values in one atomic snapshot.

## Terminal models

forge has two explicit terminal models:

- **VTE mode** attaches a GTK VTE widget directly to a PTY and supports conventional split panes.
- **Block mode**, the default, owns its PTY and reader lifecycle in `TermView`, parses shell integration markers, and renders commands and output as searchable finished blocks plus one live terminal.

`PaneLeaf` is the backend-neutral ownership boundary. It exposes the visible root, live input surface, PTY/shell process probe, cwd/restorable command, focus, and teardown without discovering an arbitrary nested VTE widget. A split inherits the focused leaf's backend: Block creates a Block sibling and VTE creates a VTE sibling; both can be nested in the same pane tree. Close paths scan every leaf, restore zoomed trees before mutation, confirm foreground work, and terminate the corresponding process group.

## UI composition

Workspace sidebar allocation uses `Layout::for_size_with_sidebars` with the
saved content widths and six-pixel native GtkPaned handles. `sidebar_resize`
distinguishes pointer/keyboard intent from allocation: only accepted user edits
update Config, while temporary clamps and drawer transitions retain preferences.
Pointer resizing leaves native editor focus in place. Inspector reparenting
retires cancelled gestures before queuing a reflow, avoiding nested GTK mutations.

Application-owned popovers carry `forge-popup`; `reference_popovers.css` styles
those menus and GTK-generated dropdown popovers from the reference shell's
chrome tokens. This provider shares the shell's priority above terminal-palette
CSS, while `role_font_css` keeps popup text in the independent UI font group.
Terminal-palette menu styling remains the fallback outside the reference shell.
App-owned palettes, Settings and editor dialogs opt into `forge-workspace-dialog`;
`reference_dialogs.css` styles their sheet/header/cards and form states. Adwaita's
full-allocation dialog root remains transparent so its scrim preserves the main
workspace behind the content sheet. The modern header search palette constructs
its dialog through `command_palette::unified_palette_dialog`; its native test
checks the scope on that actual production builder for actions/history/workflow
modes. New app-owned alerts, retained-search preview, editor Quick Open and
notebook/review windows use the same explicit opt-in.

`UiState` coordinates tabs, panes, sidebars, search, configuration reloads, and actions. The file sidebar uses GTK4's supported model-view stack: `gio::ListStore`, `TreeListModel`, `ListView`, and `TreeExpander`, with a `MultiSelection` driving batch operations (ctrl+click/shift+click come from GTK; right-click on a selected row applies Delete/Copy/Cut/Copy Path to the whole selection, Delete confirms with a count and up to five names, and batch paste/delete continue past per-item failures into a summary toast; a cut deletes only successfully transferred sources). A header toggle opens a type-to-filter row: the tree wraps in a `FilterListModel` whose predicate consults a visible-path set (case-insensitive name matches plus their ancestors) computed from the loaded child stores only — filtering triggers no scans, auto-expands materialized ancestors of matches, and restores prior expansion on clear. Directory scans run on named worker threads; generation checks prevent stale results from repopulating a changed root. Listing and file operations dispatch through `ui::remote_fs`, so the same tree browses the local disk or any configured ssh/docker remote host: a fixed POSIX sh probe script (protocol v3) runs on the far side through the system `ssh`/`docker` binaries (script as one `sh -c` argv element, single-quote-escaped positional parameters, bounded output, hard timeouts) and its NUL-separated listing is parsed back. A header selector switches location; remote start-directory discovery uses the bounded file-op worker rather than GTK's thread, and a terminal button opens a local tab at the visible root or the selected managed SSH/Docker profile. Because `FsLocation::Remote` is index-backed, every settings/reload update reconciles it and the file clipboard by exact full-profile identity: a unique reorder remaps, while removal/replacement/ambiguity clears the old remote state and returns Local. Dropdown model rebuilds suppress their intermediate selection notifications, and every context menu/name/delete intent carries its originating generation plus location, so a dialog left open across a root/target switch cannot apply its old absolute path to the new backend. Copy/Cut also receives a monotonic intent id: a delayed Paste menu resolves that id through the live, already-reconciled clipboard before starting, and a slow cut completion can retire only the same intent, including across a safe profile reorder. Managed-tab OSC 7 following first distinguishes the focused local or remote split leaf, then resolves one validated current profile by full identity (only a restored tab has an explicit per-tab session override), never by display name. A right-click menu offers New File/Folder, Rename, Delete, Copy, Cut, Copy Path, Paste and Refresh on both backends. Paste across locations streams between filesystems without buffering whole payloads (512 MiB cap): `cat`/`put` for files, `tar`/`untar` for directories, and a local-temp relay between two remote hosts; a cut across locations copies first and deletes the source only after the transfer landed. Directory uploads fail closed: the v3 `untar <dir> <name>` refuses an existing `<dir>/<name>` before extracting (a microscopic check-to-extract TOCTOU window remains, documented in the probe header), and a `stat` probe provides the friendly pre-flight refusal. Transfers report throttled progress into a persistent toast (bytes, plus the known total for file uploads) and carry a Cancel action: a shared token kills the in-flight child on the same path as the timeout, partial local temps are unlinked, and the outcome is a neutral "Cancelled" rather than an error. Dropping local files/folders from the OS file manager onto the tree imports them (`gtk4::DropTarget` on `Gdk::FileList` only, hover-highlighting the target row): the drop is planned up-front and refused wholesale beyond 256 items or the 512 MiB byte cap (bounded metadata walk, no symlinked-dir following), then per-item recursive copies (local) or streaming uploads (remote) run on the op worker with the same progress/cancel wiring and a failure summary toast. After a mutation only the affected parent directories are re-listed, with a minimal-diff update that keeps surviving rows' identity so expansion state elsewhere in the tree is preserved; a focused managed remote pane that reports its cwd through OSC 7 pulls the tree onto its uniquely matched current host, while a local sibling follows its own local cwd.

When applying a directory scan, Files matches the old rows to the sorted
entries by path, name and type. Each changed run between surviving rows
produces one list splice. Transient status rows can share a splice with
deleted entries but never count as deleted files. Surviving rows retain
their identity and relative order, including ties in the sort key.

The Files menu locates its target by binary search over the filtered
model's original tree positions and verifies row identity. Only a click on
a selected row captures the batch. Callbacks share a single immutable
snapshot. The popover detaches on the next GTK idle callback so the window
can first move focus off the dismissed menu.

Delayed file actions validate their targets against the unfiltered
`TreeListModel`. The check borrows the requested paths, grouped by file type,
and visits rows until all distinct targets match. A name filter can hide
a valid row. Collapsing its parent removes the row from the flattened
tree, so a pending action on it fails. Status rows never satisfy a target.

The bottom-bar renderer keeps shared composed segment text intact. Only Cwd
and Git labels use native middle ellipsization and full-text tooltips, so long
metadata can shrink without changing grid, exit or tab segment allocation.

The unified palette keeps fuzzy ranking in a pure data layer and combines actions, metadata-only JSONL command history, YAML/TOML workflows, and the review-first natural-language command entry. Prefixes select one source without creating separate search implementations. A `?` request captures one Block `TermView`, shell/cwd and optional selected Block, sends bounded JSON-encoded untrusted context through a cancellable provider request, and renders Stop/Retry/Regenerate plus the result inline instead of mutating AI Chat history or opening a modal.

Each palette opening captures the active pane's recent commands and merges
the JSONL tail in the background when disk history is enabled. The snapshot
holds up to 2,000 validated commands keyed by exact text, with pane records
taking precedence. History mode can filter by working directory and either
status or exact exit code before fuzzy ranking. The ranker scores full
commands, breaks ties by snapshot order and builds labels only for visible results.
Up to eight literal command and directory conditions can include or exclude
case-sensitive substrings. History mode keeps the sorted scores and indices
for the current query. Switching pages builds up to 100 rows from that list
without rescoring. A new query resets the page. A background refresh rebuilds
the index and follows the full selected command across page boundaries.
Directory conditions operate only on the stored path. The `cwd:` operator
matches a substring, `dir:` compares whole paths and `tree:` also allows
descendants at a separator boundary. No condition resolves symlinks or
reads the filesystem.
Rows share the full command text with the snapshot. The footer shows page
buttons only for multiple pages and disables each at its boundary. Clicks
and keyboard shortcuts consult the same input method composition state.

The native Shell Agent captures one active Block `TermView` as its target and surfaces its cwd, provider/model, shell, safety state, turn budget, transcript, and the persistent review-first command-correction toggle. Selected Block data and pane environment metadata are byte-bounded, JSON-encoded, and carried only as explicitly untrusted user-role context; truncation is visible in the context chip. A pure bounded state machine accepts only strict JSON `say`, `run`, or `done` actions and compacts its own transcript to 128 KiB/128 entries; unknown fields, prose, stale proposal IDs, invalid transitions, multi-line/control-character commands, and malformed transitions fail closed. Natural-language suggestions, corrections and Agent proposals share one GTK command-review component for edit validation, live risk presentation, copy and primary-action semantics. Only an explicit **Approve & Run** may enter the execution transition; **Insert only** instead records a non-executed manual-review transition and writes no Enter. Execution preserves the exact approved visible text, recomputes risk after edits and common shell wrappers, requires a second exact-command confirmation for recognized dangerous operations, refuses approval unless the pinned prompt is idle and empty, then correlates the resulting finished block before feeding its bounded observation back into the next turn.

The AI panel presents one reusable, 1 MiB-bounded visible transcript/composer and a searchable Chats library rather than retaining a GTK widget tree per conversation. A stable chat ID selects the model rendered into that surface. **New chat** inserts and selects a new record without mutating older chats; automatic titles and explicit rename, archive/unarchive, and confirmed-delete transitions are model operations. Draft text, provider-bound Block context, archive state, request generation, cancellation and retry payloads belong to each chat, not to the shared widgets. Active and pending-retry Block context is always represented by a clearable chip; shutdown promotes memory-only Block retry state into durable draft/context.

## Asynchronous boundaries

GTK widgets are only mutated on the main context. PTY reads, directory enumeration, Git metadata, notifications, AI/Agent transport, Notebook cells, and remote work happen outside the UI thread and return bounded results. AI transport has a four-request global permit bound, cancellable queueing, bounded request history/response pipes, and a short shutdown barrier that lets the worker kill and reap curl before application teardown. Every AI response carries its originating stable chat ID and request generation: switching chats only changes rendering, while stopping or deleting a chat makes its late response a no-op. Agent turn cancellation uses the same transport token while keeping session cancellation distinct; neither path silently authorizes or reinterprets a late reply. Notebook cells run in isolated process groups, stream stdout/stderr through bounded UI updates, and are cancelled as a group. Callbacks that outlive a tab are explicitly removed or guarded by weak references/generations.

## Persistence

Each process owns one active window snapshot. A snapshot becomes available to a future process only after graceful shutdown, using an atomic rename from `.active` to `.state`. Launches atomically claim one ready snapshot, stale active snapshots are recovered after their owner PID exits, and legacy `tabs.state` is migrated without allowing two processes to restore it. Ready snapshots are retained with a bounded count. Tab restore retains at most 32 original tab indices alongside the accepted layouts, remapping the saved active page after invalid or over-budget layouts are rejected. A rejected selection falls back to its nearest surviving predecessor, or the first survivor; metadata appearing after the tab cap is still read without decoding additional layouts. The same snapshot carries AI schema v2: the current selection plus at most 50 stable chat metadata records, each with archive state, draft, provider-bound Block context, and at most 100 complete user/assistant turns. Schema v1 single-chat payloads migrate automatically; malformed or future AI payloads are discarded independently so tab recovery still succeeds. In-flight user turns never become apparently completed restored conversations.

The entire compact AI collection, not each chat independently, has an 8 MiB JSON ceiling. Collection compaction preserves chat metadata and removes only the oldest complete user/assistant pairs, never an in-flight trailing user turn, while marking affected chats `truncated` so data loss is visible. The line-oriented state envelope keeps the existing 20 MiB Pane/Tab budget and adds a dedicated 64 KiB metadata reserve; exact escaped-size compaction uses that headroom and fails closed against the last known-good file if invariants cannot be met. Persistence redaction is collection-wide and includes active, non-active, archived, and draft/context data. In-flight questions are represented as recoverable drafts, never completed turns, and final window close flushes the draft debounce. Safe mode neither restores nor publishes the collection; `--no-restore` retains its existing fresh, persistable-workspace behavior.

Window-state parsing records whether complete layouts were omitted without changing the public parser or selected-tab remapping. The startup loader combines this signal with AI-payload rejection and moves the source aside once before autosave. A failed recovery move blocks session writes for the process's immutable active path; normal saves, preserved-workspace AI refreshes, and publication recheck this gate when they execute. Successful actual reload or a genuinely missing source restores write authority. Recovery copies retain the existing eight-file pruning policy; this is bounded recovery, not indefinite archival.

The **Saved windows** dialog uses the same inventory and inspection routines
as the CLI. Both run off the GTK thread. Only a restorable, inspected ID
enables opening. Reloading the inventory or changing selection clears the
review and resets the optional starting tab. A refresh follows the selected
ID across changes in sort order. The clipboard action copies only that ID.
Before launching, the dialog checks the selected file's metadata on a
worker so a missing or replaced snapshot can be handled in place.
Opening runs the current
executable with `--restore-window`, a validated ID and optionally
`--restore-tab N`. The child consumes a private record of the file identity,
change time and size before capturing the environment for PTY children.
The CLI inspection report omits this record. The child checks it against
the opened file and validates the one-based tab number against the surviving
layouts before claiming the snapshot. The override changes only the initial
selection. Safe mode blocks both discovery and dispatch.

The read-only `--list-windows` inventory returns ready file IDs, modification
times and sizes without parsing their contents. Shell completions call
`--list-windows --ids` for a newline-delimited stream of numeric IDs in
inventory order. The scan finishes before writing the first ID, so a failed
scan cannot produce a partial set of candidates. `--inspect-window ID` opens
one ready snapshot and runs the same bounded decoder as restore. It checks
the file identity again after reading. Each validated tab projects to a
binary tree of anonymous panes, columns and rows. The text CLI, the
starting tab preview and the drop-down thumbnails use the same tree.
Default JSON serializes only its leaf count per tab. Explicit
`--inspect-window ID --json --layouts` adds the trees as `window.layouts`
in the same surviving tab order. An unknown saved selection has no thumbnail.
The diagram weights each side of a split by its pane count, keeping even
deep splits visible without the original allocation. It retains no titles,
paths, commands, session IDs or divider positions. The report also records
the remapped one-based selection, layout omissions and conversation status.
Inspection neither claims nor reserves the snapshot. An explicit restore accepts
only the numeric ID from the original or current naming scheme. It reads
a bounded regular file and validates that it contains restorable data
before claiming the entry with a no-replace rename. The loader verifies
the claimed file identity before installing the parsed state. Explicit
selection skips automatic migration and fallback to a different window.

Window snapshot scans inspect at most 4,096 directory entries. Restore orders
candidates by a single sample of each modification time, breaking ties by
path. Retention checks ready snapshots and recovery copies in one pass and
rechecks each removal candidate's device, inode and change time. Retention
skips pruning if its scan is incomplete, and `--doctor` reports unknown
counts if its own scan is incomplete.

The Block history worker publishes its result to the shared load state before
signalling a one-shot channel. A GLib task holds a weak pane reference and
applies the result on the main context. Clear, Retry and pane teardown abort
any pending delivery. A save queued before delivery still has its own lease
on the shared result.

Block history can arrive after a live command has finished. The pane prepends
the restored data and widgets, then applies the current filter once to the
combined stream. Hidden cards contribute zero height. The alternate screen
keeps ownership of the viewport until it exits.

Runtime IDs identify cards but can arrive out of document order. Delete keeps
the preceding card ID for each removed item. Undo restores neighbors in order.
If a pending load prepends history after the first live card was removed, the
newest restored card becomes its predecessor. Undo resolves the predecessor
IDs to insertion points and merges the deleted ranges in one pass. It skips
building widgets for cards beyond the count limit and mounts only cards
that also survive the byte limit. If none would survive, both the current
history and the undo entry remain intact.

A Clear toast keeps a weak reference to the identity of a single Clear.
Retry preserves that identity. Empty clears leave the slot alone. A later
removal invalidates the old toast even if the same card IDs were removed
again. The command palette always acts on the current slot.

The history writer checks the reader's field limits before serialization.
It stages complete length-prefixed frames in memory up to 64 KiB and spills
larger batches to an unlinked file in the same directory. Encoded and decoded
lengths identify the newest complete suffix within both byte limits. The
writer copies that range into the atomic replacement file, treating a short
copy as a failed save.

Block-history load failures retain their small failure outcome after GTK consumption and after the last pre-apply save lease, so explicit Retry still chooses reload. Successful loaded documents release their reservations as before; explicit Clear discards failed state. Explicit retry saves carry a fresh-diagnostic request through same-key coalescing and generation checks, while normal autosaves remain deduplicated. Retry-triggered load failures use the persistent history surface.

Unified zone-history persistence binds save authority to the exact path that was restored. Missing, valid-empty, and restored documents permit ordinary writes; unobserved paths, unsupported versions, damaged documents, read failures, and incomplete restores do not. A bounded suffix returned after shedding records or output is distinguished from a genuinely empty document, so closing that pane cannot erase its unreplayed source bytes. A failed restore remains fail-closed through empty shutdown and later writes, even after an external repair, until real replay/reopen occurs. Version detection precedes decoding today's zone schema. A bounded sequence visitor validates every record while retaining at most the newest 64 in a fixed-capacity queue, without trusting size hints or allocating the complete record array. Snapshot-byte compaction runs after count eviction so output is not discarded prematurely; any eviction keeps the restore incomplete and the source file protected. A persistent native pane notice explains preservation and recovery; it does not delete, repair, or reinterpret the file.

Session snapshots and Block history use owner-only Unix permissions. File contents are written to a uniquely created sibling temporary file, synced, atomically renamed, and followed by a directory sync where applicable. Parsers retain legacy compatibility and reject pathological record sizes. Safe mode and fresh-workspace launches do not restore the AI payload. The separate JSONL command index deliberately stores no output and enforces record/file bounds.

## Native and Flatpak execution boundary

Native builds execute shells and helper tools directly. Flatpak builds keep the
GTK process sandboxed but route interactive shells, SSH, Git metadata, curl, and
notifications through a single `host` module backed by
`flatpak-spawn --host --watch-bus`. Cwd and selected environment values are
encoded as argv options before process creation, so VTE and Block PTYs share the
same explicit host boundary and cleanup rules. The stable application ID is
`io.github.beamiter.forge`.

The Flatpak is intentionally granted host filesystem and command access because a
terminal emulator is not a command sandbox. That authority is documented and
validated rather than hidden behind a package that only works inside its own
container. Runtime assets live under `/app/share/forge`; explicit environment
paths make them discoverable without copying examples into user data.

## Configuration and observability

Configuration is parsed and semantically validated before replacing the active runtime value. Writes take an advisory lock, compare the exact loaded revision, preserve two valid rotating backups, and use private durable atomic replacement. Conflicts and invalid TOML cannot overwrite a newer disk revision, and UI-originated failures are surfaced without discarding the active in-memory value. File monitoring provides hot reload while manual reload remains available. Safe mode bypasses the external config path and environment overrides entirely, creates the built-in VTE profile plus default keymap, and rejects manual reload.

The lightweight logger supports plain levels and target-specific `RUST_LOG` directives; each line includes relative time, severity, and target. `--doctor` reports configuration validation/permissions/backups/lock state, display/input environment, optional tools, shell choice, AI provider readiness, workflow/Notebook discovery, remote readiness, and ready/active snapshot counts without network probes or snapshot contents; `--json` makes diagnostics machine-readable. The support-bundle wrapper enables a path/value-redacted diagnostic mode and adds only non-content file metadata and non-sensitive system characteristics.

## Quality gates

CI runs the tracked-text privacy guard, rustfmt, shell syntax/ShellCheck, the full Rust test suite, a dedicated Xvfb-backed GTK display regression for `diag_short_ls_block_geometry`, strict Clippy, Rustdoc with warnings denied, a release build, and warnings-denied RustSec auditing of both committed lockfiles. The dependency-policy, RustSec, and shell jobs delegate to the same mode-aware security entry point used locally. Dependabot covers Cargo and GitHub Actions. Pure helpers should have unit tests; GTK behavior that still cannot be automated belongs in the acceptance checklist and pull-request validation notes.

## Invariants

1. A visible terminal owns every live PTY; closing a tab terminates its process group.
2. Background work never directly mutates GTK widgets.
3. Concurrent processes never claim or overwrite the same ready session snapshot.
4. Persisted terminal data is bounded, atomically replaced, and owner-only.
5. Invalid configuration never replaces the last valid runtime configuration.
6. Generated commands are never submitted to a PTY without an explicit user action.
7. Agent approval requires the exact pinned Block prompt to be idle and empty; every completed result is correlated to the approved proposal.
8. New features must preserve both VTE and Block input routing or explicitly document a mode limitation.
9. An AI response may update only its originating extant chat; switching or deleting that chat cannot redirect or resurrect the response.
10. Terminal/Block bytes are bounded and carried as untrusted user-role data, never interpolated into AI system instructions.
11. Stopping AI work terminates its transport child; stopping an Agent model turn never terminates an already approved shell command.


The Files path dialog gives breadcrumb labels middle ellipsization so a long
component cannot enlarge the dialog beyond its parent. The full safe display
label remains in the tooltip; navigation callbacks retain the original PathBuf.
A native vertical ScrolledWindow contains the ancestors while the entry, error
and ToolbarView header stay outside it. GTK handles ancestor focus reveal; no idle
callback resets the user's scroll position.

## Finished-card action surface

Each finished card installs a pane-bound `block.show-menu` action group. Its permanent
Block actions button and pointer context gesture share one weakly guarded menu factory,
including selection, prompt-ownership checks and verified submission. A per-card weak
popover slot prevents duplicate menus; menus use a bounded scrolling viewport. Restore
and undo mount the same action group. Widget pooling removes the group alongside old
controllers and child widgets so retired block identities cannot survive reuse.

The compact quick-action strip owns its secondary controls even when their child visibility
is disabled; the menu invokes the existing filter/expand/navigation paths rather than
forking their state machines. Focus ownership is independent of hover and selection:
a focused quick-action strip stays sensitive and visible until focus leaves it.

Directory, branch, timestamp and duration share one expanding context label with a
one-character width floor and middle ellipsis. Its tooltip and accessible label retain
bounded safe details. This keeps the finished-card header at one row, so the existing
height estimator, collapse geometry and virtual-scroll anchoring contract remain unchanged.


Cross-card copy resolves the selected widgets in document order before
and after capture. Each check advances one iterator through the mapped
surfaces. Newly visible rows between selected widgets are skipped.
A missing or reordered widget cancels the copy. The 32 MiB cap and the
100 ms capture deadline apply across all selected surfaces, including
the final append. A failed capture leaves the clipboard unchanged.

### Bounded Block record review

`block_view/review.rs` is a read-only native transient inspector, mounted through the same
`BlockBackend::install_finished_block_context_menu` action group as production, restored,
and undo-restored cards. `block.review` and the menu share one weak window slot per card.
The modal window does not participate in terminal layout or scroll virtualization.

Snapshots retain only bounded command/metadata strings, never clone output, textures, or
finished widgets. Admission is capped at 64 records and 256 KiB of command bytes; individual
metadata fields use a 16 KiB safe-display budget. Any omitted/missing selected record disables
atomic clipboard copy. Copy re-resolves every captured ID and compares its command against
the current model, refusing the entire selection if stale or display-sanitized. The module
has no PTY, command-submission context, or execute/insert callback. Output bytes and line counts
are metadata only, and unknown completion/timing remain explicit. GTK tests exercise the actual
production action group, response to eviction, repeated open/close, narrow/wide rendering,
clipboard order, Escape focus return, and unchanged PTY size/input/scroll anchor.

### Block review navigation

The active selection edge owns a compact, text-labelled Review selection shelf,
using the same `block.review` production action as metadata and the menu. It is
hidden for unselected cards. The inspector captures only weak references to its
invoking history control/card and owner; Close/Escape restores a mapped history
target before considering the live VTE. This path does not clear selection, unread
state or move the history scroll anchor. Review remains clipboard-only and bounded;
output and images remain in the original retained blocks.

## Chat presentation

Chat is an explicit `TerminalMode::Chat` routed through the existing TermView
and BlockBackend lifecycle. `jterm_core::chat_mode` resolves content-free
surface ownership; it does not parse or execute commands. The per-pane
`ChatPresentation` keeps the Block history insertion anchor in the transcript
and reparents only ActiveBlock's existing native clip between that anchor and
the dock. Its canvas is the stable viewport authority, avoiding a history-height
feedback loop when input docks. GTK's existing clip owns painting and hit tests.
FinishedBlock presentation wraps the original command/output VTE widgets, keeping
copy/search and record identity. All Chat CSS is scoped to the selected pane.
No shared configuration reload can restyle a live Block or managed-remote pane.


## Find and Quick Select

Incremental Find stores one pair of GTK character offsets per completed-document
hit within the existing pane-wide 10,000-match budget. Adjacent highlights can
share a tag range while navigation keeps the individual offsets. The index is
bound to the original text buffer. A change signal or replacement invalidates
selection, even when the new text has the same length. Each index disconnects
its signal handler on drop.

Incremental Find stores the first search window inline for every surface.
Only Unified can allocate a second window for wrapped history. Block and
Chat share immutable rendered output with each finished card. The search
iterator keeps the original indices for navigation and skips filtered cards
before charging bytes or checking whether another card remains. Folding or
scrolling a card out of view does not remove it from the search.
Changing the filter clears stale highlights and invalidates the active
search. Navigation then retries the current query against the new card set.
Closing Find clears the pending invalidation.
Filtered text is copied only after it fits the remaining scan budget.
The full displayed byte count still applies to a shared document.
Completed native surfaces install their regex after scanning so selection
callbacks cannot consume the rest of the scan time.

Cross-block search numbers occurrences in retained output. For a filtered
GTK text buffer, activation matches whole lines in order from both ends and
maps a hit only when both passes identify the same source line. If the line
is hidden or ambiguous, the palette stays open so the user can adjust the
filter or query. The VTE search path counts from the top of the card and
restores its previous scroll position on a failed jump.

A cross-block continuation finds the requested line by counting line feeds
in 4 KiB chunks. In the target chunk it bisects the bytes using bulk counts
until the delimiter is within 16 line feeds of either edge. Only the byte
after the chosen line feed becomes a string boundary. Resume stores no
byte offset that could become stale after a record changes.

For a single-line literal in short output rows, the scanner probes up to
4 KiB of the remaining byte budget with the compiled pattern. It skips
per-line matching only for complete rows before the first match or the
end of a negative probe. It still checks the deadline and charges each row.
Regex, whole-word and multiline queries keep their ordinary line scans.

Quick Select parses locations against the lowercased search key and caches
parent directory components only when a directory filter needs them.
`dir:` matches consecutive components. The path-only `parent:` and `tree:`
filters cache the full explicit parent separately, preserving drive roots,
UNC shares and relative components. Neither consults the filesystem. Plain
text and JSON copies preserve each original value. **Copy paths** parses
the original spelling of path rows to keep UTF-8 byte offsets valid. It strips
validated source locations, then deduplicates exact paths in snapshot order.
Directory and column filters
share the existing validation path for both single and batch copying. A
source link stores an inclusive line range and optional endpoint columns.
An included column must belong to an endpoint satisfying all line filters.
Column exclusions apply to either endpoint requested by a positive line
filter, or to both endpoints if no positive line filter is present.
Host and port filters share a single parse of the URL authority or standalone
address without network lookups. IP addresses compare by value and DNS wildcards
require a label boundary. Only explicit ports participate in numeric ranges.
Scheme filters use the scanner's protocol list and compare only the prefix
before `://`. A separate bit keeps non-URL rows eligible under exclusions.
The example menu appends a complete filter or leaves the query untouched if the
entry lacks space.

Quick Select tracks visibility and marks in two 128-bit masks indexed by
the original snapshot row. On a text notification it compares the visible
mask and filter error. If both are unchanged, it resets selection and scroll
without updating all rows. A fresh snapshot or an edit that exits marked
review always updates the full display. F2 adds the current matches to the marked set.
Ctrl+F2 removes only the current matches. Ctrl+Shift+F2 toggles each
matching bit once per key press, preserving hidden marks. Shift+F2 clears the set,
including hidden rows. All batch formats use the same ordered intersection
of visible rows and marks. Hidden marks prevent fallback to copying every match.
Ctrl+F3 keeps the intersection only when it contains a mark and some
marks are hidden. Refusing an empty intersection prevents the unmarked
batch fallback from expanding the next copy to every matching row.
Directory copy derives parents from the same coordinate-free paths as
path copy. It skips inputs without an explicit parent, preserves drive and
share roots, and deduplicates by exact spelling in first-seen order.

File name copy uses the same parsing and batch as directory copy.
It keeps bare source names, skips roots and trailing separators, and
deduplicates by exact base name in first-seen order. All three path
actions derive their menu counts in one pass.

GTK can dispatch a Quick Select menu action during the physical release
of Enter. When that release is awaiting confirmation, the menu defers its
popdown to the next idle callback. This lets the release settle before
the popup changes focus. The action still runs immediately. Losing focus
or pressing Enter again before settlement still invalidates the release.

Shift+F3 adds the visible interval between the most recent manual check
and the current row. Removing the anchor clears it. Each undo record also
stores the previous anchor, which swaps with the current one on replay.

Each gesture that changes marks records one XOR mask in a 32-step history.
F4 and Shift+F4 undo and redo the entire gesture across filter changes, including
changes to hidden rows. A mark operation that changes nothing preserves
redo, while refreshing the snapshot discards the entire mark history.

F3 limits the result list to all marked indices in snapshot order, independent
of the current filter. Removing the last mark leaves this list empty and
disables batch copy. The entry retains its text and caret. A second F3 restores
the original filter and row. Editing the entry or refreshing the snapshot
exits review. Refresh also invalidates callbacks from the previous generation.

The Shell picker bounds history by the grid height. A logical line may
include the renderer's extra paragraph below the viewport. In that case
the whole line is dropped, including any previously collected prefix.
Snapshot limits are available in the status tooltip and its accessible
description.

The isolated WebKitGTK preview uses the native find controller for page
search. WebKit count replies carry no query identifier, so the viewer
keeps one count in flight, discards replies for older revisions and requests
the newest pending count. Each navigation step advances the revision so that
scripted changes to the document can update the total. The viewer forwards
every step to WebKit even when it coalesces counts. Process termination drops
outstanding requests and pauses search until a new document loads. Navigation to a different
page clears the local query and resets case sensitivity.

Live coalesces saves during a load into one pending refresh. The debounce timer
starts after loading finishes. Pausing Live or navigating clears pending work.
On reload, Live retains the last successful same-page dependency names
across temporary HTML failures. The next successful load replaces that set. Only
previously served, requested-again files can recover from a missing file
error, within the existing monitor limit. All reads still pass through
the same descriptor-based local asset checks.

## Exact retained-text search preview

The Find bar's Preview action captures `RenderBackend::records()` through
`TermView::capture_search_preview`, without VTE extraction, search cursors or
selection. A failed capture is never published. `block_view::search_preview`
contains the GTK-free snapshot/regex/range model and a single background worker;
`ui::search_preview` owns its independent read-only dialog. The snapshot id is
its immutable content revision. Hits carry document identity and UTF-8 ranges
plus scalar offsets for TextBuffer; no native-terminal coordinates are inferred.

Only retained completed-record text is searched. Source truncation and missing
metadata are disclosed; a truncated retained source is a declared scope, while
an interrupted scan is an error without an exact count. All query/navigation
callbacks stay bound to one weak pane; detached/dead panes and closed dialogs
stop publication. Snapshot and monotonically checked query generations gate
worker replies. There is one replaceable request and one replaceable reply slot,
so rapid edits cannot create unbounded threads or result queues. Cancellation
and the deadline are cooperative around regex operations, not hard preemption.

The rendering path applies a TextTag to the exact display text that was searched.
It never drives VTE or programmatically creates a selection. Existing native
Find remains a separate feature with its existing cursor semantics. See
[search preview acceptance](SEARCH_PREVIEW_ACCEPTANCE.md) for limits and tests.
