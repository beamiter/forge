# Local file preview

In **Files**, right-click a single file in the local tree and choose
**Preview file**. The inspector reads that exact filename, including any
literal colons.

Ctrl+left-click a file reference in terminal text to open the right inspector's
**Local file preview** page. This works with unambiguous absolute Unix paths,
relative paths such as `src/App.tsx`, and common source filenames such as
`README.md` or `package.json`. Holding Ctrl over a detected path shows a pointer
cursor and preview tooltip; plain single-clicks remain ordinary terminal
focus/selection gestures. Confirm **Read local file** when the displayed path
belongs to this machine. The preview reads the file after that confirmation.

Relative paths require an explicitly typed absolute local directory in the sidebar.
Click **Prepare local target** to freeze the complete path, then separately
confirm **Read local file**. No terminal-reported cwd,
remote URI, home expansion, or process cwd is used; parent components are rejected.
The directory is locked after preparation. Close and reopen the preview to select
a different directory.

The read-only toolbar offers **Copy path**, **Copy text**, **Copy line**, and
**Reload**. **Go to line** highlights a one-based source line. **Find** marks each
literal occurrence, including multiple matches on one line. **Prev** and **Next**
wrap through the matches and reveal the active occurrence horizontally. **Match
case** is on by default. The preview indexes the first 4,096 matches and adds a
plus sign to the count when more exist. **Copy line** copies the highlighted
source line without its line break. Reload reads the resolved filename and keeps
the previous preview available during a read or after an error. Images show
pixel dimensions and offer **Fit image** and preset zoom levels from 25% to 400%.
At 100%, a source pixel maps to a display pixel.

The viewer shows bounded UTF-8 source text, including Markdown, TSX, HTML, and
SVG, without evaluating or rendering those formats. There is no shell, editor,
network fetch, or external opener. PNG/JPEG have a separate bounded raster path
described below.

Reads are Linux-only and require an absolute path with no parent (`..`) or
symlink components. A fixed descriptor is checked as a regular file before a
read open. Text input is limited to 256 KiB, NUL and invalid UTF-8 are rejected, and
control/directional characters are shown as escapes. One reader may run at a
time; a stalled filesystem prevents another reader rather than creating an
unbounded queue. Closing or replacing the preview retires its result. This is
not a sandbox/root restriction or a guarantee that concurrently edited content
is an immutable snapshot.

Shared terminal panes accept file references in the current primary screen and
in finished Block and Chat output. An application that enables mouse reporting
or uses the alternate screen owns its pointer events. Drag selection and
explicit OSC 8 links keep their normal behavior. Legacy conventional VTE panes
keep their existing link handling.

Numeric `:line[:column]` suffixes are first tried as part of the literal filename.
Only missing path lookup permits the explicitly disclosed source-location fallback;
see the source-location rules below. Non-numeric ambiguous bare colon forms and
ordinary prose are not treated as source filenames.

Not yet covered: automatic cwd inference, column navigation, other image formats,
syntax highlighting, Markdown rendering, remote files, and a full
Codex GUI workflow. The initial source viewer does not imply these features are
implemented or that native pointer propagation has been validated locally.


## Bounded raster images

After the same explicit local-machine confirmation, PNG/JPEG candidates use a
bounded reader (4 MiB) and decode on the existing single background worker.
Every path component remains no-follow; non-regular files are rejected before
opening for reads. PNG/JPEG signatures are checked; SVG and HTML stay inert text.
Maximum edge is 4096 pixels, total pixels 4,194,304, best-effort decoder allocation budget
32 MiB (codec-dependent, not a strict memory guarantee). The decoder budget is not a process RSS or wall-clock/CPU limit; conversion
to RGBA and GUI texture storage can require additional bounded allocations.
Only decoded RGBA reaches GTK MemoryTexture; no image file URI/network load is
given to GTK. Close/replacement invalidates callbacks without starting parallel
workers. A blocked read cannot be forcibly cancelled and retains the worker slot.

Tests cover PNG/JPEG, malformed/unsupported bytes, size/pixel/edge rejection and
image-path symlink rejection. These are loader/decoder tests, not proof of
physical Ctrl-click GUI behavior or physical mouse ownership.

Delimited local paths spanning display rows are not reconstructed: a full-width
row is not reliable evidence of a soft wrap. Such regions block partial-match
fallback rather than trim meaningful filename spaces. Single-row delimited
paths keep their exact bytes. Native VTE selection of these local regions is
preserved. This conservative policy may refuse a genuinely soft-wrapped path;
explicit local file URIs remain available. The same no-reconstruction rule now applies to delimited URLs across display rows: trimming can otherwise change the authority. Single-row native URL matching and explicit OSC8 targets keep their existing policy. Copy preserves native VTE selection verbatim, including hard newlines and meaningful spaces.

CRLF source line endings are displayed as ordinary line breaks. This only
normalizes the read-only presentation; source bytes and line numbers are unchanged.
A lone carriage return, ESC, bidi controls, and the Unicode paragraph separator
(U+2029) appear as visible escapes in the preview and its copy commands. Escaping
U+2029 keeps GTK from creating an extra paragraph that would shift source line
numbers or search highlights; it does not alter the file.

Source locations (`file.tsx:12:3`) are resolved only after explicit confirmation
showing both the literal filename and the possible source-location fallback.
The literal file always wins. Only missing path lookup permits fallback; denied,
unsafe, oversized, invalid-content or post-open errors never select another file.
The preview reports the file actually read and navigates to an in-range line.
Columns are informational, not byte or character offsets; out-of-range lines are
not clamped. Loader tests do not constitute native GTK navigation acceptance.
