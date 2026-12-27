//! Finished command documents and the live ActiveBlock.
use super::bounded_bytes::BoundedByteRing;
use super::*;
use crate::config::Config;
use gtk4::Orientation;
use jterm_core::screen_replay::{
    CapturedExecutionSource, FinishedDocument, FinishedOutputProjection,
};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::TerminalExt;

/// A compact native reveal target. The preview is display-only and ellipsized;
/// its width must never become the minimum width of a narrow split pane.
fn set_folded_summary(button: &gtk4::Button, summary: &str, preview: Option<&str>) {
    let body = button
        .child()
        .and_then(|child| child.downcast::<gtk4::Box>().ok());
    let body = body.unwrap_or_else(|| {
        let body = gtk4::Box::new(Orientation::Vertical, 2);
        for class in ["block-output-summary-title", "block-output-preview"] {
            let label = gtk4::Label::new(None);
            label.add_css_class(class);
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            label.set_single_line_mode(true);
            label.set_width_chars(1);
            label.set_max_width_chars(72);
            if class == "block-output-preview" {
                label.add_css_class("dim-label");
            }
            body.append(&label);
        }
        button.set_child(Some(&body));
        button.set_halign(gtk4::Align::Fill);
        button.set_hexpand(true);
        body
    });
    let title = body.first_child().and_downcast::<gtk4::Label>().unwrap();
    let detail = body.last_child().and_downcast::<gtk4::Label>().unwrap();
    title.set_text(summary);
    if let Some(preview) = preview {
        detail.set_text(&format!("Preview: {preview}"));
        detail.set_visible(!preview.is_empty());
    }
    let accessible = if detail.get_visible() {
        format!("{summary}. {}", detail.text())
    } else {
        summary.to_string()
    };
    button.update_property(&[gtk4::accessible::Property::Label(&accessible)]);
    button.set_tooltip_text(Some(&accessible));
}

/// Conservative per-pane estimated-memory budget for completed-block objects.
///
/// This is deliberately independent of the configurable record-count limit:
/// a handful of ANSI-heavy snapshots can otherwise retain hundreds of MiB in
/// duplicate Strings and VTE buffers long before the count limit is reached.
/// The newest block is the sole exception when it cannot fit by itself.
pub(crate) const MAX_COMPLETED_BLOCK_RETAINED_BYTES: usize = 128 * 1024 * 1024;
const FINISHED_OUTPUT_FILTER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

// A finished card owns two VTEs plus a sizeable GTK widget/controller tree.
// These bases cover allocations which cannot be recovered from text lengths.
const RETAINED_BYTES_PER_VTE_BASE: usize = 128 * 1024;
const RETAINED_BYTES_PER_WIDGET_TREE_BASE: usize = 256 * 1024;
const FINISHED_BLOCK_FIXED_RETAINED_BYTES: usize =
    2 * RETAINED_BYTES_PER_VTE_BASE + RETAINED_BYTES_PER_WIDGET_TREE_BASE;

// For ordinary output, full_output, the optional filtered display override,
// stripped_output, and BlockData.output can be similarly sized byte owners.
// Keep the original capture multiple as a conservative floor for repaint-heavy
// streams, then separately charge the actual rendered/plain lengths. VTE
// stores a terminal grid (cells plus attributes and row metadata), not a byte
// string: charging
// one byte per printable cell made a pane with a few multi-megabyte blocks
// exceed the advertised budget by a wide margin. 32 bytes per materialized
// cell/row byte is a deliberately conservative retained-memory estimate for
// the output and command VTE grids; plain reconstruction also covers expansion
// from tabs and sparse cursor movement.
const ORIGINAL_OUTPUT_RETENTION_EQUIVALENT: usize = 5;
const MATERIALIZED_OUTPUT_RETAINED_OWNERS: usize = 3;
const PLAIN_OUTPUT_RETAINED_OWNERS: usize = 2;
const VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE: usize = 32;
// GDK may retain both decoded pixels and the encoded/source backing.
const IMAGE_RETAINED_OWNERS: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompletedBlockRetentionPlan {
    /// Number of oldest entries to remove from every block-indexed collection.
    pub(crate) evict_prefix: usize,
    pub(crate) retained_count: usize,
    pub(crate) retained_estimated_bytes: usize,
    /// Evictions required in addition to those imposed by the count limit.
    pub(crate) byte_budget_evictions: usize,
    /// The explicit newest-wins exception to the hard byte cap.
    pub(crate) newest_exceeds_byte_budget: bool,
}

/// Plan prefix eviction over oldest-to-newest `(block_id, estimated_bytes)`.
///
/// Scanning from the newest entry makes the latest-wins rule explicit and
/// avoids summing entries which the count cap would discard anyway. Arithmetic
/// overflow is treated as over-budget. `max_blocks == 0` still retains one
/// newest block, matching the byte-budget exception.
pub(crate) fn completed_block_retention_plan(
    blocks: &[(u64, usize)],
    max_blocks: usize,
    max_bytes: usize,
) -> CompletedBlockRetentionPlan {
    let Some(&(_, newest_bytes)) = blocks.last() else {
        return CompletedBlockRetentionPlan::default();
    };

    let count_limit = max_blocks.max(1);
    let count_limited_start = blocks.len().saturating_sub(count_limit);
    let mut retained_start = blocks.len() - 1;
    let mut retained_count = 1;
    let mut retained_estimated_bytes = newest_bytes;

    for index in (count_limited_start..retained_start).rev() {
        let Some(next_bytes) = retained_estimated_bytes.checked_add(blocks[index].1) else {
            break;
        };
        if next_bytes > max_bytes {
            break;
        }
        retained_start = index;
        retained_count += 1;
        retained_estimated_bytes = next_bytes;
    }

    CompletedBlockRetentionPlan {
        evict_prefix: retained_start,
        retained_count,
        retained_estimated_bytes,
        byte_budget_evictions: retained_start.saturating_sub(count_limited_start),
        newest_exceeds_byte_budget: newest_bytes > max_bytes,
    }
}

#[allow(clippy::too_many_arguments)]
fn estimated_completed_block_retained_bytes(
    prompt_bytes: usize,
    command_bytes: usize,
    command_markup_bytes: usize,
    rendered_command_bytes: usize,
    raw_output_bytes: usize,
    materialized_output_bytes: usize,
    plain_output_bytes: usize,
    cwd_bytes: usize,
    image_pixel_bytes: usize,
) -> usize {
    // A collapsed repaint stream contains only printable bytes, CR/LF, and
    // SGR. Its later stripped cache cannot exceed the materialized byte length;
    // use the larger value so both the cache and BlockData copy stay covered.
    let plain_owner_bytes = plain_output_bytes.max(materialized_output_bytes);
    let output_bytes = raw_output_bytes
        .saturating_mul(ORIGINAL_OUTPUT_RETENTION_EQUIVALENT)
        .max(
            materialized_output_bytes
                .saturating_mul(MATERIALIZED_OUTPUT_RETAINED_OWNERS)
                .saturating_add(plain_owner_bytes.saturating_mul(PLAIN_OUTPUT_RETAINED_OWNERS))
                .saturating_add(
                    plain_owner_bytes
                        .min(MAX_FINISHED_VTE_GRID_CELLS)
                        .saturating_mul(VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE),
                ),
        );
    FINISHED_BLOCK_FIXED_RETAINED_BYTES
        .saturating_add(output_bytes)
        // BlockData.cmd plus FinishedBlock.cmd_text.
        .saturating_add(command_bytes.saturating_mul(2))
        // The map closure owns the rendered command while VTE retains a cell
        // grid whose allocation is substantially larger than the UTF-8 feed.
        .saturating_add(rendered_command_bytes)
        .saturating_add(
            rendered_command_bytes
                .min(MAX_FINISHED_VTE_GRID_CELLS)
                .saturating_mul(VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE),
        )
        // BlockData.prompt plus FinishedBlock.prompt_text.
        .saturating_add(prompt_bytes.saturating_mul(2))
        .saturating_add(command_markup_bytes)
        // BlockData.cwd plus the rendered cwd chip.
        .saturating_add(cwd_bytes.saturating_mul(2))
        .saturating_add(image_pixel_bytes.saturating_mul(IMAGE_RETAINED_OWNERS))
        .saturating_add(std::mem::size_of::<BlockData>())
        .saturating_add(std::mem::size_of::<FinishedBlock>())
}

/// Estimate up to the retained grid limit. One unit per byte already
/// reaches the limit for large captures; only smaller inputs need tab counts.
fn terminal_grid_units_upper_bound(bytes: &[u8], cols: usize) -> usize {
    let byte_units = bytes.len().min(MAX_FINISHED_VTE_GRID_CELLS);
    let tab_extra = cols.max(1).saturating_sub(1);
    if byte_units == MAX_FINISHED_VTE_GRID_CELLS || tab_extra == 0 {
        return byte_units;
    }
    bytes
        .iter()
        .fold(byte_units, |units, byte| {
            if *byte == b'\t' {
                units.saturating_add(tab_extra)
            } else {
                units
            }
        })
        .min(MAX_FINISHED_VTE_GRID_CELLS)
}

/// Conservative estimate available before the GTK/VTE widget tree exists.
/// This lets the live-finalize path evict old cards before constructing a
/// potentially huge newest card, avoiding an old-budget + new-card RSS spike.
#[allow(clippy::too_many_arguments)]
pub(crate) fn estimated_live_finished_block_retained_bytes(
    prompt: &str,
    cmd: &str,
    cmd_ansi: Option<&str>,
    raw_output: &str,
    plain_output: &str,
    cwd: Option<&str>,
    cols: i64,
    images: &[gtk4::gdk::Texture],
) -> usize {
    let cols = cols.max(1) as usize;
    let display_cmd = jterm_core::review_input::safe_multiline_display(
        cmd,
        jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
    );
    let command = finished_command_bytes(&display_cmd);
    let image_pixel_bytes = images.iter().fold(0usize, |total, texture| {
        total.saturating_add(
            (texture.width().max(0) as usize)
                .saturating_mul(texture.height().max(0) as usize)
                .saturating_mul(4),
        )
    });
    estimated_completed_block_retained_bytes(
        prompt.len(),
        cmd.len(),
        cmd_ansi.map_or(0, str::len),
        command
            .len()
            .max(terminal_grid_units_upper_bound(&command, cols)),
        raw_output.len(),
        plain_output.len(),
        plain_output.len().max(terminal_grid_units_upper_bound(
            plain_output.as_bytes(),
            cols,
        )),
        cwd.map_or(0, str::len),
        image_pixel_bytes,
    )
    .saturating_add(if images.is_empty() {
        0
    } else {
        // Pending admission charges encoded PNG backing, decoded pixels and
        // every Texture/Picture object together. The exact per-image split is
        // no longer available after we move only Textures into FinishedBlock,
        // so charge the complete block graphics budget conservatively.
        super::kitty_graphics::MAX_PENDING_BYTES_PER_BLOCK
    })
}

// ─── FinishedBlock ────────────────────────────────────────────────────────────

pub(crate) const BLOCK_LIFECYCLE_SCHEMA: u32 = 0x4a54_4c32;
/// The schema before `output_notice` was persisted; see `LegacyBlockDataV3`.
pub(crate) const BLOCK_LIFECYCLE_SCHEMA_V3: u32 = 0x4a54_4c31;

fn block_lifecycle_schema() -> u32 {
    BLOCK_LIFECYCLE_SCHEMA
}

/// Data for a finished command block (decoupled from widget representation)
#[derive(Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct BlockData {
    pub(crate) id: u64,
    pub(crate) prompt: String,
    pub(crate) cmd: String,
    pub(crate) cmd_markup: Option<String>,
    pub(crate) output: String,
    /// `None` when the shell reported no exit status for this command (a bare
    /// FinalTerm `D` mark), and for background output, which belongs to no
    /// command at all. Deliberately not folded into `Some(0)`: an unknown
    /// outcome rendered as a success is how a failed command looks fine.
    pub(crate) exit_code: Option<i32>,
    #[serde(skip, default = "block_lifecycle_schema")]
    pub(crate) lifecycle_schema: u32,
    #[serde(default)]
    pub(crate) completion_provenance: CompletionProvenanceWire,
    #[serde(default)]
    pub(crate) start_mark_seen: bool,
    pub(crate) estimated_height: i32,
    pub(crate) line_count: usize,
    #[serde(default)]
    pub(crate) start_time_ms: Option<u64>,
    #[serde(default)]
    pub(crate) end_time_ms: Option<u64>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    /// Live-VTE column count at the time this block was finalized. Restored
    /// blocks render at the same cols so their byte stream (which was formatted
    /// for this width, e.g. by `ls`) reproduces the original line breaks
    /// instead of being reflowed at the current window's width. 0 = unknown
    /// (old saves before this field existed) — caller should fall back.
    #[serde(default)]
    pub(crate) cols: u16,
    /// The command line came from the shell's own OSC 133 report, not a
    /// screen scrape. Defaults to false so blocks saved before this field
    /// existed can never pose as exact evidence for agent tasks.
    #[serde(default)]
    pub(crate) command_exact: bool,
    /// The shell admitted its command report was truncated; the visible text
    /// must not be treated as the command that actually ran.
    #[serde(default)]
    pub(crate) command_truncated: bool,
    /// The card's notice that this is not the command's whole output
    /// ("Earlier output not retained", …), so an undo, a restore or a
    /// history reload rebuilds the card with it. Shown only through
    /// [`known_output_notice`].
    #[serde(default)]
    pub(crate) output_notice: Option<String>,
    /// Stored in the history frame extension. The archived body and JSON
    /// exports continue to carry the plain logical output.
    #[rkyv(with = rkyv::with::Skip)]
    #[serde(skip)]
    pub(crate) finished_document: Option<Arc<FinishedDocument>>,
    #[rkyv(with = rkyv::with::Skip)]
    #[serde(skip)]
    pub(crate) output_source: Option<CapturedExecutionSource>,
}

pub(super) fn markdown_fence(text: &str) -> String {
    let mut longest = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}

impl BlockData {
    pub(super) fn finished_document_bytes(&self) -> usize {
        self.finished_document
            .as_deref()
            .map_or(0, FinishedDocument::retained_bytes)
    }

    pub(crate) fn is_background(&self) -> bool {
        self.cmd.trim().is_empty()
    }

    pub(crate) fn lifecycle_health(&self) -> BlockLifecycleHealth {
        assess_lifecycle(self.start_mark_seen, self.completion_provenance.into())
    }

    pub(crate) fn timing_is_authoritative(&self) -> bool {
        let provenance = CompletionProvenance::from(self.completion_provenance);
        self.is_background()
            || provenance == CompletionProvenance::JournalRecovered
            || (provenance == CompletionProvenance::ShellReported && self.start_mark_seen)
    }

    pub(crate) fn lifecycle_notice(&self) -> Option<String> {
        if self.is_background() {
            return None;
        }
        match self.lifecycle_health() {
            BlockLifecycleHealth::Healthy => None,
            BlockLifecycleHealth::Recovered => Some(
                "Recovered command record — terminal rows were reconstructed from session history"
                    .to_string(),
            ),
            BlockLifecycleHealth::Degraded => Some(match self.completion_provenance.into() {
                CompletionProvenance::BoundaryInferred =>
                    "Command completion inferred from a trusted prompt boundary; exit status and timing are unavailable".to_string(),
                CompletionProvenance::ShellReported =>
                    "The shell reported an end marker without a matching command-start marker".to_string(),
                _ => "Command lifecycle provenance is degraded".to_string(),
            }),
            BlockLifecycleHealth::Incomplete => Some(
                "Command lifecycle is incomplete; no trusted completion source was retained"
                    .to_string(),
            ),
        }
    }

    /// Conservative cost of rebuilding this text-only history record as a
    /// finished card. Persisted output has no separate ANSI source, so its
    /// exact byte length is charged as the raw snapshot length.
    pub(crate) fn estimated_restored_retained_bytes(&self) -> usize {
        let display_cmd = jterm_core::review_input::safe_multiline_display(
            &self.cmd,
            jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
        );
        let rendered_command = finished_command_bytes(&display_cmd);
        // `cols == 0` is the legacy on-disk sentinel. Rendering later falls
        // back to the live terminal width, which is unavailable during the
        // retention plan; use the persisted u16 ceiling so tab expansion can
        // never be underestimated before widgets are built.
        let cols = if self.cols == 0 {
            u16::MAX as usize
        } else {
            usize::from(self.cols)
        };
        estimated_completed_block_retained_bytes(
            self.prompt.len(),
            self.cmd.len(),
            self.cmd_markup.as_ref().map_or(0, String::len),
            rendered_command
                .len()
                .max(terminal_grid_units_upper_bound(&rendered_command, cols)),
            self.output.len(),
            self.output.len(),
            self.output.len().max(terminal_grid_units_upper_bound(
                self.output.as_bytes(),
                cols,
            )),
            self.cwd.as_ref().map_or(0, String::len),
            0,
        )
        .saturating_add(self.finished_document_bytes())
    }

    /// Export block to JSON format
    pub fn to_json(&self) -> String {
        let Ok(mut value) = serde_json::to_value(self) else {
            return "{}".to_string();
        };
        if let Some(object) = value.as_object_mut() {
            if let Some(source) = &self.output_source {
                object.insert("output_source".to_string(), serde_json::json!(source));
            }
            if self.is_background() {
                object.remove("completion_provenance");
                object.remove("start_mark_seen");
            } else {
                object.insert(
                    "lifecycle_health".to_string(),
                    serde_json::Value::String(self.lifecycle_health().schema_name().to_string()),
                );
            }
            if !self.timing_is_authoritative() {
                for key in ["start_time_ms", "end_time_ms", "duration_ms"] {
                    object.insert(key.to_string(), serde_json::Value::Null);
                }
            }
        }
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
    }

    /// Export block to Markdown format
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();

        if self.is_background() {
            md.push_str("## Background Output\n\n");
        } else {
            md.push_str("## Command Block\n\n");

            if !self.prompt.is_empty() {
                let fence = markdown_fence(&self.prompt);
                md.push_str(&format!(
                    "**Prompt:**\n{fence}text\n{}\n{fence}\n\n",
                    self.prompt
                ));
            }

            let fence = markdown_fence(&self.cmd);
            md.push_str(&format!("**Command:**\n{fence}bash\n"));
            md.push_str(&self.cmd);
            md.push_str(&format!("\n{fence}\n\n"));
        }

        if let Some(source) = &self.output_source {
            md.push_str(&format!("{source}\n\n"));
        }

        if let Some(notice) = self.output_notice.as_deref().and_then(known_output_notice) {
            md.push_str(notice);
            md.push_str("\n\n");
        }
        if !self.output.is_empty() {
            let fence = markdown_fence(&self.output);
            md.push_str(&format!("**Output:**\n{fence}\n"));
            md.push_str(&self.output);
            md.push_str(&format!("\n{fence}\n\n"));
        }

        if !self.is_background() {
            match self.exit_code {
                Some(code) => md.push_str(&format!("**Exit Code:** {code}\n\n")),
                None => md.push_str("**Exit Code:** unknown (the shell reported none)\n\n"),
            }
            md.push_str(&format!(
                "**Lifecycle:** {} ({})\n\n",
                self.lifecycle_health().schema_name(),
                self.completion_provenance.as_str(),
            ));
        }

        if let Some(dur) = self
            .timing_is_authoritative()
            .then_some(self.duration_ms)
            .flatten()
        {
            let dur_sec = dur as f64 / 1000.0;
            md.push_str(&format!("**Duration:** {:.3}s\n\n", dur_sec));
        }

        md
    }
}

/// Shown wherever an unknown exit status is presented, because "the badge says
/// `?`" is not self-explanatory and the honest answer is short.
pub(crate) const UNKNOWN_EXIT_TOOLTIP: &str = "The shell reported no exit status for this command";

/// Stand-in code for the shared surfaces whose types predate an unknown status
/// and take a plain `i32`: the family's command-history JSONL
/// (`jterm_core::command_history`), the AI block context
/// (`jterm_core::ai::BlockContext`) and jagent's observation turn.
///
/// `-1` is not a POSIX wait status — real ones are `0..=255`, with signals as
/// `128 + n` — so nothing downstream can read it as a success or as a signal
/// death, which is exactly what folding the case into `0` used to do. Surfaces
/// that also carry free text pair it with [`UNKNOWN_EXIT_NOTE`].
pub(crate) const UNKNOWN_EXIT_SENTINEL: i32 = -1;

/// The same fact in words, for the surfaces that send text to a model.
pub(crate) const UNKNOWN_EXIT_NOTE: &str =
    "[terminal] the shell reported no exit status for this command";

/// Split an optional exit status into the `i32` a shared surface requires plus
/// the note that makes an unknown status legible in accompanying text.
pub(crate) fn exit_code_for_shared_surface(exit_code: Option<i32>) -> (i32, Option<&'static str>) {
    match exit_code {
        Some(code) => (code, None),
        None => (UNKNOWN_EXIT_SENTINEL, Some(UNKNOWN_EXIT_NOTE)),
    }
}

/// How a finished block presents its outcome.
///
/// `Unknown` is a case of its own: a shell that emits the bare FinalTerm `D`
/// mark tells us a command ended but not how, and rendering that with the green
/// check of a success is how a failure disappears from the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockOutcome {
    Background,
    Success,
    Failure(i32),
    /// The command was stopped rather than having failed on its own: a signal
    /// the user (or Forge's own Stop button) sent, or a consumer that closed
    /// the pipe. See [`BlockOutcome::interrupt_signal`].
    Interrupted(i32),
    Unknown,
}

impl BlockOutcome {
    /// Exit statuses that mean "this was stopped", not "this went wrong".
    ///
    /// Painting these as hard failures floods a long session with red at
    /// exactly the moments the user was in control: leaving `top`, ending a
    /// `tail -f`, cutting a runaway test short. Forge manufactures the case
    /// itself, too: the live card's Stop button writes `\x03`, so the block it
    /// produces was interrupted by Forge's own UI.
    ///
    /// `128 + signal`, including the three terminating signals that carry no fault:
    /// SIGINT (Ctrl+C), SIGPIPE (the reader went away, as in `... | head`) and
    /// SIGTERM (an orderly stop request). Faults keep their failure styling:
    /// SIGSEGV, SIGABRT and SIGQUIT are real crashes, and SIGKILL is usually
    /// the OOM killer, all of which the user needs to see in red.
    ///
    /// The four job-control stops (147–150) join them. The job is suspended,
    /// not failed; `fg` resumes it.
    ///
    /// A script that genuinely exits 130 for its own reasons is misread here.
    /// The raw code stays visible in the badge, in export and in history for
    /// exactly that reason.
    fn interrupt_signal(exit_code: i32) -> Option<&'static str> {
        match jterm_core::exit_status::interrupt_signal(exit_code) {
            Some(signal) => Some(signal),
            None if jterm_core::exit_status::is_job_stop(exit_code) => {
                jterm_core::exit_status::signal_name_for_exit(exit_code)
            }
            None => None,
        }
    }

    /// Badge text and tooltip for an [`Self::Interrupted`] status. The raw
    /// code stays in the text: a script that exits 130 on its own is
    /// classified as interrupted here, and the number is how the user tells
    /// the two apart.
    pub(super) fn interrupted_badge(code: i32) -> (String, String) {
        if jterm_core::exit_status::is_job_stop(code) {
            let signal = Self::interrupt_signal(code).unwrap_or("a stop signal");
            return (
                format!("exit:{code} · suspended"),
                format!("Stopped by {signal} — resume with fg"),
            );
        }
        let signal = Self::interrupt_signal(code).unwrap_or("signal");
        (
            format!("exit:{code} · interrupted"),
            format!("128 + signal number: stopped by {signal}, not a command failure"),
        )
    }

    /// Translate the shared semantic contract into Forge's renderer-owned UI
    /// enum. `resolved_command` must be the final command after Forge's
    /// metadata/screen fallback, never the optional field from a raw OSC mark.
    pub(crate) fn classify(resolved_command: Option<&str>, exit_code: Option<i32>) -> Self {
        use jterm_core::block_contract::CompletedBlockOutcome;

        match jterm_core::block_contract::classify_completed(resolved_command, exit_code) {
            CompletedBlockOutcome::Background => Self::Background,
            CompletedBlockOutcome::Success => Self::Success,
            CompletedBlockOutcome::Failed(code) if Self::interrupt_signal(code).is_some() => {
                Self::Interrupted(code)
            }
            CompletedBlockOutcome::Failed(code) => Self::Failure(code),
            CompletedBlockOutcome::Unknown => Self::Unknown,
        }
    }

    /// Classify a record whose owning backend has already established that it
    /// represents a command lifecycle. This deliberately does not inspect
    /// command text: metadata identity remains authoritative even if a legacy
    /// foreground record has lost that display field.
    pub(crate) fn classify_foreground(exit_code: Option<i32>) -> Self {
        match exit_code {
            Some(0) => Self::Success,
            Some(code) if Self::interrupt_signal(code).is_some() => Self::Interrupted(code),
            Some(code) => Self::Failure(code),
            None => Self::Unknown,
        }
    }

    /// Whether this outcome counts as a failure for the scrollbar ticks, the
    /// Failed filter and failure navigation.
    pub(crate) const fn is_failure(self) -> bool {
        matches!(self, Self::Failure(_))
    }

    pub(crate) const fn reported_exit_code(self) -> Option<i32> {
        match self {
            Self::Success => Some(0),
            Self::Failure(code) | Self::Interrupted(code) => Some(code),
            Self::Background | Self::Unknown => None,
        }
    }

    /// Every value `stripe_css_class` can return. The card pool clears all of
    /// them before reusing a widget, so the two must not drift apart.
    const STRIPE_CSS_CLASSES: [&'static str; 5] = [
        "block-background",
        "block-success",
        "block-failed",
        "block-interrupted",
        "block-unknown",
    ];

    fn stripe_css_class(self) -> &'static str {
        match self {
            Self::Background => "block-background",
            Self::Success => "block-success",
            Self::Failure(_) => "block-failed",
            Self::Interrupted(_) => "block-interrupted",
            Self::Unknown => "block-unknown",
        }
    }

    /// Status glyphs available in ordinary system UI fonts.
    fn status_glyph(self) -> &'static str {
        match self {
            Self::Background => "↻",
            Self::Success => "✓",
            Self::Failure(_) => "✕",
            Self::Interrupted(_) => "⊘",
            Self::Unknown => "?",
        }
    }

    fn accessible_label(self) -> &'static str {
        match self {
            Self::Background => "Background output",
            Self::Success => "Command succeeded",
            Self::Failure(_) => "Command failed",
            Self::Interrupted(code) if jterm_core::exit_status::is_job_stop(code) => {
                "Command suspended"
            }
            Self::Interrupted(_) => "Command interrupted",
            Self::Unknown => "Command exit status unavailable",
        }
    }

    fn status_css_class(self) -> &'static str {
        match self {
            Self::Background => "block-status-background",
            Self::Success => "block-status-ok",
            Self::Failure(_) => "block-status-bad",
            Self::Interrupted(_) => "block-status-interrupted",
            Self::Unknown => "block-status-unknown",
        }
    }
}

pub(crate) fn block_clipboard_text(cmd: &str, output: &str, output_only: bool) -> String {
    if output_only || cmd.trim().is_empty() {
        output.to_string()
    } else if output.trim().is_empty() {
        cmd.to_string()
    } else {
        format!("{}\n{}", cmd, output)
    }
}

/// Filters for searching/filtering blocks
#[derive(Clone, Default)]
pub struct BlockFilters {
    pub exit_code: Option<i32>,
    pub min_duration_ms: Option<u64>,
    pub max_duration_ms: Option<u64>,
    pub failed_only: bool,
    pub slow_only: bool,
    pub background_only: bool,
    pub bookmarked_only: bool,
    pub slow_threshold_ms: u64,
    pub use_regex: bool,
}

pub(crate) struct FinishedBlock {
    pub(crate) id: u64,
    /// Commandless output emitted while the shell prompt was idle.
    pub(crate) is_background: bool,
    pub(crate) widget: gtk4::Box,
    /// Inner card content. Virtualization hides this child while the outer box
    /// retains a measured placeholder height, keeping one stable history canvas.
    content: gtk4::Box,
    virtualized_height: Rc<Cell<i32>>,
    virtualized: Rc<Cell<bool>>,
    /// Density which [`Self::virtualized_height`] currently describes. Kept
    /// beside the height so a live switch can translate an already-measured
    /// placeholder without walking the card's transcript again.
    compact: Rc<Cell<bool>>,
    pub(crate) prompt_text: String,
    /// Read-only VTE displaying the executed command when the card has one.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) command_vte: Option<vte4::Terminal>,
    #[cfg(forge_shared_terminal)]
    pub(crate) command_document: Option<jterm_gtk_view::FinishedTextView>,
    command_row: super::command_row::CommandRow,
    /// Read-only VTE displaying captured output. A block never grows past the
    /// space its pane can show at once: longer output keeps private VTE
    /// scrollback, reachable through `output_scrollbar`.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) output_vte: Option<vte4::Terminal>,
    #[cfg(forge_shared_terminal)]
    pub(crate) output_document: Option<jterm_gtk_view::FinishedOutputView>,
    /// The exact immutable source handed to the output widget, including any
    /// display projection. Find shares it with the existing filter closure.
    #[cfg(forge_shared_terminal)]
    pub(super) output_archive: Option<Arc<FinishedDocument>>,
    #[cfg(forge_shared_terminal)]
    output_document_height: Rc<Cell<i32>>,
    /// Per-block scrollbar bound to `output_vte`'s private adjustment. Visible
    /// only while the snapshot is taller than the block's viewport, so long
    /// output can be walked with the mouse without moving the outer history.
    pub(crate) output_scrollbar: gtk4::Scrollbar,
    /// Raw ANSI-bearing output bytes — the source for filter re-feed and the
    /// copy-output action. Mutable so filter can swap the displayed slice
    /// without losing the original.
    pub(crate) full_output: Rc<RefCell<String>>,
    /// Filtered output override. `None` renders `full_output` directly, so an
    /// ordinary finished block does not retain a second copy of a potentially
    /// huge raw ANSI log. Allocated only while a filter changes the bytes.
    pub(crate) displayed_output: Rc<RefCell<Option<String>>>,
    /// Lazy-populated ANSI-stripped view of `full_output`, used as the haystack
    /// for find-within-blocks. Avoids re-stripping on every keystroke. Cleared
    /// when `full_output` is rewritten by a filter action; otherwise kept for
    /// the lifetime of the block (finished blocks are append-once in practice).
    pub(crate) stripped_output: Rc<RefCell<Option<String>>>,
    pub(crate) cmd_text: String,
    /// Presentation cache only; execution re-checks the current BlockData.
    pub(crate) command_replay_is_exact: Rc<Cell<bool>>,
    command_source_notice: gtk4::Label,
    pub(crate) copy_cmd_btn: gtk4::Button,
    pub(crate) copy_output_btn: gtk4::Button,
    pub(crate) rerun_btn: gtk4::Button,
    pub(crate) header_row: gtk4::Box,
    context_segments: Rc<RefCell<Vec<(String, String)>>>,
    context_button: gtk4::Button,
    pub(super) more_btn: gtk4::Button,
    pub(crate) action_box: gtk4::Box,
    /// Keyboard affordances shown only while this block is selected.
    pub(crate) selection_hint: gtk4::Label,
    pub(crate) review_selection: gtk4::Button,
    /// Persistent selection legend kept separate from transient refusal text.
    /// A second refusal may arrive before the first timeout; restoring from
    /// the label itself would then preserve the first refusal indefinitely.
    pub(crate) selection_hint_steady: Rc<RefCell<String>>,
    /// Invalidates older refusal timeouts after another status or selection
    /// transition takes ownership of the label.
    pub(crate) selection_feedback_generation: Rc<Cell<u64>>,
    /// Toggle the output filter while preserving the current query.
    pub(crate) toggle_filter: Rc<dyn Fn()>,
    /// Fold or unfold this card's output. Stored, like `toggle_filter`, so the
    /// pane can drive it in bulk: triaging a long session should not mean one
    /// chevron click per card.
    set_collapsed: Rc<dyn Fn(bool)>,
    pub(crate) can_collapse: bool,
    /// The card's folded state. The collapsed summary's visibility is the one
    /// signal that is also correct for image-only cards, whose output VTE stays
    /// hidden while expanded.
    collapsed_summary: gtk4::Button,
    /// Hidden because the pane is narrowed to a subset of the stream.
    ///
    /// Distinct from virtualization (which hides a card's content while keeping
    /// a measured placeholder, so the document keeps its size) and from the
    /// alt-screen hand-off (which hides everything temporarily): a filtered-out
    /// card must contribute no height at all, and must stay hidden when the
    /// alt-screen app gives the viewport back.
    filtered_out: Rc<Cell<bool>>,
    /// Late-bound "hand keyboard focus back to the live prompt" action.
    /// The card is built before it knows which pane owns it, so
    /// [`FinishedBlock::connect_actions`] fills this in. Used when the filter
    /// row closes itself from the keyboard: hiding the focused entry without
    /// this would strand focus, and stranded focus is exactly where Block-only
    /// keys stop working.
    restore_live_focus: LateBoundAction,
    /// Re-fit the output to the pane's current height. See
    /// [`FinishedBlock::refit_output_to_viewport`].
    #[cfg(any(test, forge_legacy_renderer))]
    refit_output: Rc<dyn Fn() -> Option<i32>>,
    /// Cost cache for deriving wrapped rows from the displayed transcript.
    /// Kept separate from the render stamp because equal row counts do not
    /// prove that VTE already contains the right text or geometry.
    visual_rows_cache: Rc<Cell<Option<OutputVisualRowsCacheEntry>>>,
    /// What the output VTE currently holds. A find pass records this with each
    /// surface it scans; a resize, an expand or a filter changes it, and the
    /// recorded native search cursor for that surface is then meaningless.
    render_stamp: Rc<RenderStampState>,
    /// Font scale a virtualized card has not adopted yet. Ctrl+scroll emits a
    /// notch every 0.025, and each one used to reset the font metrics of two
    /// VTEs on every retained card — including the ones virtualization had
    /// already hidden, which cannot show the result. Off-screen cards record
    /// the target instead and apply it on their way back into the viewport,
    /// before the map-time render measures anything.
    pending_font_scale: Rc<Cell<Option<f64>>>,
    displayed_generation: Rc<Cell<u64>>,
    /// Warp-style jump affordance for oversized output.
    pub(crate) jump_bottom_btn: gtk4::Button,
    pub(crate) expand_btn: gtk4::Button,
    pub(crate) bookmark_star: gtk4::Label,
    pub(crate) status_icon: gtk4::Label,
    /// Header chip naming an untrusted completion; hidden on healthy/background records.
    lifecycle_chip: gtk4::Label,
    /// Dim header note shown when the card is not the command's whole output
    /// (the capture ring or the replay's history budget dropped its head).
    pub(super) output_notice: gtk4::Label,
    /// Column count the output VTE is sized to — needed for re-feed (filter).
    pub(crate) cols: i64,
    /// Visible rows allocated to this full-height finished block.
    pub(crate) viewport_cap: i64,
    /// Whether this block exceeds the configured long-output threshold.
    pub(crate) long_output: bool,
    /// Whole-block retained-memory estimate, including its aligned BlockData.
    estimated_retained_bytes: usize,
}

impl Clone for FinishedBlock {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            is_background: self.is_background,
            widget: self.widget.clone(),
            content: self.content.clone(),
            virtualized_height: self.virtualized_height.clone(),
            virtualized: self.virtualized.clone(),
            compact: self.compact.clone(),
            prompt_text: self.prompt_text.clone(),
            #[cfg(any(test, forge_legacy_renderer))]
            command_vte: self.command_vte.clone(),
            #[cfg(forge_shared_terminal)]
            command_document: self.command_document.clone(),
            command_row: self.command_row.clone(),
            #[cfg(any(test, forge_legacy_renderer))]
            output_vte: self.output_vte.clone(),
            #[cfg(forge_shared_terminal)]
            output_document: self.output_document.clone(),
            #[cfg(forge_shared_terminal)]
            output_archive: self.output_archive.clone(),
            #[cfg(forge_shared_terminal)]
            output_document_height: self.output_document_height.clone(),
            output_scrollbar: self.output_scrollbar.clone(),
            cmd_text: self.cmd_text.clone(),
            command_replay_is_exact: self.command_replay_is_exact.clone(),
            command_source_notice: self.command_source_notice.clone(),
            full_output: self.full_output.clone(),
            displayed_output: self.displayed_output.clone(),
            stripped_output: self.stripped_output.clone(),
            copy_cmd_btn: self.copy_cmd_btn.clone(),
            copy_output_btn: self.copy_output_btn.clone(),
            rerun_btn: self.rerun_btn.clone(),
            header_row: self.header_row.clone(),
            context_segments: self.context_segments.clone(),
            context_button: self.context_button.clone(),
            more_btn: self.more_btn.clone(),
            action_box: self.action_box.clone(),
            selection_hint: self.selection_hint.clone(),
            review_selection: self.review_selection.clone(),
            selection_hint_steady: self.selection_hint_steady.clone(),
            selection_feedback_generation: self.selection_feedback_generation.clone(),
            toggle_filter: self.toggle_filter.clone(),
            set_collapsed: self.set_collapsed.clone(),
            can_collapse: self.can_collapse,
            collapsed_summary: self.collapsed_summary.clone(),
            filtered_out: self.filtered_out.clone(),
            restore_live_focus: self.restore_live_focus.clone(),
            #[cfg(any(test, forge_legacy_renderer))]
            refit_output: self.refit_output.clone(),
            visual_rows_cache: self.visual_rows_cache.clone(),
            render_stamp: self.render_stamp.clone(),
            pending_font_scale: self.pending_font_scale.clone(),
            displayed_generation: self.displayed_generation.clone(),
            jump_bottom_btn: self.jump_bottom_btn.clone(),
            expand_btn: self.expand_btn.clone(),
            bookmark_star: self.bookmark_star.clone(),
            status_icon: self.status_icon.clone(),
            lifecycle_chip: self.lifecycle_chip.clone(),
            output_notice: self.output_notice.clone(),
            cols: self.cols,
            viewport_cap: self.viewport_cap,
            long_output: self.long_output,
            estimated_retained_bytes: self.estimated_retained_bytes,
        }
    }
}

/// Lightweight shell-command syntax highlighter (Warp-style). Emits an ANSI
/// (SGR) string so it can flow through the same `set_active_output_buffer`
/// rendering path as real shell output. Best-effort, dependency-free:
///   - command name (first word, and first word after a pipe/operator): bold cyan
///   - flags (`-x`, `--long`): dim/gray
///   - quoted strings: green
///   - operators (`| & ; > <`): magenta
///   - `$VAR` references: cyan
///
/// Whitespace and all other text are emitted verbatim in the default color, so
/// the reconstructed buffer text matches the command exactly.
pub(crate) fn highlight_command_to_ansi(cmd: &str) -> String {
    const RESET: &str = "\x1b[0m";
    let chars: Vec<char> = cmd.chars().collect();
    let mut out = String::with_capacity(cmd.len() + 32);
    let mut i = 0;
    let mut expect_command = true;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            out.push(c);
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            let start = i;
            i += 1;
            while i < chars.len() {
                if quote == '"' && chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                let done = chars[i] == quote;
                i += 1;
                if done {
                    break;
                }
            }
            out.push_str("\x1b[32m");
            out.extend(chars[start..i].iter());
            out.push_str(RESET);
            expect_command = false;
            continue;
        }
        if matches!(c, '|' | '&' | ';' | '>' | '<') {
            let start = i;
            while i < chars.len() && matches!(chars[i], '|' | '&' | ';' | '>' | '<') {
                i += 1;
            }
            out.push_str("\x1b[35m");
            out.extend(chars[start..i].iter());
            out.push_str(RESET);
            expect_command = true;
            continue;
        }
        let start = i;
        while i < chars.len() {
            let cc = chars[i];
            if cc.is_whitespace() || matches!(cc, '|' | '&' | ';' | '>' | '<' | '"' | '\'') {
                break;
            }
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        if word.starts_with('-') {
            out.push_str("\x1b[90m");
            out.push_str(&word);
            out.push_str(RESET);
        } else if word.starts_with('$') {
            out.push_str("\x1b[36m");
            out.push_str(&word);
            out.push_str(RESET);
        } else if expect_command {
            out.push_str("\x1b[1;36m");
            out.push_str(&word);
            out.push_str(RESET);
            expect_command = false;
        } else {
            out.push_str(&word);
        }
    }
    out
}

/// Filter raw output (ANSI preserved) to the lines matching `query`, honoring
/// regex / case / invert and `context` lines of surroundings (Warp's
/// BlockFilterQuery). An empty query or byte-identical result borrows `full`;
/// invalid regexes remain errors so the UI can report them.
fn filter_output_lines<'a>(
    full: &'a str,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    invert: bool,
    context: usize,
) -> Result<std::borrow::Cow<'a, str>, regex::Error> {
    if query.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(full));
    }
    let re = if use_regex {
        Some(
            regex::RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .build()?,
        )
    } else {
        None
    };
    let ascii_query = (!case_sensitive && query.is_ascii()).then(|| query.to_ascii_lowercase());
    let lc_query = if case_sensitive || ascii_query.is_some() {
        String::new()
    } else {
        query.to_lowercase()
    };
    let lines: Vec<&str> = full.lines().collect();
    let matches_line = |line: &str| -> bool {
        let hit = if let Some(ref re) = re {
            re.is_match(line)
        } else if case_sensitive {
            line.contains(query)
        } else if let Some(ref q) = ascii_query {
            if line.is_ascii() {
                contains_case_insensitive(line.as_bytes(), q.as_bytes())
            } else {
                line.to_lowercase().contains(q.as_str())
            }
        } else {
            line.to_lowercase().contains(&lc_query)
        };
        hit ^ invert
    };
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if matches_line(line) {
            let lo = i.saturating_sub(context);
            let hi = (i + context + 1).min(lines.len());
            for slot in keep.iter_mut().take(hi).skip(lo) {
                *slot = true;
            }
        }
    }
    // Joining lines normalizes CRLF and removes a final LF. Borrow only
    // when every line is retained and those transformations are inert.
    if keep.iter().all(|kept| *kept) && !full.ends_with('\n') && !full.contains("\r\n") {
        return Ok(std::borrow::Cow::Borrowed(full));
    }
    let (kept_lines, kept_bytes) = lines
        .iter()
        .zip(&keep)
        .filter(|(_, kept)| **kept)
        .fold((0usize, 0usize), |(count, bytes), (line, _)| {
            (count + 1, bytes + line.len())
        });
    let mut out = String::with_capacity(kept_bytes + kept_lines.saturating_sub(1));
    let mut wrote_line = false;
    for (line, keep) in lines.iter().zip(keep.iter()) {
        if !*keep {
            continue;
        }
        if wrote_line {
            out.push('\n');
        }
        out.push_str(line);
        wrote_line = true;
    }
    Ok(std::borrow::Cow::Owned(out))
}

/// Resolve the text currently shown by a finished output surface. The common
/// unfiltered state borrows `full` directly instead of retaining a duplicate
/// `String`; a filter allocates an override only when it changes the bytes.
pub(crate) fn resolved_finished_output<'a>(
    full: &'a str,
    display_override: &'a Option<String>,
) -> &'a str {
    display_override.as_deref().unwrap_or(full)
}

fn filtered_output_override(full: &str, shown: std::borrow::Cow<'_, str>) -> Option<String> {
    match shown {
        std::borrow::Cow::Borrowed(_) => None,
        std::borrow::Cow::Owned(shown) => (shown != full).then_some(shown),
    }
}

fn output_row_count(text: &str) -> i64 {
    literal_output_row_count(output_display_text(text))
}

fn literal_output_row_count(text: &str) -> i64 {
    if text.is_empty() {
        1
    } else {
        let trailing_blank_row =
            text.ends_with('\n') || (text.ends_with('\r') && !text.ends_with("\r\n"));
        let rows = text.lines().count().max(1) as i64;
        if trailing_blank_row {
            rows + 1
        } else {
            rows
        }
    }
}

#[cfg(test)]
thread_local! {
    static OUTPUT_VISUAL_ROW_COUNT_CALLS: Cell<usize> = const { Cell::new(0) };
    static OUTPUT_VISUAL_ROWS_CACHE_HITS: Cell<usize> = const { Cell::new(0) };
    static OUTPUT_VISUAL_ROWS_CACHE_MISSES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OutputVisualRowsCacheEntry {
    effective_cols: i64,
    displayed_generation: u64,
    rows: i64,
}

/// Rows occupied after VTE wraps the snapshot at `cols`. Finished cards need
/// this rather than the logical line count, otherwise long stack-trace lines
/// are still pushed into the VTE's private scrollback.
pub(crate) fn output_visual_row_count(text: &str, cols: i64) -> i64 {
    output_visual_row_count_with_plain(text, None, cols)
}

pub(super) fn output_visual_row_count_with_plain(
    text: &str,
    stripped: Option<&str>,
    cols: i64,
) -> i64 {
    #[cfg(test)]
    OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
    // Count what the terminal leaves on screen, not the byte stream used to
    // produce it. Programs such as apt repeatedly repaint a progress row with
    // CR + EL and wrap ordinary text in SGR/OSC sequences. Counting those
    // control bytes (and every overwritten progress update) can turn a short
    // result into a false "long output" block. Long blocks are fitted to the
    // pane height, so that misclassification shows up as a large blank tail.
    // `strip_ansi` applies the horizontal cursor/erase semantics as well as
    // removing escape sequences, which makes this estimate match the VTE
    // snapshot closely enough for the short/long decision. Ordinary text is
    // byte-for-byte identical after replay, so borrow it directly and avoid an
    // equally large allocation. ESC, CR, and BS are the conservative slow-path
    // identity boundary already used by `strip_ansi_with_clear_detect`.
    let rendered;
    let text = if memchr::memchr3(0x1b, b'\r', b'\x08', text.as_bytes()).is_none() {
        text
    } else if let Some(stripped) = stripped {
        stripped
    } else {
        rendered = strip_ansi(text);
        rendered.as_str()
    };
    plain_visual_row_count(output_display_text(text), cols)
}

/// A command's leading and trailing newlines are part of the snapshot.
/// Output alone strips its framing lines before measuring. Shrinking a
/// command to the output estimate during allocation can evict its first
/// row once VTE has retired the temporary scrollback.
pub(super) fn plain_visual_row_count(text: &str, cols: i64) -> i64 {
    use unicode_width::UnicodeWidthChar;

    let cols = cols.max(1) as usize;
    if text.is_empty() {
        return 1;
    }

    text.split('\n')
        .map(|line| {
            let line = line.trim_end_matches('\r');
            // A glyph cannot occupy more columns than its UTF-8 encoding.
            // Tabs still need the column walk because they can advance farther.
            if cols > 1 && line.len() <= cols && !line.as_bytes().contains(&b'\t') {
                return 1;
            }
            if line.len() > cols && line.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
                return line.len().div_ceil(cols) as i64;
            }

            // Preserve the existing conservative estimate for a degenerate
            // one-column grid, where a two-cell glyph cannot fit at all.
            if cols == 1 {
                let mut width = 0usize;
                for ch in line.chars() {
                    width += match ch {
                        '\t' => 8 - (width % 8),
                        _ => UnicodeWidthChar::width(ch).unwrap_or(0),
                    };
                }
                return width.max(1) as i64;
            }

            let mut rows = 1i64;
            let mut column = 0usize;
            for ch in line.chars() {
                if ch == '\t' {
                    // VTE's default tab stops are eight columns apart. HT
                    // stops at the right margin and never triggers autowrap;
                    // after a full row it leaves the pending wrap untouched.
                    // Custom tab-stop escape sequences are outside this
                    // stripped-text estimate, as are custom cursor margins.
                    if column < cols {
                        column = (column + 8 - column % 8).min(cols - 1);
                    }
                    continue;
                }
                let width = UnicodeWidthChar::width(ch).unwrap_or(0);
                if width == 0 {
                    continue;
                }
                // VTE wraps a wide glyph as a unit when only one cell remains.
                // A full last row wraps only upon the next positive-width
                // character, never a combining mark or trailing tab.
                if column + width > cols {
                    rows += 1;
                    column = 0;
                }
                column += width;
            }
            rows
        })
        .sum::<i64>()
        .max(1)
}

/// Keep pre-map and allocation requests under the same grid limit as refits.
#[cfg(any(test, forge_legacy_renderer))]
pub(super) fn command_grid_size(display: &str, cols: i64) -> (i64, i64) {
    // Measure at the width VTE will receive, even for oversized old records.
    let cols = cols.clamp(1, MAX_FINISHED_VTE_COLUMNS);
    let (cols, rows, _) =
        bounded_finished_vte_geometry(cols, plain_visual_row_count(display, cols), 0);
    (cols, rows)
}

fn cached_output_visual_row_count(
    cache: &Cell<Option<OutputVisualRowsCacheEntry>>,
    text: &str,
    effective_cols: i64,
    displayed_generation: u64,
) -> i64 {
    if let Some(entry) = cache.get().filter(|entry| {
        entry.effective_cols == effective_cols && entry.displayed_generation == displayed_generation
    }) {
        #[cfg(test)]
        OUTPUT_VISUAL_ROWS_CACHE_HITS.with(|hits| hits.set(hits.get().saturating_add(1)));
        return entry.rows;
    }

    #[cfg(test)]
    OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(|misses| misses.set(misses.get().saturating_add(1)));
    let rows = output_visual_row_count(text, effective_cols);
    cache.set(Some(OutputVisualRowsCacheEntry {
        effective_cols,
        displayed_generation,
        rows,
    }));
    rows
}

/// Start a new displayed-text generation and invalidate its derived row count.
/// Clear before wrapping so `u64::MAX -> 0` cannot alias an old generation-zero
/// entry if a future caller advances without immediately measuring.
fn advance_displayed_generation(
    generation: &Cell<u64>,
    visual_rows_cache: &Cell<Option<OutputVisualRowsCacheEntry>>,
) -> u64 {
    visual_rows_cache.set(None);
    let next = generation.get().wrapping_add(1);
    generation.set(next);
    next
}

pub(super) fn output_display_text(text: &str) -> &str {
    let text = if let Some(stripped) = text.strip_prefix("\r\n") {
        stripped
    } else if let Some(stripped) = text.strip_prefix('\n') {
        stripped
    } else if let Some(stripped) = text.strip_prefix('\r') {
        stripped
    } else {
        text
    };

    if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped
    } else if let Some(stripped) = text.strip_suffix('\r') {
        stripped
    } else {
        text
    }
}

fn line_count_text(rows: i64) -> String {
    if rows == 1 {
        "1 line".to_string()
    } else {
        format!("{rows} lines")
    }
}

/// Copy for the compact placeholder shown when a block's output is folded.
/// Keeping this as a small pure helper makes the collapsed state useful even
/// after a per-block filter changes the number of displayed rows.
fn collapsed_output_summary(rows: i64) -> String {
    format!("▸ {} hidden — click to show", line_count_text(rows))
}

fn collapsed_content_summary(rows: i64, has_text: bool, hidden_image_count: usize) -> String {
    if hidden_image_count == 0 {
        return if has_text {
            collapsed_output_summary(rows)
        } else {
            "▸ No output to show".to_string()
        };
    }
    let images = if hidden_image_count == 1 {
        "1 image".to_string()
    } else {
        format!("{hidden_image_count} images")
    };
    if has_text {
        format!(
            "▸ {} and {images} hidden — click to show",
            line_count_text(rows)
        )
    } else {
        format!("▸ {images} hidden — click to show")
    }
}

/// Human duration for the header badge. Minute-plus durations keep their
/// seconds ("1m32s") — a bare "2m" can't distinguish a 61s build from a 179s
/// one, which is exactly the range users compare across runs.
pub(crate) fn format_block_duration(dur_ms: u64) -> String {
    if dur_ms < 1000 {
        format!("{dur_ms}ms")
    } else if dur_ms < 60_000 {
        format!("{:.1}s", dur_ms as f64 / 1000.0)
    } else if dur_ms < 3_600_000 {
        let m = dur_ms / 60_000;
        let s = (dur_ms % 60_000) / 1000;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{s:02}s")
        }
    } else {
        let h = dur_ms / 3_600_000;
        let m = (dur_ms % 3_600_000) / 60_000;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m:02}m")
        }
    }
}

pub(crate) use jterm_core::exit_status::signal_name_for_exit;

/// Badge text for a non-zero exit, shared by Block cards and cross-block search
/// hit rows so one record cannot read `exit:137` beside `exit:137 SIGKILL`.
pub(crate) fn record_exit_badge_text(code: i32) -> String {
    if BlockOutcome::interrupt_signal(code).is_some() {
        BlockOutcome::interrupted_badge(code).0
    } else {
        match signal_name_for_exit(code) {
            Some(sig) => format!("exit:{code} {sig}"),
            None => format!("exit:{code}"),
        }
    }
}

/// Gregorian date for a count of days since 1970-01-01 (may be negative).
/// Howard Hinnant's civil-from-days; avoids pulling a chrono dependency for
/// one label.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// (label, tooltip) for the header timestamp. Blocks finished today show
/// wall-clock "HH:MM:SS"; blocks restored from earlier days get a
/// "MM-DD HH:MM" label so old history can't masquerade as fresh output. The
/// tooltip always carries the full local date-time.
pub(crate) fn format_block_timestamp(
    end_ms: u64,
    now_ms: u64,
    tz_offset_secs: i64,
) -> (String, String) {
    let local = end_ms as i64 / 1000 + tz_offset_secs;
    let day = local.div_euclid(86_400);
    let tod = local.rem_euclid(86_400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let (year, month, dom) = civil_from_days(day);
    let today = (now_ms as i64 / 1000 + tz_offset_secs).div_euclid(86_400);
    let label = if day == today {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{month:02}-{dom:02} {h:02}:{m:02}")
    };
    let tooltip = format!("{year:04}-{month:02}-{dom:02} {h:02}:{m:02}:{s:02}");
    (label, tooltip)
}

/// Rows consumed by a finished block outside its output VTE: metadata header,
/// command row, and card chrome. Together with the compact live input rows this
/// leaves a long block filling the rest of the pane without growing the outer
/// document by hundreds of rows.
const FINISHED_BLOCK_NON_OUTPUT_ROWS: i64 = 3;

/// A finished block never grows the outer history beyond what its pane can show
/// at once. Anything longer keeps a bounded viewport plus its own visible
/// scrollbar, which is what makes long output workable with a mouse: the card
/// stays anchored under the pointer while the wheel or the slider walks its
/// content, instead of the whole history sliding past. Manual expansion grows
/// one block only as far as the configured expanded-row ceiling; exceptionally
/// large snapshots remain usable through the same inner scrollbar.
fn finished_output_cap(
    output_rows: i64,
    fitted_cap: i64,
    manually_expanded: bool,
    max_expanded_cap: i64,
) -> i64 {
    let output_rows = output_rows.max(1);
    if manually_expanded {
        max_expanded_cap.max(fitted_cap).max(1).min(output_rows)
    } else {
        fitted_cap.max(1).min(output_rows)
    }
}

/// True when the whole snapshot fits the block's current viewport, so the VTE
/// can take its natural height and needs no inner scrollbar.
fn output_fits_viewport(output_rows: i64, cap: i64) -> bool {
    output_rows.max(1) <= cap.max(1)
}

/// Identity of the snapshot picture that is currently on screen.
///
/// The fitted cap itself is not part of that picture. A three-row result looks
/// identical with a three-row or a twenty-four-row cap, so treating the cap as
/// identity needlessly clears and re-feeds VTE during map/resize churn. Record
/// only the columns, visible rows, whether all content fits, and text generation.
fn output_render_stamp(cols: i64, output_rows: i64, cap: i64, generation: u64) -> RenderStamp {
    (
        cols.max(1),
        output_rows.max(1).min(cap.max(1)),
        output_fits_viewport(output_rows, cap),
        generation,
    )
}

/// Test-only view of [`output_render_stamp`], so the find module can pin what
/// a re-render actually changes without duplicating the packing rule.
#[cfg(test)]
pub(crate) fn output_render_stamp_for_test(
    cols: i64,
    output_rows: i64,
    cap: i64,
    generation: u64,
) -> RenderStamp {
    output_render_stamp(cols, output_rows, cap, generation)
}

fn fitted_output_rows_for_viewport(
    viewport_rows: Option<i64>,
    fallback_rows: i64,
    output_rows: i64,
) -> i64 {
    let output_rows = output_rows.max(1);
    let reserve = super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS;
    viewport_rows
        .map(|rows| rows.saturating_sub(reserve))
        .unwrap_or(fallback_rows)
        .max(3)
        .min(output_rows)
}

#[cfg(any(test, forge_legacy_renderer))]
fn fitted_output_rows_for_widget(
    vte: &vte4::Terminal,
    fallback_rows: i64,
    output_rows: i64,
) -> i64 {
    let viewport_rows = vte
        .ancestor(gtk4::ScrolledWindow::static_type())
        // Only the terminal canvas contains the live editor for which these
        // rows are reserved. An inspector/preview scroller must not acquire a
        // smaller cap merely because its first allocation has now completed.
        .filter(|widget| widget.has_css_class("block-scroll"))
        .and_then(|widget| widget.downcast::<gtk4::ScrolledWindow>().ok())
        .and_then(|scroll| super::viewport_rows_for(vte, &scroll));
    fitted_output_rows_for_viewport(viewport_rows, fallback_rows, output_rows)
}

/// Columns a finished-block render must assume for row and height math.
///
/// A snapshot VTE's grid follows its *allocation*, not `set_size`: once the
/// pane is narrower than the block's recorded width, VTE re-wraps at the
/// allocated columns no matter what the render requested. Counting rows at the
/// recorded width then requests one height while the post-feed settle pass
/// measures another, and that disagreement is re-applied on every remap — with
/// virtualization toggling cards at the viewport boundary, the document
/// geometry ping-pongs between the two heights (the narrow-pane two-frame
/// flicker). Below the recorded width, follow the allocation; at or above it,
/// keep the recorded columns so restored output preserves its original line
/// breaks. Falls back to the recorded columns while the widget has no
/// allocation yet (first map), where the settle pass corrects any residue.
#[cfg(any(test, forge_legacy_renderer))]
fn effective_render_cols(vte: &vte4::Terminal, recorded_cols: i64) -> i64 {
    clamp_render_cols(recorded_cols, vte.width() as i64, vte.char_width())
}

/// Pure core of [`effective_render_cols`]: clamp the recorded columns by what
/// `width_px` can hold at `cell_width_px`, keeping VTE's two-column floor.
fn clamp_render_cols(recorded_cols: i64, width_px: i64, cell_width_px: i64) -> i64 {
    let recorded = recorded_cols.max(1);
    if cell_width_px <= 0 || width_px <= 0 {
        return recorded;
    }
    recorded.min((width_px / cell_width_px).max(2))
}

fn block_edge_scroll_target(
    current: f64,
    relative_top: f64,
    block_height: f64,
    page_size: f64,
    lower: f64,
    upper: f64,
    bottom: bool,
) -> f64 {
    let max_value = (upper - page_size).max(lower);
    let absolute_top = current + relative_top;
    let target = if bottom {
        absolute_top + block_height - page_size
    } else {
        absolute_top
    };
    target.clamp(lower, max_value)
}

/// Move the inner terminal and return the unconsumed delta in the original
/// input units. Forward that remainder in the same event: a partial movement
/// at a capped output's edge must not create a dead strip between surfaces.
/// VTE adjustments use rows; precision deltas use pixels, without page scaling.
pub(crate) fn scroll_adjustment_by_input(
    adjustment: &gtk4::Adjustment,
    delta: f64,
    surface: bool,
    row_height: f64,
) -> f64 {
    if !delta.is_finite() || delta == 0.0 {
        return 0.0;
    }
    let before = adjustment.value();
    let rows_per_unit = if surface {
        1.0 / row_height.max(1.0)
    } else {
        (adjustment.page_size() / 10.0).max(1.0)
    };
    if surface {
        let upper = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
        let target = (before + delta * rows_per_unit).clamp(adjustment.lower(), upper);
        adjustment.set_value(target);
    } else {
        scroll_adjustment_by_wheel(adjustment, delta);
    }
    super::scroll_transfer::remaining_delta(delta, before, adjustment.value(), rows_per_unit)
}

pub(crate) fn scroll_adjustment_by_wheel(adj: &gtk4::Adjustment, dy: f64) -> bool {
    let max_value = (adj.upper() - adj.page_size()).max(adj.lower());
    if dy < 0.0 && adj.value() <= adj.lower() + f64::EPSILON {
        return false;
    }
    if dy > 0.0 && adj.value() >= max_value - f64::EPSILON {
        return false;
    }
    let step = (adj.page_size() / 10.0).max(1.0);
    let target = (adj.value() + dy * step).clamp(adj.lower(), max_value);
    adj.set_value(target);
    true
}

/// Whether the event being handled by `controller` measures its delta in
/// surface pixels rather than wheel steps.
pub(crate) fn scroll_unit_is_surface(controller: &gtk4::EventControllerScroll) -> bool {
    controller.unit() == gtk4::gdk::ScrollUnit::Surface
}

fn schedule_block_edge_scroll(widget: &gtk4::Box, outer: &gtk4::ScrolledWindow, bottom: bool) {
    let widget = widget.downgrade();
    let outer = outer.downgrade();
    glib::idle_add_local_once(move || {
        let (Some(widget), Some(outer)) = (widget.upgrade(), outer.upgrade()) else {
            return;
        };
        let Some(bounds) = widget.compute_bounds(&outer) else {
            return;
        };
        let adj = outer.vadjustment();
        let target = block_edge_scroll_target(
            adj.value(),
            bounds.y() as f64,
            bounds.height() as f64,
            adj.page_size(),
            adj.lower(),
            adj.upper(),
            bottom,
        );
        adj.set_value(target);
    });
}

pub(crate) fn estimated_cell_height_px(config: &Config) -> i32 {
    let parts: Vec<&str> = config.font_desc.split_whitespace().collect();
    let base_size = parts
        .last()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(14.0);
    (base_size
        * config.default_font_scale
        * (96.0 / 72.0)
        * 1.2
        * super::alt_screen::BLOCK_CELL_HEIGHT_SCALE)
        .ceil()
        .max(1.0) as i32
}

/// Card height for its visible terminal rows at a known cell height. Every card
/// has one metadata-header row; background cards have no command row, and
/// command cards with no output hide the output VTE entirely. Keeping those
/// structural rows explicit is important for virtualization: an extra phantom
/// row makes a card at the viewport boundary alternate between its measured and
/// placeholder heights.
/// Non-terminal vertical chrome in a finished card. The six-pixel difference
/// is exactly the density switch's imperative geometry: outer top/bottom
/// margins shrink by two pixels and header top/bottom margins by four.
const FINISHED_CARD_ROOMY_VCHROME_PX: i32 = 30;
const FINISHED_CARD_COMPACT_VCHROME_PX: i32 = 24;

const fn finished_card_vchrome_px(compact: bool) -> i32 {
    if compact {
        FINISHED_CARD_COMPACT_VCHROME_PX
    } else {
        FINISHED_CARD_ROOMY_VCHROME_PX
    }
}

fn finished_block_height_for_rows(
    cell_height_px: i32,
    command_rows: i64,
    output_rows: i64,
    compact: bool,
) -> i32 {
    let rows = 1i64
        .saturating_add(command_rows.max(0))
        .saturating_add(output_rows.max(0))
        .clamp(1, i32::MAX as i64) as i32;
    rows.saturating_mul(cell_height_px.max(1))
        .saturating_add(finished_card_vchrome_px(compact))
}

pub(super) fn finished_output_display_size(cols: i64) -> (u16, u16) {
    // Archived fallbacks historically use the terminal replay's 24-row default.
    (cols.clamp(1, u16::MAX as i64) as u16, 24)
}

/// Virtualization metadata must follow terminal visual rows rather than logical
/// newlines. Wide glyphs and long stack-trace lines can wrap many times.
/// Values `finalize_block` already derived from the very bytes it is about to
/// hand to [`FinishedBlock::new_with_pool`].
///
/// The row count is a unicode-width walk (plus a `strip_ansi` replay when the
/// text still has escapes in it). Recomputing it inside the constructor walked
/// a 1.3 MB transcript a second time for a number the caller was already
/// holding. `None` keeps the old self-sufficient behavior for restore paths
/// and tests.
#[derive(Default)]
pub(crate) struct FinishedBlockPrecomputed {
    pub(super) finished_document: Option<Arc<FinishedDocument>>,
    // This projection belongs to the card. Durable history owns its own text.
    pub(super) display_projection: Option<FinishedOutputProjection>,
    #[cfg(forge_shared_terminal)]
    pub(crate) document_command: bool,
    #[cfg(forge_shared_terminal)]
    pub(crate) document_output: bool,
    command_exact: bool,
    command_truncated: bool,
    pub(crate) output_preview: Option<String>,
    pub(crate) output_rows: Option<i64>,
}

impl FinishedBlockPrecomputed {
    pub(super) fn documents(config: &Config) -> Self {
        #[cfg(not(forge_shared_terminal))]
        let _ = config;
        #[cfg(forge_shared_terminal)]
        let foreground_documents = matches!(
            config.terminal_mode,
            crate::config::TerminalMode::Block | crate::config::TerminalMode::Chat
        ) && std::env::var_os("JTERM_SHARED_FINISHED_COMMANDS")
            .is_none_or(|value| value == "1");
        Self {
            #[cfg(forge_shared_terminal)]
            document_command: foreground_documents,
            #[cfg(forge_shared_terminal)]
            document_output: std::env::var_os("JTERM_SHARED_FINISHED_OUTPUT")
                .is_none_or(|value| value == "1"),
            ..Self::default()
        }
    }
}

pub(crate) fn estimated_finished_block_height_for_text(
    config: &Config,
    command: &str,
    output: &str,
    cols: i64,
) -> i32 {
    let output_rows = if output.trim().is_empty() {
        0
    } else {
        output_visual_row_count(output, cols).max(1)
    };
    estimated_finished_block_height_for_rows(config, command, output_rows, cols)
}

/// The same estimate from an output row count the caller already holds.
///
/// `output_visual_row_count` is a per-character unicode-width walk over the
/// whole transcript, preceded by a full `strip_ansi` whenever the text still
/// carries escapes. `finalize_block` needs that count anyway to build the card,
/// so it derives it once and threads it through here instead of paying for a
/// second identical walk on the way to the same number. `output_rows` follows
/// this function's own convention: 0 for output that trims to nothing.
pub(crate) fn estimated_finished_block_height_for_rows(
    config: &Config,
    command: &str,
    output_rows: i64,
    cols: i64,
) -> i32 {
    let command_rows = if command.trim().is_empty() {
        0
    } else {
        plain_visual_row_count(command, cols)
    };
    let fallback_cap = (config.finished_block_viewport_rows as i64).max(3);
    let visible_output_rows = if output_rows == 0 {
        0
    } else {
        finished_output_cap(
            output_rows,
            fallback_cap,
            false,
            config.finished_block_max_expanded_rows as i64,
        )
    };
    if matches!(config.terminal_mode, crate::config::TerminalMode::Block) {
        return super::developer_block::estimated_height(
            estimated_cell_height_px(config),
            command_rows,
            visible_output_rows,
        );
    }
    finished_block_height_for_rows(
        estimated_cell_height_px(config),
        command_rows,
        visible_output_rows,
        config.block_compact,
    )
}

/// Keyboard affordances shown on the active edge of a block selection. The
/// selection synchronizer chooses the truthful capability row for the current
/// shape. Destructive Delete remains available and undoable, but is omitted
/// from this high-frequency hint; Escape remains visible for every selection.
pub(crate) const SELECTION_HINT_RUN: &str = "Esc cancel  ·  ↵ recall  ·  Ctrl+↵ run";
pub(crate) const SELECTION_HINT_RECALL: &str = "Esc cancel  ·  ↵ recall";
pub(crate) const SELECTION_HINT_REMOVE: &str = "Esc cancel";
pub(crate) const SELECTION_HINT_MIN_CHARS: i32 = 14;

/// Natural-width cap for the right-hand exit badge. Wide enough that it
/// never ellipsizes at ordinary pane
/// widths, and small enough that a narrow split makes them yield instead of
/// forcing the header past the pane's own width.
const HEADER_META_MAX_CHARS: i32 = 22;

/// Left gutter shared by a card's output rows and the summaries that stand in
/// for them.
///
/// It matches `.block-prompt-chevron`'s `margin-left`, so the chevron — the
/// card's column zero — and the output's column zero share one edge, the way a
/// prompt and its output do in a real terminal. Before this the output VTE sat
/// at zero, hard against the status stripe and left of the chevron, while the
/// collapsed summary and the image strip sat at 18px, so folding a card shifted
/// its text sideways.
///
/// It costs the output VTE these pixels, which at typical cell widths is about
/// one column. A finished card is already clamped to whatever width the pane
/// offers it (`effective_render_cols`) and already re-wraps relative to the
/// live surface, so this narrows an existing clamp rather than introducing one.
const BLOCK_GUTTER_PX: i32 = 10;

/// Late-bound action a card can be handed after construction. `None` until the
/// pane that owns the card supplies it.
type LateBoundAction = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
/// The same, held weakly: used where the holder must not keep the action (and
/// through it the card's state) alive.
type LateBoundWeakAction = Rc<RefCell<Option<std::rc::Weak<dyn Fn()>>>>;

/// The tooltip of a failure badge that names a signal. SIGSTOP, SIGTSTP,
/// SIGTTIN and SIGTTOU (147-150) stop a job rather than end it — `fg`
/// resumes it — so "terminated" would be wrong for them.
pub(crate) fn failure_badge_tooltip(code: i32, signal: &str) -> String {
    if jterm_core::exit_status::is_job_stop(code) {
        format!("128 + signal number: suspended by {signal} — resume with fg")
    } else {
        format!("128 + signal number: terminated by {signal}")
    }
}

/// The finished card's notices that its text is not the command's whole
/// output; see `finished_output_notice`. Shared with anvil via jterm_core.
pub(crate) use jterm_core::output_notice::{
    known_output_notice, output_notice_tooltip,
    EARLIER_OUTPUT_NOT_RETAINED as FINISHED_OUTPUT_NOT_RETAINED,
    OUTPUT_PARTLY_RETAINED as FINISHED_OUTPUT_PARTLY_RETAINED,
    OUTPUT_TEXT_TRUNCATED as FINISHED_OUTPUT_TEXT_TRUNCATED,
};

/// Fade a card's quick-action strip in or out without changing its allocation.
///
/// The strip must keep its width in both states: the header's hexpanding
/// spacer sits immediately before the metadata run, so a strip that appears
/// and disappears drags the timestamp, duration and exit badge sideways with
/// it. Insensitive while faded so the invisible buttons take neither pointer
/// nor keyboard focus. `can_target` must move with the visual state too: an
/// opacity-zero child that remains pickable creates a transparent dead zone in
/// the card header for touch and other no-hover input.
pub(crate) fn reveal_block_actions(action_box: &gtk4::Box, revealed: bool) {
    // Pointer exit and selection changes must not disable a keyboard-focused
    // descendant. Focus leave performs the final hide once navigation moves on.
    let revealed = revealed || action_box.has_css_class("block-actions-focused");
    action_box.set_opacity(if revealed { 1.0 } else { 0.0 });
    action_box.set_can_target(revealed);
    action_box.set_sensitive(revealed);
}

/// Whether a key pressed inside a card's filter entry should close the filter.
///
/// Escape is the universal dismissal, and Alt+Shift+F is the shortcut that
/// opened the row — it lives on the pane's live-VTE controller, so while the
/// entry holds focus it never reaches the pane and has to be answered here.
/// Everything else (including Ctrl chords and plain typing) belongs to the
/// entry.
fn filter_row_key_closes(keyval: gtk4::gdk::Key, modifiers: gtk4::gdk::ModifierType) -> bool {
    use gtk4::gdk::{Key, ModifierType};

    let chord = modifiers
        & (ModifierType::CONTROL_MASK
            | ModifierType::SHIFT_MASK
            | ModifierType::ALT_MASK
            | ModifierType::SUPER_MASK
            | ModifierType::META_MASK
            | ModifierType::HYPER_MASK);
    (keyval == Key::Escape && chord.is_empty())
        || (matches!(keyval, Key::f | Key::F)
            && chord == (ModifierType::ALT_MASK | ModifierType::SHIFT_MASK))
}

/// One feedback timer per action. Rapid clicks extend the latest feedback
/// without adopting a previous transient icon/tooltip as the permanent state.
struct ButtonFeedback {
    icon: Option<glib::GString>,
    tooltip: Option<glib::GString>,
    pending: RefCell<Option<glib::SourceId>>,
}

impl ButtonFeedback {
    fn new(button: &gtk4::Button) -> Rc<Self> {
        Rc::new(Self {
            icon: button.icon_name(),
            tooltip: button.tooltip_text(),
            pending: RefCell::new(None),
        })
    }

    fn flash(self: &Rc<Self>, button: &gtk4::Button, icon: &str, tooltip: &str) {
        if let Some(pending) = self.pending.borrow_mut().take() {
            pending.remove();
        }
        button.set_icon_name(icon);
        button.set_tooltip_text(Some(tooltip));
        let button = button.downgrade();
        let state = self.clone();
        let pending =
            glib::timeout_add_local_once(std::time::Duration::from_millis(900), move || {
                state.pending.borrow_mut().take();
                if let Some(button) = button.upgrade() {
                    if let Some(icon) = &state.icon {
                        button.set_icon_name(icon);
                    }
                    button.set_tooltip_text(state.tooltip.as_deref());
                }
            });
        *self.pending.borrow_mut() = Some(pending);
    }
}

/// SGR reset + home + clear screen + clear scrollback, fed ahead of every
/// snapshot. `reset()` acts synchronously but `feed()` data is applied
/// asynchronously: GTK can map a card several times within one main-loop turn
/// (notebook tab switches re-map pages while virtualization toggles content
/// visibility), so a later `reset()` runs before an earlier feed has been
/// processed and the queued snapshots concatenate — output repeated once per
/// map in the burst. Clearing in-stream keeps the wipe ordered with the data
/// it must precede, making re-renders idempotent.
const FINISHED_SNAPSHOT_CLEAR: &[u8] = b"\x1b[0m\x1b[H\x1b[2J\x1b[3J";

/// The exact byte stream a finished-block render feeds: the in-stream clear
/// followed by the snapshot text (see [`FINISHED_SNAPSHOT_CLEAR`]).
fn finished_snapshot_stream(display_text: &str) -> Vec<u8> {
    let mut stream = Vec::with_capacity(FINISHED_SNAPSHOT_CLEAR.len() + display_text.len());
    stream.extend_from_slice(FINISHED_SNAPSHOT_CLEAR);
    stream.extend_from_slice(display_text.as_bytes());
    stream
}

#[cfg(any(test, forge_legacy_renderer))]
fn hide_chat_snapshot_cursor(vte: &vte4::Terminal) {
    if vte.has_css_class("chat-command-terminal")
        || vte.has_css_class("chat-output-terminal")
        || vte.has_css_class("developer-command-terminal")
        || vte.has_css_class("developer-output-terminal")
    {
        vte.feed(b"\x1b[?25l");
    }
}

/// Render a finished snapshot with enough temporary capture capacity for VTE's
/// real terminal semantics. The post-feed settle pass expands short/full-height
/// blocks to the actual retained buffer span, covering ANSI cursor movement,
/// carriage-return redraws, combining/wide glyphs, tabs, and soft wrapping.
/// `(effective_cols, visible_rows, fits, generation)` — see
/// [`stamp_change_needs_refeed`] for which half is content and which geometry.
/// Identity of what a card's output VTE currently holds: wrap columns, visible
/// rows, whether the whole document fits, and which displayed text generation
/// produced it. Two equal stamps mean the parsed ring and the window onto it
/// are both unchanged; any difference means a re-feed or a re-window happened,
/// which moves every match position inside that VTE.
pub(crate) type RenderStamp = (i64, i64, bool, u64);

/// Keep render identity even when geometry/text stamps repeat. Explicit feeds
/// advance the revision; map/refit probes that leave the stamp alone do not.
pub(crate) struct RenderStampState {
    stamp: Cell<RenderStamp>,
    revision: Cell<u64>,
    pending_feed: Cell<Option<u64>>,
}

impl RenderStampState {
    fn new(stamp: RenderStamp) -> Self {
        Self {
            stamp: Cell::new(stamp),
            revision: Cell::new(0),
            pending_feed: Cell::new(None),
        }
    }

    fn get(&self) -> RenderStamp {
        self.stamp.get()
    }

    fn set(&self, stamp: RenderStamp) {
        // Never wrap back to a revision an outstanding callback could hold.
        self.revision.set(
            self.revision
                .get()
                .checked_add(1)
                .expect("finished-output render revision exhausted"),
        );
        self.stamp.set(stamp);
    }

    fn replace(&self, stamp: RenderStamp) -> RenderStamp {
        let previous = self.get();
        if previous != stamp {
            self.set(stamp);
        }
        previous
    }

    fn revision(&self) -> u64 {
        self.revision.get()
    }

    fn mark_feed_pending(&self) {
        self.pending_feed.set(Some(self.revision()));
    }

    fn pending_revision(&self) -> Option<u64> {
        self.pending_feed.get()
    }

    fn acknowledge_contents_changed(&self) {
        self.pending_feed.set(None);
    }
}

/// The stamp a surface reports when it has no per-record snapshot to
/// invalidate. It is the value a freshly constructed card starts from, and it
/// is never produced by `output_render_stamp` (which clamps both row counts to
/// at least 1), so a real card can never accidentally compare equal to it.
pub(crate) const NEUTRAL_RENDER_STAMP: RenderStamp = (0, 0, false, 0);

/// Whether a render-stamp change means the bytes in VTE are wrong, or only the
/// window onto them.
///
/// Columns decide how the transcript wraps and the generation identifies which
/// text is displayed; those two are the content. The other two are geometry,
/// and geometry alone never invalidates a parsed ring.
fn stamp_change_needs_refeed(previous: RenderStamp, next: RenderStamp) -> bool {
    previous.0 != next.0 || previous.3 != next.3
}

/// Re-window a finished VTE that already holds the right bytes.
///
/// How many rows a card SHOWS is not a property of what was fed into it: the
/// transcript is already parsed and sitting in VTE's ring, and the visible grid
/// is a window onto that ring. `render_bytes_into_finished_vte` was being used
/// for this anyway, which reset the terminal and re-parsed the whole snapshot —
/// up to a 1.3 MB re-parse per card, per re-fit, and the re-fit sweep runs on a
/// window resize. Measured on anvil, which had the identical bug: 20 window
/// resizes over one 200k-line block cost 970ms of CPU and left the card BLANK;
/// re-windowing costs 600ms and keeps the output on screen.
///
/// The scrollback dance mirrors `render_bytes_into_finished_vte`: arm a
/// generous limit first so no `set_size` in either direction can trim the ring,
/// then settle on the real one, which keeps screen + scrollback at exactly the
/// same total the feed path left behind.
#[cfg(any(test, forge_legacy_renderer))]
fn rewindow_finished_vte(
    vte: &vte4::Terminal,
    cols: i64,
    visible_rows: i64,
    requested_scrollback: i64,
    expand_to_buffer: bool,
    expected_tail: Option<&str>,
) {
    #[cfg(test)]
    super::alt_screen::trace_find_render("rewindow-before", vte);

    let (cols, visible_rows, scrollback) =
        bounded_finished_vte_geometry(cols, visible_rows.max(1), requested_scrollback.max(64));
    let cell_height = vte.char_height() as i32;
    if cell_height > 0 {
        vte.set_height_request(finished_vte_height_px(visible_rows, cell_height));
    }
    vte.set_scrollback_lines(bounded_finished_vte_max_rows(cols));
    vte.set_size(cols, visible_rows);
    vte.set_scrollback_lines(scrollback);
    // The tail gate still matters. This call feeds nothing, but an EARLIER
    // feed — the map-time render, a filter render — applies asynchronously, and
    // a re-fit can land in the same frame as it. Passing `None` makes
    // `feed_tail_applied` return true unconditionally, so the settle would
    // measure a half-parsed ring and shrink the card to the rows applied so
    // far, permanently. The bytes VTE should hold are unchanged by a
    // re-window, so the feed's own tail is still the right proof.
    if expand_to_buffer {
        settle_finished_terminal_after_feed(vte, expected_tail);
    } else {
        settle_finished_terminal_at_top(vte, expected_tail);
    }
    if let Some(adj) = vte.vadjustment() {
        adj.set_value(adj.lower());
    }
    #[cfg(test)]
    super::alt_screen::trace_find_render("rewindow-after", vte);
}

// Keep the existing geometry arguments explicit; render_state only tracks ownership.
#[allow(clippy::too_many_arguments)]
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn render_bytes_into_finished_vte(
    vte: &vte4::Terminal,
    text: &str,
    cols: i64,
    output_rows: i64,
    viewport_cap: i64,
    capture_rows: i64,
    expand_to_buffer: bool,
    render_state: &RenderStampState,
) {
    #[cfg(test)]
    super::alt_screen::trace_find_render("render-before-reset-feed", vte);

    let display_text = output_display_text(text);
    // The pixel height request below is based on this same row count. Capping
    // the VTE grid at 32 while requesting a taller widget created the large
    // blank tail visible in long cards.
    let requested_visible_rows = output_rows.min(viewport_cap).max(1);
    let overflow_rows = output_rows
        .saturating_sub(requested_visible_rows)
        .saturating_add(64);
    let requested_scrollback = capture_rows.max(overflow_rows).max(64);
    let (cols, visible_rows, scrollback) =
        bounded_finished_vte_geometry(cols, requested_visible_rows, requested_scrollback);
    let cell_height = vte.char_height() as i32;
    if cell_height > 0 {
        vte.set_height_request(finished_vte_height_px(visible_rows, cell_height));
    }
    vte.set_scroll_on_output(false);
    vte.set_size(cols, visible_rows);
    vte.set_scrollback_lines(scrollback);
    vte.reset(true, true);
    vte.set_size(cols, visible_rows);
    vte.set_scrollback_lines(scrollback);
    vte.feed(&finished_snapshot_stream(display_text));
    hide_chat_snapshot_cursor(vte);
    render_state.mark_feed_pending();
    #[cfg(test)]
    super::alt_screen::trace_find_render("render-after-queued-feed", vte);
    let settle_tail = snapshot_settle_tail(display_text);
    if expand_to_buffer {
        settle_finished_terminal_after_feed(vte, settle_tail.as_deref());
    } else {
        // feed() settles asynchronously. Keep capped snapshots anchored at the
        // first retained row without invoking the full-height settle path.
        settle_finished_terminal_at_top(vte, settle_tail.as_deref());
    }
    if let Some(adj) = vte.vadjustment() {
        adj.set_value(adj.lower());
    }
}

/// VTE treats a bare LF as “move down, retain column”. Captured command text
/// uses ordinary logical newlines, so convert only bare LF bytes to CRLF before
/// feeding the read-only command snapshot.
fn terminalize_line_breaks(bytes: &[u8]) -> Vec<u8> {
    let extra_crs = bytes
        .iter()
        .enumerate()
        .filter(|&(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
        .count();
    if extra_crs == 0 {
        return bytes.to_vec();
    }
    let mut terminal_bytes = Vec::with_capacity(bytes.len() + extra_crs);
    for (i, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            terminal_bytes.push(b'\r');
        }
        terminal_bytes.push(byte);
    }
    terminal_bytes
}

fn finished_command_bytes(display_cmd: &str) -> Vec<u8> {
    let highlighted = match display_cmd {
        "" => b"(empty)".to_vec(),
        command => highlight_command_to_ansi(command).into_bytes(),
    };
    terminalize_line_breaks(&highlighted)
}

/// Outer margins and density class of a finished card.
///
/// Construction and the live setter share this so a pane cannot end up with
/// half its cards at one density and half at the other; the CSS side of the
/// same switch keys off the `block-compact` class set here.
fn apply_card_density(outer: &gtk4::Box, compact: bool) {
    if compact {
        outer.add_css_class("block-compact");
        outer.set_margin_top(1);
        outer.set_margin_bottom(1);
        outer.set_margin_start(4);
        outer.set_margin_end(4);
    } else {
        outer.remove_css_class("block-compact");
        // Match the native renderers: two 2px edges form a 4px seam.
        outer.set_margin_top(2);
        outer.set_margin_bottom(2);
        outer.set_margin_start(8);
        outer.set_margin_end(8);
    }
}

/// Header-strip margins for the same two densities. See [`apply_card_density`].
fn apply_header_density(header_row: &gtk4::Box, compact: bool) {
    if compact {
        header_row.set_margin_start(8);
        header_row.set_margin_end(6);
        header_row.set_margin_top(3);
        header_row.set_margin_bottom(1);
    } else {
        header_row.set_margin_start(12);
        header_row.set_margin_end(8);
        header_row.set_margin_top(6);
        header_row.set_margin_bottom(2);
    }
}

fn apply_review_body_density(body: &gtk4::Widget, compact: bool) {
    let side = if compact { 8 } else { 12 };
    body.set_margin_start(side);
    body.set_margin_end(side);
    body.set_margin_top(2);
    body.set_margin_bottom(if compact { 7 } else { 11 });
}

fn apply_agent_body_density(body: &gtk4::Widget, compact: bool) {
    let side = if compact { 8 } else { 12 };
    body.set_margin_start(side);
    body.set_margin_end(side);
    body.set_margin_top(2);
    body.set_margin_bottom(if compact { 6 } else { 10 });
}

/// Update one mounted assistant notice without knowing which UI subsystem
/// created it. Correction, suggestion and Agent cards deliberately share these
/// stable CSS roles; walking only a `block-assistant` root leaves ordinary
/// finished cards and the independently-sized organism card alone.
pub(crate) fn apply_inline_assistant_density(root: &gtk4::Widget, compact: bool) -> bool {
    if !root.has_css_class("block-assistant") {
        return false;
    }
    let Ok(outer) = root.clone().downcast::<gtk4::Box>() else {
        return false;
    };
    apply_card_density(&outer, compact);

    // The hand-built suggestion and Agent-session bodies predate the shared
    // command-review roles. They are the sole non-header Box directly under
    // their respective roots.
    if outer.has_css_class("command-suggestion") || outer.has_css_class("block-agent") {
        let mut child = outer.first_child();
        while let Some(widget) = child {
            let next = widget.next_sibling();
            if !widget.has_css_class("block-header") && widget.is::<gtk4::Box>() {
                if outer.has_css_class("command-suggestion") {
                    apply_review_body_density(&widget, compact);
                } else {
                    apply_agent_body_density(&widget, compact);
                }
            }
            child = next;
        }
    }

    fn walk(widget: &gtk4::Widget, compact: bool) {
        if widget.has_css_class("block-header") || widget.has_css_class("command-review-header") {
            if let Some(header) = widget.downcast_ref::<gtk4::Box>() {
                apply_header_density(header, compact);
            }
        }
        if widget.has_css_class("command-review-body") {
            apply_review_body_density(widget, compact);
        } else if widget.has_css_class("agent-msg-body") {
            apply_agent_body_density(widget, compact);
        }

        let mut child = widget.first_child();
        while let Some(current) = child {
            let next = current.next_sibling();
            walk(&current, compact);
            child = next;
        }
    }
    walk(root, compact);
    true
}

/// Keep finished-card widgets, fixed virtualization placeholders and their
/// parallel metadata document on one density in one indexed pass.
pub(crate) fn apply_finished_card_density(
    finished: &[FinishedBlock],
    block_data: &mut VecDeque<BlockData>,
    compact: bool,
) {
    debug_assert_eq!(finished.len(), block_data.len());
    for (card, data) in finished.iter().zip(block_data.iter_mut()) {
        let height = card.set_compact(compact);
        if !card.is_filtered_out() {
            data.estimated_height = height;
        }
    }
}

fn update_context_summary(label: &gtk4::Label, segments: &[(String, String)]) {
    let text: Vec<_> = segments.iter().map(|(text, _)| text.as_str()).collect();
    let details: Vec<_> = segments.iter().map(|(_, detail)| detail.as_str()).collect();
    label.set_text(&text.join(" · "));
    label.update_property(&[gtk4::accessible::Property::Label(&details.join("; "))]);
}

/// GTK queries the X11 pointer synchronously when setting tooltip text,
/// even on an unmapped widget. Supply fixed card hints only on request.
/// With no tooltip property GTK cannot infer the accessible description.
fn install_card_tooltip(
    widget: &impl IsA<gtk4::Widget>,
    text: impl Into<std::borrow::Cow<'static, str>>,
) {
    let widget = widget.as_ref();
    let text = text.into();
    widget.update_property(&[gtk4::accessible::Property::Description(&text)]);
    widget.set_has_tooltip(true);
    widget.connect_query_tooltip(move |widget, _, _, _, tooltip| {
        // A later state change (e.g. folding the output) may give the
        // widget a native tooltip. Let GTK show that newer text instead.
        if widget.tooltip_text().is_some() {
            return false;
        }
        tooltip.set_text(Some(&text));
        true
    });
}

/// Feedback and provenance controls also read the native tooltip property.
/// Keep it current without sending a pointer query for an unchanged value.
fn update_card_tooltip(widget: &impl IsA<gtk4::Widget>, text: Option<&str>) {
    if widget.tooltip_text().as_deref() != text {
        widget.set_tooltip_text(text);
    }
}

fn install_context_tooltip(label: &gtk4::Label, segments: &Rc<RefCell<Vec<(String, String)>>>) {
    // Setting tooltip text after each lookup makes GTK query the X11 pointer,
    // including for unmapped history cards. Read the current details on demand.
    let segments = Rc::downgrade(segments);
    label.set_has_tooltip(true);
    label.connect_query_tooltip(move |_, _, _, _, tooltip| {
        let Some(segments) = segments.upgrade() else {
            return false;
        };
        let segments = segments.borrow();
        let details: Vec<_> = segments.iter().map(|(_, detail)| detail.as_str()).collect();
        tooltip.set_text(Some(&details.join("\n")));
        !details.is_empty()
    });
}

fn chat_context_chip(text: &str, detail: &str) -> gtk4::Label {
    let chip = gtk4::Label::new(Some(text));
    chip.add_css_class("chat-meta-chip");
    chip.set_xalign(0.0);
    chip.set_single_line_mode(true);
    chip.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    chip.set_width_chars(1);
    chip.set_max_width_chars(32);
    chip.set_has_tooltip(true);
    let detail = detail.to_owned();
    chip.connect_query_tooltip(move |_, _, _, _, tooltip| {
        tooltip.set_text(Some(&detail));
        true
    });
    chip
}

impl FinishedBlock {
    fn with_cached_stripped_output<R>(
        full_output: &Rc<RefCell<String>>,
        stripped_output: &Rc<RefCell<Option<String>>>,
        f: impl FnOnce(&str) -> R,
    ) -> R {
        if stripped_output.borrow().is_none() {
            let s = strip_ansi(&full_output.borrow());
            *stripped_output.borrow_mut() = Some(s);
        }
        let guard = stripped_output.borrow();
        f(guard.as_deref().unwrap_or(""))
    }

    /// Returns the ANSI-stripped view of `full_output`, populating the cache on
    /// first call. Caller passes a closure to handle the cached string by ref to
    /// avoid an extra clone — `stripped_output` lives in a `RefCell` so we can't
    /// hand out a `Ref` that outlives the borrow.
    pub(crate) fn with_stripped_output<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        Self::with_cached_stripped_output(&self.full_output, &self.stripped_output, f)
    }

    pub(super) fn from_retained(block: &BlockData, config: &Config, cols: i64) -> Self {
        Self::new_with_pool(
            block.id,
            &block.prompt,
            &block.cmd,
            block.cmd_markup.as_deref(),
            &block.output,
            block.exit_code,
            config,
            block.duration_ms,
            block.end_time_ms,
            block.cwd.as_deref(),
            cols,
            &[],
            block.output.len(),
            None,
            FinishedBlockPrecomputed {
                command_exact: block.command_exact,
                command_truncated: block.command_truncated,
                finished_document: block
                    .finished_document
                    .as_ref()
                    .filter(|document| document.archive.text == block.output)
                    .cloned(),
                ..FinishedBlockPrecomputed::documents(config)
            },
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: u64,
        prompt: &str,
        cmd: &str,
        cmd_ansi: Option<&str>,
        output: &str,
        exit_code: Option<i32>,
        config: &Config,
        duration_ms: Option<u64>,
        end_time_ms: Option<u64>,
        cwd: Option<&str>,
        cols: i64,
    ) -> Self {
        Self::new_with_pool(
            id,
            prompt,
            cmd,
            cmd_ansi,
            output,
            exit_code,
            config,
            duration_ms,
            end_time_ms,
            cwd,
            cols,
            &[],
            output.len(),
            None,
            FinishedBlockPrecomputed::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_pool(
        id: u64,
        prompt: &str,
        cmd: &str,
        cmd_ansi: Option<&str>,
        output: &str,
        exit_code: Option<i32>,
        config: &Config,
        duration_ms: Option<u64>,
        end_time_ms: Option<u64>,
        cwd: Option<&str>,
        cols: i64,
        images: &[gtk4::gdk::Texture],
        plain_output_bytes: usize,
        recycled: Option<gtk4::Box>,
        precomputed: FinishedBlockPrecomputed,
    ) -> Self {
        let is_background = cmd.trim().is_empty();
        let has_output = !output.trim().is_empty();
        let display_cmd = jterm_core::review_input::safe_multiline_display(
            cmd,
            jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
        );
        let cmd_bytes = finished_command_bytes(&display_cmd);
        let image_pixel_bytes = images.iter().fold(0usize, |total, texture| {
            let width = texture.width().max(0) as usize;
            let height = texture.height().max(0) as usize;
            total.saturating_add(width.saturating_mul(height).saturating_mul(4))
        });
        let raw_output_bytes = output.len();

        // A command that repaints in place without the alternate screen (top,
        // watch, multi-line progress) emits one frame per refresh, each behind a
        // cursor-home. Fed verbatim into the scrollback-backed output VTE those
        // frames stack into an ever-growing block. Collapse such streams to their
        // final on-screen frame — a colour-preserving snapshot with CRLF breaks —
        // so the finished block mirrors what the live VTE showed. Ordinary output
        // has no vertical repaint and is fed unchanged.
        //
        // A live command's capture never reaches this branch any more: finalize
        // replays such a stream on a screen of the child's winsize
        // (`render_captured_output`, which keeps an inline TUI's scrollback
        // too) and hands over a frame of plain rows. This remains for callers
        // that pass raw repainting bytes without a geometry.
        let collapsed;
        let repaint_collapsed = output_has_vertical_repaint(output);
        let output = if repaint_collapsed {
            collapsed = collapse_repaint_output(output, cols.max(1) as usize);
            collapsed.as_str()
        } else {
            output
        };
        let estimated_retained_bytes = estimated_completed_block_retained_bytes(
            prompt.len(),
            cmd.len(),
            cmd_ansi.map_or(0, str::len),
            cmd_bytes.len().max(terminal_grid_units_upper_bound(
                &cmd_bytes,
                cols.max(1) as usize,
            )),
            raw_output_bytes,
            output.len(),
            plain_output_bytes.max(terminal_grid_units_upper_bound(
                output.as_bytes(),
                cols.max(1) as usize,
            )),
            cwd.map_or(0, str::len),
            image_pixel_bytes,
        )
        .saturating_add(if images.is_empty() {
            0
        } else {
            super::kitty_graphics::MAX_PENDING_BYTES_PER_BLOCK
        })
        .saturating_add(
            precomputed
                .finished_document
                .as_deref()
                .map_or(0, FinishedDocument::retained_bytes),
        );

        // A collapsed transcript is a DIFFERENT string from the one the caller
        // measured — `collapse_repaint_output` clips every row at `cols` and
        // pops trailing blank rows, neither of which `strip_ansi` does — so the
        // precomputed count is only valid when no collapse happened. Measuring
        // the collapsed frame here is cheap: it is already bounded to `cols`.
        let output_rows = precomputed
            .output_rows
            .filter(|_| !repaint_collapsed)
            .unwrap_or_else(|| output_visual_row_count(output, cols));
        let fallback_viewport_cap = (config.finished_block_viewport_rows as i64).max(3);
        let viewport_cap =
            fitted_output_rows_for_viewport(None, fallback_viewport_cap, output_rows);
        let max_expanded_cap = (config.finished_block_max_expanded_rows as i64)
            .max(fallback_viewport_cap)
            .max(3);
        #[cfg(any(test, forge_legacy_renderer))]
        let current_viewport_cap = Rc::new(Cell::new(viewport_cap));
        let long_output = output_rows > viewport_cap;
        // The row count above is the only walk this constructor needs. The
        // `_for_text` estimator would repeat the same unicode-width pass over a
        // transcript that can be megabytes, right at the moment the prompt is
        // waiting to come back. Reuse the count, mapping it onto that
        // estimator's own convention: output that trims to nothing contributes
        // zero rows, anything else contributes at least one. Getting that
        // mapping wrong gives a background card a phantom row and makes a card
        // sitting on the virtualization boundary alternate heights.
        let estimator_output_rows = if output.trim().is_empty() {
            0
        } else {
            output_rows.max(1)
        };
        let virtualized_height = Rc::new(Cell::new(estimated_finished_block_height_for_rows(
            config,
            &display_cmd,
            estimator_output_rows,
            cols,
        )));
        let virtualized = Rc::new(Cell::new(false));
        let compact = Rc::new(Cell::new(config.block_compact));
        #[cfg(any(test, forge_legacy_renderer))]
        let capture_rows = output_rows
            .max(config.truncation_threshold_lines as i64)
            .max(4096);

        let outer = if let Some(reused) = recycled {
            while let Some(child) = reused.first_child() {
                reused.remove(&child);
            }
            // Filtering and alt-screen hand-off hide the outer shell itself.
            // The new card's `filtered_out` model starts false, so a matching
            // pane filter deliberately no-ops when it applies false below; make
            // the recycled GTK property agree with that fresh model first.
            reused.set_visible(true);
            reused.remove_css_class("block-hovered");
            reused.remove_css_class("block-selected");
            reused.remove_css_class("block-selection-active");
            reused.remove_css_class("block-bookmarked");
            // Every outcome stripe class, from the same list the outcome
            // itself picks from: a pooled card that kept a stale stripe would
            // wear two, and CSS would resolve that by source order rather than
            // by what this card actually did.
            for stripe in BlockOutcome::STRIPE_CSS_CLASSES {
                reused.remove_css_class(stripe);
            }
            reused.remove_css_class("block-compact");
            reused.remove_css_class("chat-pair");
            reused.remove_css_class("developer-command-card");
            reused
        } else {
            let b = gtk4::Box::new(Orientation::Vertical, 0);
            b.add_css_class("block-finished");
            b
        };
        // Pooled cards must not retain expansion flags from an earlier use.
        // The output VTE owns the explicit height; the card itself never absorbs
        // spare vertical space from the document box.
        outer.set_hexpand(true);
        outer.set_vexpand(false);
        // A pooled card may have been virtualized with a fixed placeholder
        // height. New block state starts non-virtualized, so reset that GTK
        // request explicitly instead of inheriting the previous card's geometry.
        outer.set_height_request(-1);
        apply_card_density(&outer, config.block_compact);

        let content = gtk4::Box::new(Orientation::Vertical, 0);
        content.set_hexpand(true);
        content.set_vexpand(false);
        outer.append(&content);

        let outcome = BlockOutcome::classify(Some(cmd), exit_code);
        // Status stripe: green on success, red on failure, cyan for idle output,
        // amber when the shell never told us how the command ended.
        outer.add_css_class(outcome.stripe_css_class());

        // Add hover highlighting to show block is interactive (and reveal the
        // quick-action buttons). The action box is created below; it's wired into
        // these handlers after construction.
        let hover_ctrl = gtk4::EventControllerMotion::new();

        // ── Header row ──────────────────────────────────────────────────────
        let header_row = gtk4::Box::new(Orientation::Horizontal, 6);
        header_row.add_css_class("block-header");
        apply_header_density(&header_row, config.block_compact);

        // Bookmark marker, hidden until the block is bookmarked. Use a normal
        // Unicode glyph so the default UI does not depend on a Nerd Font.
        let bookmark_star = gtk4::Label::new(Some("★"));
        bookmark_star.add_css_class("block-bookmark-star");
        bookmark_star.set_halign(gtk4::Align::Start);
        bookmark_star.set_visible(false);
        bookmark_star.update_property(&[gtk4::accessible::Property::Label("Bookmarked block")]);
        header_row.append(&bookmark_star);

        // Status icon: success, failure, unknown, or asynchronous/background output.
        let status_icon = gtk4::Label::new(Some(outcome.status_glyph()));
        status_icon.add_css_class(outcome.status_css_class());
        status_icon.update_property(&[gtk4::accessible::Property::Label(
            outcome.accessible_label(),
        )]);
        if outcome == BlockOutcome::Unknown {
            install_card_tooltip(&status_icon, UNKNOWN_EXIT_TOOLTIP);
        }
        status_icon.set_halign(gtk4::Align::Start);
        header_row.append(&status_icon);
        if is_background {
            let chip = gtk4::Label::new(Some("Background output"));
            chip.add_css_class("block-background-chip");
            chip.set_halign(gtk4::Align::Start);
            header_row.append(&chip);
        }

        // Completion provenance must be visible without hunting for a card-level
        // tooltip, which header children can shadow. The full explanation stays
        // on this dedicated, accessible chip.
        let lifecycle_chip = gtk4::Label::new(None);
        lifecycle_chip.add_css_class("block-lifecycle-chip");
        lifecycle_chip.set_halign(gtk4::Align::Start);
        lifecycle_chip.set_max_width_chars(14);
        lifecycle_chip.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        lifecycle_chip.set_visible(false);
        header_row.append(&lifecycle_chip);

        let command_source_notice = gtk4::Label::new(None);
        command_source_notice.add_css_class("block-output-notice");
        command_source_notice.set_halign(gtk4::Align::Start);
        command_source_notice.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        command_source_notice.set_width_chars(1);
        command_source_notice.set_max_width_chars(24);
        command_source_notice.set_visible(false);
        header_row.append(&command_source_notice);

        // Lost output is stated, not hidden: a long session whose capture
        // outgrew its bounds would otherwise start partway through with
        // nothing saying so. A header note rather than a row above the output,
        // so the card's measured and estimated heights stay the same.
        let output_notice = gtk4::Label::new(None);
        output_notice.add_css_class("block-output-notice");
        output_notice.set_halign(gtk4::Align::Start);
        output_notice.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        output_notice.set_visible(false);
        header_row.append(&output_notice);

        // A single flexible context summary yields width as a unit. Separate
        // cwd/git/time/duration chips each imposed a minimum plus spacing, which
        // could push More and collapse out of a narrow split.
        let mut context_parts = Vec::new();
        let mut context_details = Vec::new();
        if let Some(cwd_path) = cwd {
            let shortened =
                jterm_core::review_input::safe_inline_display(&shorten_path(cwd_path), 512);
            context_parts.push(format!("cwd · {shortened}"));
            context_details.push(format!(
                "Directory: {}",
                jterm_core::review_input::safe_inline_display(cwd_path, 4096)
            ));
        }

        // Selected blocks behave like a lightweight navigation mode. Keep the
        // available keyboard actions visible instead of making users memorize
        // them.
        //
        // Placed BEFORE the spacer on purpose: appearing here eats the
        // spacer's slack, while appearing after it would push the whole
        // timestamp/duration/exit column sideways every time the selection
        // moved.
        let selection_hint = gtk4::Label::new(None);
        selection_hint.add_css_class("block-selection-hint");
        selection_hint.set_visible(false);
        selection_hint.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        // `max_width_chars` caps the label's NATURAL width, so a value below
        // the hint's own length ellipsizes it in every pane, not just narrow
        // ones — the old 38 hid "Esc cancel" permanently. Ask for the whole
        // hint and let ellipsize handle genuinely narrow splits.
        // Multi-selection adds a short count ("12 selected") to this run.
        // Keep Escape first so a narrow split preserves the exit affordance
        // when Pango ellipsizes the trailing actions.
        selection_hint.set_width_chars(SELECTION_HINT_MIN_CHARS);
        selection_hint.set_max_width_chars(52);
        selection_hint.set_accessible_role(gtk4::AccessibleRole::Status);
        header_row.append(&selection_hint);

        if let Some(et_ms) = end_time_ms {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(et_ms);
            let (label, tooltip) =
                format_block_timestamp(et_ms, now_ms, chrono_local_offset_secs());
            context_parts.push(label);
            context_details.push(tooltip);
        }
        if let Some(dur_ms) = duration_ms {
            let duration = format_block_duration(dur_ms);
            context_parts.push(duration.clone());
            context_details.push(format!("Duration: {duration}"));
        }
        let context_segments = Rc::new(RefCell::new(
            context_parts
                .into_iter()
                .zip(context_details)
                .collect::<Vec<_>>(),
        ));
        let context_label = gtk4::Label::new(None);
        context_label.add_css_class("block-header-label");
        context_label.add_css_class("block-context-summary");
        context_label.set_hexpand(true);
        context_label.set_xalign(0.0);
        context_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        context_label.set_width_chars(1);
        context_label.set_max_width_chars(48);
        update_context_summary(&context_label, &context_segments.borrow());
        install_context_tooltip(&context_label, &context_segments);
        let review_button = gtk4::Button::new();
        review_button.set_child(Some(&context_label));
        review_button.set_hexpand(true);
        review_button.add_css_class("flat");
        review_button.add_css_class("block-review-button");
        review_button.set_focus_on_click(true);
        // The production group belongs to the outer card and is mounted after
        // construction, including on restored/pooled cards. Resolve it there.
        let review_card = outer.downgrade();
        review_button.connect_clicked(move |_| {
            if let Some(card) = review_card.upgrade() {
                let _ = card.activate_action("block.review", None);
            }
        });
        install_card_tooltip(
            &review_button,
            "Review full command, working directory and capture details",
        );
        review_button.update_property(&[gtk4::accessible::Property::Label("Review block details")]);
        header_row.append(&review_button);

        // Exit code badge. A successful command shows none; an unknown status
        // gets its own badge rather than silently looking like a success.
        match outcome {
            BlockOutcome::Failure(code) => {
                let badge = match signal_name_for_exit(code) {
                    Some(sig) => {
                        let badge = gtk4::Label::new(Some(&format!("exit:{code} {sig}")));
                        install_card_tooltip(&badge, failure_badge_tooltip(code, sig));
                        badge
                    }
                    None => gtk4::Label::new(Some(&format!("exit:{code}"))),
                };
                badge.add_css_class("block-exit-bad");
                badge.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                badge.set_max_width_chars(HEADER_META_MAX_CHARS);
                header_row.append(&badge);
            }
            BlockOutcome::Interrupted(code) => {
                let (text, tooltip) = BlockOutcome::interrupted_badge(code);
                let badge = gtk4::Label::new(Some(&text));
                install_card_tooltip(&badge, tooltip);
                badge.add_css_class("block-exit-interrupted");
                badge.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                badge.set_max_width_chars(HEADER_META_MAX_CHARS);
                header_row.append(&badge);
            }
            BlockOutcome::Unknown => {
                let badge = gtk4::Label::new(Some("exit:?"));
                install_card_tooltip(&badge, UNKNOWN_EXIT_TOOLTIP);
                badge.add_css_class("block-exit-unknown");
                badge.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                badge.set_max_width_chars(HEADER_META_MAX_CHARS);
                header_row.append(&badge);
            }
            BlockOutcome::Success | BlockOutcome::Background => {}
        }

        // Quick-action buttons, revealed on hover. The strip stays ALLOCATED at
        // all times and only fades: hiding it let the header's hexpanding
        // spacer grow, which slid the timestamp/duration/exit column sideways
        // by the strip's whole width every time the pointer crossed a card —
        // the metadata shimmered under the mouse in a way that made a long
        // history hard to read. Insensitive while faded, so an invisible
        // button can take neither a click nor Tab focus.
        let action_box = gtk4::Box::new(Orientation::Horizontal, 2);
        reveal_block_actions(&action_box, false);
        // Small gap between the meta badges (timestamp/duration/exit) on the
        // right and the action button group, so they read as separate units
        // rather than one undifferentiated cluster.
        action_box.set_margin_start(6);
        let copy_cmd_btn = gtk4::Button::from_icon_name("edit-copy-symbolic");
        let copy_output_btn = gtk4::Button::from_icon_name("text-x-generic-symbolic");
        copy_output_btn.set_tooltip_text(Some("Copy output"));
        copy_output_btn.update_property(&[gtk4::accessible::Property::Label("Copy output")]);
        let rerun_btn = gtk4::Button::from_icon_name("insert-text-symbolic");
        copy_cmd_btn.set_visible(!is_background);
        rerun_btn.set_visible(!is_background);
        let filter_btn = gtk4::Button::from_icon_name("edit-find-symbolic");
        install_card_tooltip(&filter_btn, "Filter output");
        filter_btn.update_property(&[gtk4::accessible::Property::Label("Filter output")]);
        let jump_bottom_btn = gtk4::Button::from_icon_name("go-bottom-symbolic");
        install_card_tooltip(&jump_bottom_btn, "Jump to bottom of this block");
        jump_bottom_btn.update_property(&[gtk4::accessible::Property::Label(
            "Jump to bottom of this block",
        )]);
        jump_bottom_btn.set_visible(long_output);
        // Expand button: kept for the capped-height path. Full-height finished
        // blocks hide it because their viewport already contains every row.
        let expand_btn = gtk4::Button::from_icon_name("view-fullscreen-symbolic");
        for btn in [
            &copy_cmd_btn,
            &copy_output_btn,
            &rerun_btn,
            &filter_btn,
            &jump_bottom_btn,
            &expand_btn,
        ] {
            btn.add_css_class("block-action-btn");
            btn.add_css_class("flat");
            // A click on Copy output while an agent runs must leave focus on
            // the live surface; the button stays Tab-reachable.
            btn.set_focus_on_click(false);
            action_box.append(btn);
        }
        // Secondary actions remain owned by the card, but no longer consume
        // scarce header width. The permanent More menu exposes the same actions
        // as right click, including on touch and keyboard-only sessions.
        for secondary in [&copy_cmd_btn, &filter_btn, &jump_bottom_btn, &expand_btn] {
            secondary.set_child_visible(false);
        }
        header_row.append(&action_box);
        let more_btn = gtk4::Button::from_icon_name("view-more-symbolic");
        more_btn.add_css_class("block-action-btn");
        more_btn.add_css_class("block-more-btn");
        more_btn.add_css_class("flat");
        install_card_tooltip(&more_btn, "Block actions");
        more_btn.update_property(&[gtk4::accessible::Property::Label("Block actions")]);
        more_btn.set_focus_on_click(false);
        // No action owner until the backend binds this exact card.
        more_btn.set_sensitive(false);
        header_row.append(&more_btn);

        let focus = gtk4::EventControllerFocus::new();
        let actions = action_box.downgrade();
        focus.connect_enter(move |_| {
            if let Some(actions) = actions.upgrade() {
                actions.add_css_class("block-actions-focused");
                reveal_block_actions(&actions, true);
            }
        });
        let actions = action_box.downgrade();
        let card = outer.downgrade();
        focus.connect_leave(move |_| {
            if let (Some(actions), Some(card)) = (actions.upgrade(), card.upgrade()) {
                actions.remove_css_class("block-actions-focused");
                reveal_block_actions(
                    &actions,
                    card.has_css_class("block-hovered")
                        || card.has_css_class("block-selection-active"),
                );
            }
        });
        action_box.add_controller(focus);

        let outer_for_enter = outer.downgrade();
        let action_box_for_enter = action_box.downgrade();
        hover_ctrl.connect_enter(move |_, _, _| {
            let (Some(outer_for_enter), Some(action_box_for_enter)) =
                (outer_for_enter.upgrade(), action_box_for_enter.upgrade())
            else {
                return;
            };
            outer_for_enter.add_css_class("block-hovered");
            reveal_block_actions(&action_box_for_enter, true);
        });
        let outer_for_leave = outer.downgrade();
        let action_box_for_leave = action_box.downgrade();
        hover_ctrl.connect_leave(move |_| {
            let (Some(outer_for_leave), Some(action_box_for_leave)) =
                (outer_for_leave.upgrade(), action_box_for_leave.upgrade())
            else {
                return;
            };
            outer_for_leave.remove_css_class("block-hovered");
            // Only the active edge of a multi-selection owns persistent actions.
            if !outer_for_leave.has_css_class("block-selection-active") {
                reveal_block_actions(&action_box_for_leave, false);
            }
        });
        outer.add_controller(hover_ctrl);

        // Collapse toggle button
        let collapse_btn = gtk4::Button::from_icon_name("pan-down-symbolic");
        collapse_btn.add_css_class("block-collapse-btn");
        collapse_btn.add_css_class("flat");
        collapse_btn.update_property(&[gtk4::accessible::Property::Label("Hide output")]);
        // Like the action buttons: a click while an agent waits for Enter
        // must not leave the chevron holding the next Enter/Space.
        collapse_btn.set_focus_on_click(false);
        header_row.append(&collapse_btn);

        content.append(&header_row);

        // A separate, compact shelf keeps range review discoverable without
        // competing with metadata or making a narrow header wider.
        let review_selection = gtk4::Button::with_label("Review selection");
        review_selection.add_css_class("flat");
        review_selection.add_css_class("block-review-selection");
        review_selection.set_halign(gtk4::Align::Start);
        review_selection.set_margin_start(8);
        let review_card = outer.downgrade();
        review_selection.connect_clicked(move |_| {
            if let Some(card) = review_card.upgrade() {
                let _ = card.activate_action("block.review", None);
            }
        });
        install_card_tooltip(
            &review_selection,
            "Review selected blocks in terminal order; copy only, nothing runs",
        );
        review_selection.set_visible(false);
        content.append(&review_selection);

        // ── VTE-rendered command + output ─────────────────────────────────
        // Command VTE: full-height read-only renderer for the executed command.
        #[cfg(any(test, forge_legacy_renderer))]
        let cmd_rows = cmd_bytes.iter().filter(|&&b| b == b'\n').count() as i64 + 1;
        #[cfg(forge_shared_terminal)]
        let command_document = if !is_background && (precomputed.document_command || !cfg!(test)) {
            let font = crate::font::terminal_font_description(&config.font_desc, config);
            let foreground = config.foreground;
            let archive = cmd_ansi.and_then(|capture| {
                jterm_core::screen_replay::project_bounded_command_archive(capture, &display_cmd)
            });
            let command = match archive {
                Some(archive) => jterm_gtk_view::FinishedTextView::archived_command(
                    &display_cmd,
                    &archive,
                    font.clone(),
                    config.default_font_scale,
                    foreground,
                    &config.palette,
                ),
                None => jterm_gtk_view::FinishedTextView::command(
                    &display_cmd,
                    &cmd_bytes,
                    font.clone(),
                    config.default_font_scale,
                    foreground,
                    &config.palette,
                ),
            };
            let command = command.unwrap_or_else(|| {
                jterm_gtk_view::FinishedTextView::plain_command(
                    &display_cmd,
                    font,
                    config.default_font_scale,
                    foreground,
                    &config.palette,
                )
            });
            command.set_terminal_background(config.background);
            command.install_links(crate::ui::shared_terminal::SharedTerminal::document_links());
            Some(command)
        } else {
            None
        };
        #[cfg(all(forge_shared_terminal, any(test, forge_legacy_renderer)))]
        let uses_command_vte = !is_background && command_document.is_none();
        #[cfg(not(forge_shared_terminal))]
        let uses_command_vte = !is_background;
        #[cfg(any(test, forge_legacy_renderer))]
        let command_vte = uses_command_vte.then(|| {
            create_finished_terminal(config, cols, cmd_rows.max(1), cmd_rows.max(1), false)
        });
        #[cfg(any(test, forge_legacy_renderer))]
        let command_render_cols = Rc::new(Cell::new(0_i64));
        // Map and refit measure the same bounded text before highlighting.
        #[cfg(any(test, forge_legacy_renderer))]
        let display_cmd = Rc::new(display_cmd);
        // Defer feeds until the widget is realized so VTE uses the requested
        // grid. Mapping can still precede GTK's first pixel allocation.
        // One-shot: re-mapping during scroll must not re-feed.
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(command_vte) = &command_vte {
            let cmd_bytes_for_map = cmd_bytes.clone();
            let cmd_for_map = display_cmd.clone();
            let cols_for_map = cols.max(1);
            let cmd_rows_for_map = cmd_rows.max(1);
            let command_render_cols = command_render_cols.clone();
            let fed = Cell::new(false);
            command_vte.connect_map(move |w| {
                if fed.get() {
                    return;
                }
                fed.set(true);
                // Keep Chat's text-sized grid until there is a real width.
                // Falling back to the whole pane forces a second feed on refit.
                let chat = w.has_css_class("chat-command-terminal");
                let eff_cols = if chat && w.width() == 0 {
                    w.column_count().clamp(1, cols_for_map)
                } else {
                    effective_render_cols(w, cols_for_map)
                }
                .min(MAX_FINISHED_VTE_COLUMNS);
                command_render_cols.set(eff_cols);
                let requested_cmd_rows = if chat || eff_cols < cols_for_map {
                    plain_visual_row_count(&cmd_for_map, eff_cols).max(cmd_rows_for_map)
                } else {
                    cmd_rows_for_map
                };
                let (eff_cols, cmd_rows_for_map, scrollback) =
                    bounded_finished_vte_geometry(eff_cols, requested_cmd_rows, 64);
                w.set_size(eff_cols, cmd_rows_for_map);
                // Keep a recovery ring while the first native allocation
                // settles; the tail-gated fit retires it after the full feed.
                w.set_scrollback_lines(scrollback);
                // This command VTE is fresh and fed exactly once on map.
                // Erasing even its empty screen can advance VTE's absolute
                // cursor row, leaving blank space under a one-line command.
                // Later refits still need the ordered in-stream clear.
                if chat {
                    w.feed(&cmd_bytes_for_map);
                } else {
                    w.feed(&finished_snapshot_stream(&String::from_utf8_lossy(
                        &cmd_bytes_for_map,
                    )));
                }
                hide_chat_snapshot_cursor(w);
                let tail = snapshot_settle_tail(&String::from_utf8_lossy(&cmd_bytes_for_map));
                settle_finished_terminal_after_feed(w, tail.as_deref());
                let ch = w.char_height() as i32;
                if ch > 0 {
                    w.set_height_request(finished_vte_height_px(cmd_rows_for_map, ch));
                }
            });
        }

        // Output taller than the pane keeps a bounded viewport and scrolls
        // inside its own card; wheel events forward to the outer history only
        // once the inner buffer reaches an edge.
        let full_output: Rc<RefCell<String>> = Rc::new(RefCell::new(output.to_string()));
        let displayed_output: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        #[cfg(forge_shared_terminal)]
        let (output_archive, output_projection_clipped, output_projection_notice) = if !cfg!(test)
            || (precomputed.document_output && (precomputed.document_command || is_background))
        {
            match precomputed.finished_document.clone() {
                Some(document) => {
                    let notice = document.projection_notice();
                    (Some(document), false, notice)
                }
                None => {
                    let projection = precomputed
                        .display_projection
                        .filter(|_| !repaint_collapsed)
                        .unwrap_or_else(|| {
                            FinishedDocument::project_for_display(
                                output,
                                finished_output_display_size(cols),
                            )
                        });
                    let notice = projection.notice();
                    (
                        Some(Arc::new(projection.document)),
                        projection.clipped,
                        notice,
                    )
                }
            }
        } else {
            (None, false, None)
        };
        #[cfg(forge_shared_terminal)]
        let stripped_output = output_archive
            .as_ref()
            .filter(|_| !output_projection_clipped)
            .map(|document| document.archive.text.clone());
        #[cfg(not(forge_shared_terminal))]
        let stripped_output = None;
        #[cfg(forge_shared_terminal)]
        let has_copyable_output = output_archive.as_ref().map_or(has_output, |document| {
            (output_projection_clipped && has_output) || !document.archive.text.trim().is_empty()
        });
        #[cfg(not(forge_shared_terminal))]
        let has_copyable_output = has_output;
        #[cfg(forge_shared_terminal)]
        let has_output = has_copyable_output || output_projection_notice.is_some();
        #[cfg(forge_shared_terminal)]
        let output_document = output_archive.as_deref().map(|document| {
            let output = jterm_gtk_view::FinishedTextView::output(
                &document.archive,
                crate::font::terminal_font_description(&config.font_desc, config),
                config.default_font_scale,
                config.foreground,
                &config.palette,
            );
            if is_background {
                output
                    .widget()
                    .update_property(&[gtk4::accessible::Property::Label("Background output")]);
            }
            output.set_terminal_background(config.background);
            output.install_links(crate::ui::shared_terminal::SharedTerminal::document_links());
            let output = jterm_gtk_view::FinishedOutputView::new(
                output,
                fallback_viewport_cap,
                max_expanded_cap,
            );
            output.set_projection_notice(output_projection_notice);
            output
        });
        #[cfg(all(forge_shared_terminal, any(test, forge_legacy_renderer)))]
        let uses_output_vte = output_document.is_none();
        #[cfg(not(any(test, forge_legacy_renderer)))]
        let uses_output_vte = false;
        #[cfg(not(forge_shared_terminal))]
        let uses_output_vte = true;
        #[cfg(any(test, forge_legacy_renderer))]
        let output_vte = uses_output_vte.then(|| {
            let output_vte =
                create_finished_terminal(config, cols, output_rows, viewport_cap, false);
            let (_, initial_visible_rows, _) =
                bounded_finished_vte_geometry(cols, output_rows.min(viewport_cap).max(1), 0);
            output_vte.set_height_request(finished_vte_height_px(
                initial_visible_rows,
                estimated_cell_height_px(config),
            ));
            output_vte
        });
        // Tracks whether the user has toggled this block to its complete height.
        // The default cap is recomputed whenever virtualization remaps the card.
        #[cfg(any(test, forge_legacy_renderer))]
        let expanded: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        // Identity of the snapshot most recently fed into the output VTE.
        // Virtualization
        // only hides a card's content — the VTE keeps its buffer while
        // unmapped — so a remap whose geometry is unchanged must not re-feed:
        // every feed re-requests the estimated height and re-runs the async
        // settle pass, and that transient height flip moves the outer
        // document, re-clamps the scroll, and re-toggles boundary cards —
        // the self-sustaining flicker loop on narrow panes. Cols start at 0
        // (below any real value) so the first map always renders.
        let render_stamp = Rc::new(RenderStampState::new(NEUTRAL_RENDER_STAMP));
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let render_stamp = Rc::downgrade(&render_stamp);
            output_vte.connect_contents_changed(move |_| {
                if let Some(render_stamp) = render_stamp.upgrade() {
                    // Finished outputs have no PTY. Supported VTE versions drain
                    // queued app-fed bytes before emitting this signal.
                    render_stamp.acknowledge_contents_changed();
                }
            });
        }
        let pending_font_scale: Rc<Cell<Option<f64>>> = Rc::new(Cell::new(None));
        {
            // Virtualization hides `content`, so its map is exactly the moment a
            // card comes back into the viewport. GTK maps a parent before its
            // children, so the scale is in place before the output VTE's own
            // map handler measures `char_height` and sizes the card.
            let pending = pending_font_scale.clone();
            #[cfg(forge_shared_terminal)]
            let command_document_for_font = command_document.clone();
            #[cfg(forge_shared_terminal)]
            let output_document_for_font = output_document.clone();
            #[cfg(any(test, forge_legacy_renderer))]
            let command_vte_for_font = command_vte.as_ref().map(ObjectExt::downgrade);
            #[cfg(any(test, forge_legacy_renderer))]
            let output_vte_for_font = output_vte.as_ref().map(ObjectExt::downgrade);
            content.connect_map(move |_| {
                let Some(scale) = pending.take() else {
                    return;
                };
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(vte) = command_vte_for_font
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                {
                    vte.set_font_scale(scale);
                }
                #[cfg(forge_shared_terminal)]
                if let Some(command) = &command_document_for_font {
                    command.set_font_scale(scale);
                }
                #[cfg(forge_shared_terminal)]
                if let Some(output) = &output_document_for_font {
                    output.set_font_scale(scale);
                }
                #[cfg(any(test, forge_legacy_renderer))]
                if let Some(vte) = output_vte_for_font
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                {
                    vte.set_font_scale(scale);
                }
            });
        }
        // Bumped whenever `displayed_output` is replaced (per-block filter), so
        // a stale stamp can never suppress rendering fresh text.
        let displayed_generation: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        // Construction already scanned the initial transcript. Seed the cache
        // so first map at the recorded width, and later same-width remaps, can
        // reuse those wrapped rows.
        let visual_rows_cache = Rc::new(Cell::new(Some(OutputVisualRowsCacheEntry {
            effective_cols: cols.max(1),
            displayed_generation: 0,
            rows: output_rows,
        })));
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let cols_for_map = cols.max(1);
            let fallback_cap_for_map = viewport_cap;
            let current_cap_for_map = current_viewport_cap.clone();
            let full_for_map = full_output.clone();
            let displayed_for_map = displayed_output.clone();
            let expanded_for_map = expanded.clone();
            let expand_btn_for_map = expand_btn.downgrade();
            let jump_btn_for_map = jump_bottom_btn.downgrade();
            let stamp_for_map = render_stamp.clone();
            let generation_for_map = displayed_generation.clone();
            let visual_rows_cache_for_map = visual_rows_cache.clone();
            let max_expanded_cap_for_map = max_expanded_cap;
            output_vte.connect_map(move |w| {
                let (Some(expand_btn_for_map), Some(jump_btn_for_map)) =
                    (expand_btn_for_map.upgrade(), jump_btn_for_map.upgrade())
                else {
                    return;
                };
                let full = full_for_map.borrow();
                let displayed = displayed_for_map.borrow();
                let text = resolved_finished_output(full.as_str(), &displayed);
                let eff_cols = effective_render_cols(w, cols_for_map);
                let rows = cached_output_visual_row_count(
                    &visual_rows_cache_for_map,
                    text,
                    eff_cols,
                    generation_for_map.get(),
                );
                let fitted_cap = fitted_output_rows_for_widget(w, fallback_cap_for_map, rows);
                current_cap_for_map.set(fitted_cap);
                let manually_expanded = expanded_for_map.get();
                let cap = finished_output_cap(
                    rows,
                    fitted_cap,
                    manually_expanded,
                    max_expanded_cap_for_map,
                );
                let stamp = output_render_stamp(eff_cols, rows, cap, generation_for_map.get());
                let previous_stamp = stamp_for_map.replace(stamp);
                #[cfg(test)]
                super::alt_screen::trace_find_render(
                    &format!("output-map stamp={previous_stamp:?} -> {stamp:?}"),
                    w,
                );
                if previous_stamp == stamp {
                    return;
                }
                let (_, visible_rows, _) =
                    bounded_finished_vte_geometry(eff_cols, rows.min(cap).max(1), 0);
                let fit_to_content = output_fits_viewport(rows, cap);
                let can_expand = rows > fitted_cap;
                expand_btn_for_map.set_visible(can_expand);
                jump_btn_for_map.set_visible(can_expand);
                render_bytes_into_finished_vte(
                    w,
                    text,
                    eff_cols,
                    rows,
                    cap,
                    capture_rows,
                    fit_to_content,
                    &stamp_for_map,
                );
                // Capped snapshots keep grid and pixel request identical.
                // Full-document snapshots let the post-feed VTE measurement
                // set both values, including shrinking an overestimate.
                if !fit_to_content {
                    let ch = w.char_height() as i32;
                    if ch > 0 {
                        w.set_height_request(finished_vte_height_px(visible_rows, ch));
                    }
                }
            });
        }

        // Geometry is finalized on map, so install the handler for every
        // block and let the map callback decide whether expansion is useful.
        // Document-backed cards never expose this legacy viewport control.
        if uses_output_vte {
            expand_btn.set_tooltip_text(Some("Expand block"));
            expand_btn.update_property(&[gtk4::accessible::Property::Label("Expand block")]);
        }
        expand_btn.set_visible(uses_output_vte && long_output);
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let expand_for_btn = expanded.clone();
            let output_vte_for_btn = output_vte.downgrade();
            let full_for_btn = full_output.clone();
            let displayed_for_btn = displayed_output.clone();
            let current_cap_for_btn = current_viewport_cap.clone();
            let cols_for_btn = cols.max(1);
            let stamp_for_btn = render_stamp.clone();
            let generation_for_btn = displayed_generation.clone();
            let visual_rows_cache_for_btn = visual_rows_cache.clone();
            let max_expanded_cap_for_btn = max_expanded_cap;
            expand_btn.connect_clicked(move |btn| {
                let Some(output_vte_for_btn) = output_vte_for_btn.upgrade() else {
                    return;
                };
                let now_expanded = !expand_for_btn.get();
                expand_for_btn.set(now_expanded);
                let full = full_for_btn.borrow();
                let displayed = displayed_for_btn.borrow();
                let text = resolved_finished_output(full.as_str(), &displayed);
                let eff_cols = effective_render_cols(&output_vte_for_btn, cols_for_btn);
                let rows = cached_output_visual_row_count(
                    &visual_rows_cache_for_btn,
                    text,
                    eff_cols,
                    generation_for_btn.get(),
                );
                let fitted_cap = fitted_output_rows_for_widget(
                    &output_vte_for_btn,
                    current_cap_for_btn.get(),
                    rows,
                );
                current_cap_for_btn.set(fitted_cap);
                let cap =
                    finished_output_cap(rows, fitted_cap, now_expanded, max_expanded_cap_for_btn);
                stamp_for_btn.set(output_render_stamp(
                    eff_cols,
                    rows,
                    cap,
                    generation_for_btn.get(),
                ));
                let (_, visible_rows, _) =
                    bounded_finished_vte_geometry(eff_cols, rows.min(cap).max(1), 0);
                let fit_to_content = output_fits_viewport(rows, cap);
                render_bytes_into_finished_vte(
                    &output_vte_for_btn,
                    text,
                    eff_cols,
                    rows,
                    cap,
                    capture_rows,
                    fit_to_content,
                    &stamp_for_btn,
                );
                if !fit_to_content {
                    let ch = output_vte_for_btn.char_height() as i32;
                    if ch > 0 {
                        output_vte_for_btn
                            .set_height_request(finished_vte_height_px(visible_rows, ch));
                    }
                }
                btn.set_icon_name(if now_expanded {
                    "view-restore-symbolic"
                } else {
                    "view-fullscreen-symbolic"
                });
                btn.set_tooltip_text(Some(if now_expanded {
                    "Collapse to viewport height"
                } else {
                    "Expand block"
                }));
                btn.update_property(&[gtk4::accessible::Property::Label(if now_expanded {
                    "Collapse to viewport height"
                } else {
                    "Expand block"
                })]);
            });
        }

        // `connect_map` fits a block only as it re-enters the viewport, so a
        // window or split resize would leave every card that never unmapped
        // sized to the old geometry — a shrunk pane keeps oversized blocks, a
        // grown one keeps needlessly short ones. This re-runs the same fit for
        // cards that are already on screen. It reports the card's new height so
        // the caller can keep virtualization metadata in step, and `None` when
        // the pane's geometry left this block's cap unchanged.
        #[cfg(any(test, forge_legacy_renderer))]
        let refit_output: Rc<dyn Fn() -> Option<i32>> = {
            #[cfg(any(test, forge_legacy_renderer))]
            let output_vte = output_vte.as_ref().map(ObjectExt::downgrade);
            let command_vte = command_vte.as_ref().map(ObjectExt::downgrade);
            let command_bytes = cmd_bytes.clone();
            let command_render_cols = command_render_cols.clone();
            let full_for_refit = full_output.clone();
            let displayed_for_refit = displayed_output.clone();
            let current_cap_for_refit = current_viewport_cap.clone();
            let expanded_for_refit = expanded.clone();
            let expand_btn_for_refit = expand_btn.downgrade();
            let jump_btn_for_refit = jump_bottom_btn.downgrade();
            let cols_for_refit = cols.max(1);
            let cmd_for_refit = display_cmd;
            let stamp_for_refit = render_stamp.clone();
            let generation_for_refit = displayed_generation.clone();
            let visual_rows_cache_for_refit = visual_rows_cache.clone();
            let compact_for_refit = compact.clone();
            let max_expanded_cap_for_refit = max_expanded_cap;
            let developer = matches!(config.terminal_mode, crate::config::TerminalMode::Block);
            Rc::new(move || {
                let (Some(output_vte), Some(expand_btn), Some(jump_btn)) = (
                    output_vte.as_ref().and_then(glib::WeakRef::upgrade),
                    expand_btn_for_refit.upgrade(),
                    jump_btn_for_refit.upgrade(),
                ) else {
                    return None;
                };
                // Virtualized cards are unmapped; their `connect_map` handler
                // fits them against the current pane when they come back.
                if !output_vte.is_mapped() {
                    return None;
                }
                // Chat gives commands their own width. Resize that snapshot
                // using its actual columns, independently of the wide output.
                let chat_command = command_vte
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                    .filter(|vte| vte.has_css_class("chat-command-terminal") && vte.is_mapped());
                let command_cols = chat_command.as_ref().map(|vte| {
                    effective_render_cols(vte, cols_for_refit.min(MAX_FINISHED_VTE_COLUMNS))
                });
                let command_changed =
                    command_cols.is_some_and(|cols| command_render_cols.get() != cols);
                if let (Some(vte), Some(cols)) = (&chat_command, command_cols) {
                    let rows = plain_visual_row_count(&cmd_for_refit, cols).max(cmd_rows);
                    let (cols, rows, scrollback) = bounded_finished_vte_geometry(cols, rows, 64);
                    if command_changed {
                        command_render_cols.set(cols);
                        vte.reset(true, true);
                        vte.set_size(cols, rows);
                        vte.set_scrollback_lines(scrollback);
                        vte.feed(&finished_snapshot_stream(&String::from_utf8_lossy(
                            &command_bytes,
                        )));
                        hide_chat_snapshot_cursor(vte);
                        let tail = snapshot_settle_tail(&String::from_utf8_lossy(&command_bytes));
                        settle_finished_terminal_after_feed(vte, tail.as_deref());
                    }
                    vte.set_height_request(finished_vte_height_px(rows, vte.char_height() as i32));
                }
                let full = full_for_refit.borrow();
                let displayed = displayed_for_refit.borrow();
                let text = resolved_finished_output(full.as_str(), &displayed);
                let eff_cols = effective_render_cols(&output_vte, cols_for_refit);
                let rows = cached_output_visual_row_count(
                    &visual_rows_cache_for_refit,
                    text,
                    eff_cols,
                    generation_for_refit.get(),
                );
                let fitted_cap =
                    fitted_output_rows_for_widget(&output_vte, current_cap_for_refit.get(), rows);
                current_cap_for_refit.set(fitted_cap);
                // Pane sizing is authoritative over a manual expansion: a block
                // expanded for the old geometry must not outlive it.
                if expanded_for_refit.replace(false) {
                    expand_btn.set_icon_name("view-fullscreen-symbolic");
                    expand_btn.set_tooltip_text(Some("Expand block"));
                    expand_btn
                        .update_property(&[gtk4::accessible::Property::Label("Expand block")]);
                }
                let can_expand = rows > fitted_cap;
                expand_btn.set_visible(can_expand);
                jump_btn.set_visible(can_expand);
                let cap = finished_output_cap(rows, fitted_cap, false, max_expanded_cap_for_refit);
                let stamp = output_render_stamp(eff_cols, rows, cap, generation_for_refit.get());
                let previous_stamp = stamp_for_refit.replace(stamp);
                #[cfg(test)]
                super::alt_screen::trace_find_render(
                    &format!("output-refit stamp={previous_stamp:?} -> {stamp:?}"),
                    &output_vte,
                );
                if previous_stamp == stamp && !command_changed {
                    return None;
                }
                let (_, visible_rows, _) =
                    bounded_finished_vte_geometry(eff_cols, rows.min(cap).max(1), 0);
                let fit_to_content = output_fits_viewport(rows, cap);
                // Same columns and same displayed generation means VTE already
                // holds exactly these bytes wrapped exactly this way; only the
                // number of rows on screen moved.
                if stamp_change_needs_refeed(previous_stamp, stamp) {
                    render_bytes_into_finished_vte(
                        &output_vte,
                        text,
                        eff_cols,
                        rows,
                        cap,
                        capture_rows,
                        fit_to_content,
                        &stamp_for_refit,
                    );
                } else if previous_stamp != stamp {
                    let settle_tail = snapshot_settle_tail(output_display_text(text));
                    rewindow_finished_vte(
                        &output_vte,
                        eff_cols,
                        rows.min(cap).max(1),
                        capture_rows.max(rows),
                        fit_to_content,
                        settle_tail.as_deref(),
                    );
                }
                let cell_height = (output_vte.char_height() as i32).max(1);
                if !fit_to_content {
                    output_vte
                        .set_height_request(finished_vte_height_px(visible_rows, cell_height));
                }
                let command_rows = if is_background {
                    0
                } else {
                    plain_visual_row_count(&cmd_for_refit, command_cols.unwrap_or(eff_cols))
                };
                if developer {
                    return Some(super::developer_block::estimated_height(
                        cell_height,
                        command_rows,
                        if has_output { visible_rows } else { 0 },
                    ));
                }
                Some(finished_block_height_for_rows(
                    cell_height,
                    command_rows,
                    if has_output { visible_rows } else { 0 },
                    compact_for_refit.get(),
                ))
            })
        };

        // Command row: Warp-style accent prompt chevron + the command VTE.
        let cmd_row = super::command_row::CommandRow::new();
        let chevron = gtk4::Label::new(Some("\u{276f}")); // ❯
        chevron.add_css_class("block-prompt-chevron");
        chevron.set_valign(gtk4::Align::Start);
        cmd_row.append(&chevron);
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(command_vte) = &command_vte {
            cmd_row.append(command_vte);
        }

        #[cfg(forge_shared_terminal)]
        if let Some(command) = &command_document {
            cmd_row.append_document(command);
            chevron.set_visible(false);
        }

        content.append(&cmd_row);
        cmd_row.set_visible(!is_background);
        // Keep both the read-only text and the private scrollbar in the card.
        let output_box = gtk4::Box::new(Orientation::Horizontal, 0);
        output_box.set_hexpand(true);
        output_box.set_margin_start(BLOCK_GUTTER_PX);
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &output_vte {
            output_box.append(terminal);
        }
        #[cfg(forge_shared_terminal)]
        if let Some(output) = &output_document {
            output_box.append(output.widget());
        }
        #[cfg(not(any(test, forge_legacy_renderer)))]
        let output_adjustment: Option<gtk4::Adjustment> = None;
        #[cfg(any(test, forge_legacy_renderer))]
        let output_adjustment = output_vte
            .as_ref()
            .and_then(|terminal| terminal.vadjustment());
        let output_scrollbar =
            gtk4::Scrollbar::new(Orientation::Vertical, output_adjustment.as_ref());
        output_scrollbar.add_css_class("block-output-scrollbar");
        output_scrollbar.update_property(&[gtk4::accessible::Property::Label("Block output")]);
        install_card_tooltip(&output_scrollbar, "Scroll within this block");
        output_scrollbar.set_visible(false);
        output_box.append(&output_scrollbar);
        // Drive visibility from the adjustment itself rather than from each
        // sizing site. VTE applies `feed()` asynchronously and re-measures the
        // block on map, expand, filter, and theme changes; the adjustment is the
        // one place that always knows whether content overflows the viewport.
        if let Some(adj) = output_adjustment {
            let scrollbar = output_scrollbar.downgrade();
            let sync_visibility = move |adj: &gtk4::Adjustment| {
                let Some(scrollbar) = scrollbar.upgrade() else {
                    return;
                };
                let overflows = adj.upper() - adj.lower() > adj.page_size() + f64::EPSILON;
                scrollbar.set_visible(overflows);
            };
            sync_visibility(&adj);
            adj.connect_changed(sync_visibility);
        }
        #[cfg(forge_shared_terminal)]
        if let Some(output) = &output_document {
            output.bind_controls(&output_scrollbar, &expand_btn, &jump_bottom_btn);
        }
        let output_widget: gtk4::Widget = output_box.clone().upcast::<gtk4::Widget>();
        content.append(&output_box);

        // Kitty graphics (anvil parity): append each decoded texture as a
        // Picture under the text output. Pictures preserve aspect ratio inside
        // a max-height bound so a tall plot doesn't push the next block
        // off-screen; one shared box lets the collapse chevron hide them
        // together with the text output.
        // Count only Pictures actually owned by this foldable box. Live
        // Unified images and text/preview placeholders are not hidden here.
        let mut hidden_image_count = 0;
        let images_box: Option<gtk4::Box> = if images.is_empty() {
            None
        } else {
            let ib = gtk4::Box::new(Orientation::Vertical, 4);
            ib.add_css_class("block-images");
            ib.set_margin_start(BLOCK_GUTTER_PX);
            ib.set_margin_end(8);
            ib.set_margin_bottom(4);
            for tex in images {
                let pic = gtk4::Picture::for_paintable(tex);
                pic.set_can_shrink(true);
                pic.set_content_fit(gtk4::ContentFit::Contain);
                pic.set_halign(gtk4::Align::Start);
                // Cap displayed height so plots/screenshots stay within ~25
                // rows of block real estate; the outer history scrolls past.
                pic.set_size_request(-1, tex.height().clamp(64, 600));
                ib.append(&pic);
                hidden_image_count += 1;
            }
            content.append(&ib);
            Some(ib)
        };

        // Folding used to leave only a tiny chevron in the header. That made a
        // collapsed block look like it had no output at all, especially once it
        // had scrolled away from the pointer. Keep a compact, keyboard-focusable
        // summary in the document instead; it both preserves the output's scale
        // and is a large, obvious target to restore it.
        // Restored cards start unfolded. Keep the button for its fold state,
        // but defer the preview scan, labels and tooltip until a fold or filter
        // actually needs them. Live commands may already have a cached preview.
        let original_preview = Rc::new(std::cell::OnceCell::new());
        if let Some(preview) = precomputed.output_preview.filter(|_| !repaint_collapsed) {
            let _ = original_preview.set(preview);
        }
        let collapsed_summary = gtk4::Button::new();
        collapsed_summary.add_css_class("block-output-summary");
        collapsed_summary.add_css_class("flat");
        collapsed_summary.set_margin_start(BLOCK_GUTTER_PX);
        collapsed_summary.set_margin_end(8);
        collapsed_summary.set_margin_bottom(4);
        collapsed_summary.set_focus_on_click(false);
        collapsed_summary.set_visible(false);
        content.append(&collapsed_summary);

        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &output_vte {
            crate::terminal::setup_terminal_click_handler(terminal);
        }

        let has_images = hidden_image_count > 0;
        // Output-only controls are noise for commands such as `cd`,
        // `mkdir`, and successful redirects. Image-only commands (`kitten
        // icat`) still keep the collapse chevron so their Pictures fold away.
        copy_output_btn.set_visible(has_copyable_output);
        copy_output_btn.set_sensitive(has_copyable_output);
        filter_btn.set_visible(has_copyable_output);
        filter_btn.set_sensitive(has_copyable_output);
        collapse_btn.set_visible(has_output || has_images);
        if !has_output {
            output_widget.set_visible(false);
        } else {
            install_card_tooltip(
                &collapse_btn,
                format!("Toggle output ({})", line_count_text(output_rows)),
            );
        }
        // Header chevron and the inline summary share one folded-state update,
        // so either target consistently restores the same output surface.
        let set_collapsed: Rc<dyn Fn(bool)> = {
            let original_preview = original_preview.clone();
            let full_output = full_output.clone();
            let output_widget = output_widget.downgrade();
            let collapsed_summary = collapsed_summary.downgrade();
            let collapse_btn = collapse_btn.downgrade();
            let images_box = images_box.as_ref().map(|ib| ib.downgrade());
            Rc::new(move |collapsed| {
                if !has_output && !has_images {
                    return;
                }
                let (Some(output_widget), Some(collapsed_summary), Some(collapse_btn)) = (
                    output_widget.upgrade(),
                    collapsed_summary.upgrade(),
                    collapse_btn.upgrade(),
                ) else {
                    return;
                };
                // Image-only blocks keep their empty output VTE hidden even
                // while expanded; only the Pictures fold and unfold.
                output_widget.set_visible(!collapsed && has_output);
                if let Some(ib) = images_box.as_ref().and_then(|ib| ib.upgrade()) {
                    ib.set_visible(!collapsed);
                }
                if collapsed && collapsed_summary.child().is_none() {
                    let preview = original_preview
                        .get_or_init(|| super::fold_preview::from_output(&full_output.borrow()));
                    set_folded_summary(
                        &collapsed_summary,
                        &collapsed_content_summary(output_rows, has_output, hidden_image_count),
                        Some(preview),
                    );
                }
                collapsed_summary.set_visible(collapsed);
                collapse_btn.set_icon_name(if collapsed {
                    "pan-end-symbolic"
                } else {
                    "pan-down-symbolic"
                });
                let action = if collapsed {
                    "Show output"
                } else {
                    "Hide output"
                };
                collapse_btn.set_tooltip_text(Some(action));
                collapse_btn.update_property(&[gtk4::accessible::Property::Label(action)]);
                // Retire the initial line-count hint alongside its text.
                collapse_btn.reset_property(gtk4::AccessibleProperty::Description);
            })
        };
        {
            let set_collapsed = set_collapsed.clone();
            // The summary's visibility is the one folded-state signal that
            // also works for image-only blocks, whose output VTE stays hidden
            // even while expanded.
            let collapsed_summary = collapsed_summary.downgrade();
            collapse_btn.connect_clicked(move |_| {
                if let Some(collapsed_summary) = collapsed_summary.upgrade() {
                    set_collapsed(!collapsed_summary.is_visible());
                }
            });
        }
        {
            let set_collapsed = set_collapsed.clone();
            collapsed_summary.connect_clicked(move |_| set_collapsed(false));
        }

        // Per-block output filter (Warp's BlockFilterQuery): the funnel button in
        // the action box toggles a compact row that narrows the output to lines
        // matching the query, honoring regex / case / invert / context-lines.
        let filter_enabled = Rc::new(Cell::new(false));
        // Late-bound by `connect_actions`; see the field's documentation.
        let restore_live_focus: LateBoundAction = Rc::new(RefCell::new(None));
        // The filter row's own key controller needs the toggle that has not
        // been built yet. Weak, so the entry's controller cannot keep the
        // toggle (and through it the card's state) alive after eviction.
        let filter_toggle_handle: LateBoundWeakAction = Rc::new(RefCell::new(None));
        let toggle_filter = {
            // The filter editor is built on the FIRST toggle, not at card
            // construction. A search entry, three toggles, a spin button and a
            // status label are ~15-20 GtkWidgets per card — a third of the
            // whole history's widget population at the default block cap —
            // and they existed solely so a keystroke could make them visible.
            // Everything the builder needs is captured weakly (widgets) or by
            // Rc (state), exactly as the eager version captured it, so the
            // toggle closure the filter button owns still cannot keep the card
            // alive after eviction.
            type FilterRowHandles = (
                glib::WeakRef<gtk4::Box>,
                glib::WeakRef<gtk4::SearchEntry>,
                Rc<dyn Fn()>,
            );
            type FilterRowBuilder = dyn Fn(&gtk4::Box, &gtk4::Widget) -> Option<FilterRowHandles>;
            #[cfg(any(test, forge_legacy_renderer))]
            let output_vte = output_vte.as_ref().map(ObjectExt::downgrade);
            #[cfg(forge_shared_terminal)]
            let output_document = output_document.clone();
            #[cfg(forge_shared_terminal)]
            let output_archive = output_archive.clone();
            #[cfg(any(test, forge_legacy_renderer))]
            let expand_btn = expand_btn.downgrade();
            let filter_btn_weak = filter_btn.downgrade();
            #[cfg(any(test, forge_legacy_renderer))]
            let jump_bottom_btn = jump_bottom_btn.downgrade();
            let collapsed_summary = collapsed_summary.downgrade();
            let original_preview = original_preview.clone();
            let restore_live_focus_for_row = restore_live_focus.clone();
            let filter_toggle_for_row = filter_toggle_handle.clone();
            let build_filter_row: Rc<FilterRowBuilder> = {
                let filter_btn = filter_btn_weak.clone();
                let full_output = full_output.clone();
                let displayed_output = displayed_output.clone();
                #[cfg(any(test, forge_legacy_renderer))]
                let expanded = expanded.clone();
                #[cfg(any(test, forge_legacy_renderer))]
                let current_viewport_cap = current_viewport_cap.clone();
                let filter_enabled = filter_enabled.clone();
                let render_stamp = render_stamp.clone();
                let displayed_generation = displayed_generation.clone();
                let visual_rows_cache = visual_rows_cache.clone();
                Rc::new(move |content: &gtk4::Box, cmd_row: &gtk4::Widget| {
                    let filter_row = gtk4::Box::new(Orientation::Horizontal, 4);
                    filter_row.add_css_class("block-filter-row");
                    filter_row.set_visible(false);
                    filter_row.set_margin_start(12);
                    filter_row.set_margin_end(8);
                    filter_row.set_margin_top(2);
                    filter_row.set_margin_bottom(2);

                    let filter_entry = gtk4::SearchEntry::new();
                    filter_entry.set_placeholder_text(Some("Filter output…"));
                    filter_entry.set_hexpand(true);
                    let regex_tg = gtk4::ToggleButton::with_label(".*");
                    regex_tg.set_tooltip_text(Some("Regular expression"));
                    let case_tg = gtk4::ToggleButton::with_label("Aa");
                    case_tg.set_tooltip_text(Some("Case sensitive"));
                    let invert_tg = gtk4::ToggleButton::with_label("!");
                    invert_tg.set_tooltip_text(Some("Invert match (hide matching lines)"));
                    let ctx_spin = gtk4::SpinButton::with_range(0.0, 9.0, 1.0);
                    ctx_spin.set_tooltip_text(Some("Lines of context around each match"));
                    ctx_spin.set_value(0.0);
                    let filter_status = gtk4::Label::new(None);
                    filter_status.add_css_class("block-filter-status");
                    filter_status.set_halign(gtk4::Align::Start);
                    for w in [&regex_tg, &case_tg, &invert_tg] {
                        w.add_css_class("flat");
                        w.add_css_class("block-filter-toggle");
                    }
                    // The filter row grabs focus when it opens, and until now
                    // nothing in it answered a key: the only way out was the
                    // header button, so a keyboard user who opened the filter
                    // was stuck inside it. Escape closes it — and so does the
                    // same Alt+Shift+F that opened it, which otherwise reaches
                    // the pane controller only while the live VTE has focus.
                    // Closing keeps the query text (re-opening restores it) and
                    // hands focus back to the prompt rather than stranding it
                    // on a hidden entry.
                    {
                        let toggle_handle = filter_toggle_for_row.clone();
                        let restore_focus = restore_live_focus_for_row.clone();
                        let keys = gtk4::EventControllerKey::new();
                        keys.connect_key_pressed(move |_, keyval, code, state| {
                            if !filter_row_key_closes(keyval, state) || super::ime_gate::blocked() {
                                return glib::Propagation::Proceed;
                            }
                            let toggle = toggle_handle
                                .borrow()
                                .as_ref()
                                .and_then(std::rc::Weak::upgrade);
                            let Some(toggle) = toggle else {
                                return glib::Propagation::Proceed;
                            };
                            crate::enter_ownership::claim_shortcut(code);
                            toggle();
                            if let Some(restore) = restore_focus.borrow().as_ref() {
                                restore();
                            }
                            glib::Propagation::Stop
                        });
                        filter_entry.add_controller(keys);
                    }
                    filter_row.append(&filter_entry);
                    filter_row.append(&regex_tg);
                    filter_row.append(&case_tg);
                    filter_row.append(&invert_tg);
                    filter_row.append(&ctx_spin);
                    filter_row.append(&filter_status);

                    content.append(&filter_row);
                    content.reorder_child_after(&filter_row, Some(cmd_row));

                    let apply = {
                        #[cfg(any(test, forge_legacy_renderer))]
                        let output_vte = output_vte.clone();
                        #[cfg(forge_shared_terminal)]
                        let output_document = output_document.clone();
                        #[cfg(forge_shared_terminal)]
                        let output_archive = output_archive.clone();
                        let full_output = full_output.clone();
                        let displayed_output = displayed_output.clone();
                        let filter_enabled = filter_enabled.clone();
                        let filter_entry = filter_entry.downgrade();
                        let regex_tg = regex_tg.downgrade();
                        let case_tg = case_tg.downgrade();
                        let invert_tg = invert_tg.downgrade();
                        let ctx_spin = ctx_spin.downgrade();
                        let filter_status = filter_status.downgrade();
                        #[cfg(any(test, forge_legacy_renderer))]
                        let expand_btn = expand_btn.clone();
                        #[cfg(any(test, forge_legacy_renderer))]
                        let expanded = expanded.clone();
                        #[cfg(any(test, forge_legacy_renderer))]
                        let current_viewport_cap = current_viewport_cap.clone();
                        let render_stamp = render_stamp.clone();
                        let displayed_generation = displayed_generation.clone();
                        let visual_rows_cache = visual_rows_cache.clone();
                        let filter_btn = filter_btn.clone();
                        #[cfg(any(test, forge_legacy_renderer))]
                        let jump_bottom_btn = jump_bottom_btn.clone();
                        let collapsed_summary = collapsed_summary.clone();
                        let original_preview = original_preview.clone();
                        #[cfg(any(test, forge_legacy_renderer))]
                        let max_expanded_cap_for_filter = max_expanded_cap;
                        move || {
                            let (
                                Some(filter_entry),
                                Some(regex_tg),
                                Some(case_tg),
                                Some(invert_tg),
                                Some(ctx_spin),
                                Some(filter_status),
                                Some(filter_btn),
                                Some(collapsed_summary),
                            ) = (
                                filter_entry.upgrade(),
                                regex_tg.upgrade(),
                                case_tg.upgrade(),
                                invert_tg.upgrade(),
                                ctx_spin.upgrade(),
                                filter_status.upgrade(),
                                filter_btn.upgrade(),
                                collapsed_summary.upgrade(),
                            )
                            else {
                                return;
                            };
                            #[cfg(any(test, forge_legacy_renderer))]
                            let (Some(expand_btn), Some(jump_bottom_btn)) =
                                (expand_btn.upgrade(), jump_bottom_btn.upgrade())
                            else {
                                return;
                            };
                            let q = filter_entry.text().to_string();
                            let full = full_output.borrow();
                            let full_text = full.as_str();
                            #[cfg(forge_shared_terminal)]
                            let full_text = output_archive
                                .as_deref()
                                .map_or(full_text, |document| document.archive.text.as_str());
                            #[cfg(forge_shared_terminal)]
                            let archive_filter = output_archive.as_deref().map(|document| {
                                if !filter_enabled.get() {
                                    return Ok(None);
                                }
                                jterm_core::screen_replay::filter_archived_output(
                                    &document.archive,
                                    &q,
                                    regex_tg.is_active(),
                                    case_tg.is_active(),
                                    invert_tg.is_active(),
                                    ctx_spin.value() as usize,
                                )
                            });
                            let filter_raw = || {
                                if !filter_enabled.get() || q.is_empty() {
                                    (None, false)
                                } else {
                                    match filter_output_lines(
                                        full.as_str(),
                                        &q,
                                        regex_tg.is_active(),
                                        case_tg.is_active(),
                                        invert_tg.is_active(),
                                        ctx_spin.value() as usize,
                                    ) {
                                        Ok(shown) => {
                                            (filtered_output_override(full.as_str(), shown), false)
                                        }
                                        Err(_) => (None, true),
                                    }
                                }
                            };
                            #[cfg(not(forge_shared_terminal))]
                            let (display_override, invalid_regex) = filter_raw();
                            #[cfg(forge_shared_terminal)]
                            let (display_override, invalid_regex) = match &archive_filter {
                                Some(Ok(document)) => {
                                    (document.as_ref().map(|doc| doc.text.clone()), false)
                                }
                                Some(Err(_)) => (None, true),
                                None => filter_raw(),
                            };
                            #[cfg(not(forge_shared_terminal))]
                            let count_rows = output_row_count;
                            #[cfg(forge_shared_terminal)]
                            let count_rows = if output_archive.is_some() {
                                literal_output_row_count
                            } else {
                                output_row_count
                            };
                            let full_rows = count_rows(full_text);
                            let shown = resolved_finished_output(full_text, &display_override);
                            let shown_rows = count_rows(shown);

                            let display_changed =
                                displayed_output.borrow().as_deref() != display_override.as_deref();
                            // New displayed text gets a generation of its own, so a
                            // same-width remap reuses only rows derived from these bytes.
                            // Re-applying identical state keeps the cached row count and
                            // render stamp intact instead of re-feeding the full snapshot.
                            let generation = if display_changed {
                                advance_displayed_generation(
                                    &displayed_generation,
                                    &visual_rows_cache,
                                )
                            } else {
                                displayed_generation.get()
                            };
                            let present_document = || {
                                #[cfg(forge_shared_terminal)]
                                if display_changed {
                                    if let (Some(output), Some(original)) =
                                        (&output_document, output_archive.as_deref())
                                    {
                                        let document = archive_filter
                                            .as_ref()
                                            .and_then(|result| result.as_ref().ok())
                                            .and_then(Option::as_ref)
                                            .unwrap_or(&original.archive);
                                        output.present_output(document);
                                        render_stamp.replace(output_render_stamp(
                                            cols,
                                            shown_rows.max(1),
                                            shown_rows.max(1),
                                            generation,
                                        ));
                                    }
                                }
                                (false, false)
                            };
                            #[cfg(any(test, forge_legacy_renderer))]
                            let (can_expand, has_private_scroll) = if let Some(output_vte) =
                                output_vte.as_ref().and_then(glib::WeakRef::upgrade)
                            {
                                let eff_cols = effective_render_cols(&output_vte, cols);
                                let shown_visual_rows = cached_output_visual_row_count(
                                    &visual_rows_cache,
                                    shown,
                                    eff_cols,
                                    generation,
                                );
                                let fitted_cap = fitted_output_rows_for_widget(
                                    &output_vte,
                                    current_viewport_cap.get(),
                                    shown_visual_rows,
                                );
                                current_viewport_cap.set(fitted_cap);
                                let can_expand = shown_visual_rows > fitted_cap;
                                // A narrow filter result must not leave the block logically
                                // expanded; clearing the query should return to its default mode.
                                if !can_expand && expanded.replace(false) {
                                    expand_btn.set_icon_name("view-fullscreen-symbolic");
                                    expand_btn.set_tooltip_text(Some("Expand block"));
                                    expand_btn.update_property(&[
                                        gtk4::accessible::Property::Label("Expand block"),
                                    ]);
                                }
                                let manually_expanded = expanded.get();
                                let active_cap = finished_output_cap(
                                    shown_visual_rows,
                                    fitted_cap,
                                    manually_expanded,
                                    max_expanded_cap_for_filter,
                                );
                                let stamp = output_render_stamp(
                                    eff_cols,
                                    shown_visual_rows,
                                    active_cap,
                                    generation,
                                );
                                let fit_to_content =
                                    output_fits_viewport(shown_visual_rows, active_cap);
                                if render_stamp.replace(stamp) != stamp {
                                    render_bytes_into_finished_vte(
                                        &output_vte,
                                        shown,
                                        eff_cols,
                                        shown_visual_rows,
                                        active_cap,
                                        capture_rows,
                                        fit_to_content,
                                        &render_stamp,
                                    );
                                    if !fit_to_content {
                                        let ch = output_vte.char_height() as i32;
                                        if ch > 0 {
                                            let (_, visible_rows, _) =
                                                bounded_finished_vte_geometry(
                                                    eff_cols,
                                                    shown_visual_rows.min(active_cap).max(1),
                                                    0,
                                                );
                                            output_vte.set_height_request(finished_vte_height_px(
                                                visible_rows,
                                                ch,
                                            ));
                                        }
                                    }
                                }
                                (can_expand, shown_visual_rows > fitted_cap)
                            } else {
                                present_document()
                            };
                            #[cfg(not(any(test, forge_legacy_renderer)))]
                            present_document();
                            let has_query = filter_enabled.get() && !q.trim().is_empty();
                            if invalid_regex {
                                filter_btn.add_css_class("block-action-active");
                                filter_status.set_visible(true);
                                filter_status.set_text("Invalid regular expression");
                                filter_status.add_css_class("block-filter-empty");
                            } else if has_query {
                                filter_btn.add_css_class("block-action-active");
                                filter_status.set_visible(true);
                                let hidden = full_rows.saturating_sub(shown_rows);
                                if shown.trim().is_empty() {
                                    filter_status.set_text("No matches");
                                    filter_status.add_css_class("block-filter-empty");
                                } else {
                                    filter_status.remove_css_class("block-filter-empty");
                                    filter_status.set_text(&format!(
                                        "{} shown, {} hidden",
                                        line_count_text(shown_rows),
                                        hidden
                                    ));
                                }
                            } else {
                                filter_btn.remove_css_class("block-action-active");
                                filter_status.remove_css_class("block-filter-empty");
                                filter_status.set_visible(false);
                            }
                            let preview = (display_changed || collapsed_summary.child().is_none())
                                .then(|| {
                                    if display_override.is_none() {
                                        original_preview
                                            .get_or_init(|| super::fold_preview::from_output(&full))
                                            .clone()
                                    } else {
                                        #[cfg(forge_shared_terminal)]
                                        if output_archive.is_some() {
                                            return super::fold_preview::from_plain(shown);
                                        }
                                        super::fold_preview::from_output(shown)
                                    }
                                });
                            set_folded_summary(
                                &collapsed_summary,
                                &collapsed_content_summary(
                                    shown_rows,
                                    !shown.trim().is_empty(),
                                    hidden_image_count,
                                ),
                                preview.as_deref(),
                            );
                            #[cfg(any(test, forge_legacy_renderer))]
                            #[cfg(any(test, forge_legacy_renderer))]
                            if output_vte
                                .as_ref()
                                .and_then(glib::WeakRef::upgrade)
                                .is_some()
                            {
                                expand_btn.set_visible(can_expand);
                                jump_bottom_btn.set_visible(has_private_scroll);
                            }
                            // Keep `displayed_output` in sync so a later unmap → remap
                            // (block scrolls out of view, then back) re-feeds the
                            // filtered text, not the full output.
                            if display_changed {
                                *displayed_output.borrow_mut() = display_override;
                            }
                        }
                    };
                    let apply = Rc::new(apply);
                    let pending_apply: Rc<RefCell<Option<glib::SourceId>>> =
                        Rc::new(RefCell::new(None));
                    let apply_generation = Rc::new(Cell::new(0_u64));
                    // Explicit option/context/filter-row actions apply immediately and
                    // invalidate an older keystroke timeout.
                    let apply_now = {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        let apply = apply.clone();
                        Rc::new(move || {
                            apply_generation.set(apply_generation.get().wrapping_add(1));
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }
                            apply();
                        })
                    };
                    let schedule_apply = {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        let apply = apply.clone();
                        Rc::new(move || {
                            let generation = apply_generation.get().wrapping_add(1);
                            apply_generation.set(generation);
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }

                            let pending_slot = pending_apply.clone();
                            let pending_clear = pending_apply.clone();
                            let apply_generation = apply_generation.clone();
                            let apply = apply.clone();
                            let source = glib::timeout_add_local(
                                FINISHED_OUTPUT_FILTER_DEBOUNCE,
                                move || {
                                    if apply_generation.get() == generation {
                                        // A stale callback must not clear a newer
                                        // timeout stored in the shared slot.
                                        pending_clear.borrow_mut().take();
                                        apply();
                                    }
                                    glib::ControlFlow::Break
                                },
                            );
                            *pending_slot.borrow_mut() = Some(source);
                        })
                    };
                    {
                        let schedule_apply = schedule_apply.clone();
                        // Use the edit directly so GtkSearchEntry's search delay
                        // doesn't stack with our debounce timer.
                        filter_entry.connect_changed(move |_| schedule_apply());
                    }
                    for tg in [&regex_tg, &case_tg, &invert_tg] {
                        let apply_now = apply_now.clone();
                        tg.connect_toggled(move |_| apply_now());
                    }
                    {
                        let apply_now = apply_now.clone();
                        ctx_spin.connect_value_changed(move |_| apply_now());
                    }
                    {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        filter_entry.connect_destroy(move |_| {
                            apply_generation.set(apply_generation.get().wrapping_add(1));
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }
                        });
                    }

                    Some((filter_row.downgrade(), filter_entry.downgrade(), apply_now))
                })
            };
            let built: Rc<RefCell<Option<FilterRowHandles>>> = Rc::new(RefCell::new(None));
            let content_for_toggle = content.downgrade();
            let cmd_row_for_toggle = cmd_row.downgrade();
            let filter_btn_for_toggle = filter_btn_weak;
            let filter_enabled_for_toggle = filter_enabled.clone();
            let set_collapsed_for_filter = set_collapsed.clone();
            let toggle: Rc<dyn Fn()> = Rc::new(move || {
                let (Some(content), Some(cmd_row), Some(button)) = (
                    content_for_toggle.upgrade(),
                    cmd_row_for_toggle.upgrade(),
                    filter_btn_for_toggle.upgrade(),
                ) else {
                    return;
                };
                if built.borrow().is_none() {
                    let result = cmd_row
                        .next_sibling()
                        .and_downcast::<gtk4::Box>()
                        .filter(|row| row.has_css_class("chat-result"));
                    let parent = result.as_ref().unwrap_or(&content);
                    let anchor = result
                        .as_ref()
                        .and_then(|row| row.first_child())
                        .unwrap_or_else(|| {
                            cmd_row
                                .parent()
                                .filter(|parent| parent.has_css_class("developer-command-header"))
                                .unwrap_or_else(|| cmd_row.clone().upcast::<gtk4::Widget>())
                        });
                    let handles = build_filter_row(parent, &anchor);
                    *built.borrow_mut() = handles;
                }
                let built = built.borrow();
                let Some((row, entry, apply_now)) = built.as_ref() else {
                    return;
                };
                let (Some(filter_row), Some(entry)) = (row.upgrade(), entry.upgrade()) else {
                    return;
                };
                let show = !filter_row.is_visible();
                filter_enabled_for_toggle.set(show);
                filter_row.set_visible(show);
                if show {
                    set_collapsed_for_filter(false);
                    button.add_css_class("block-action-active");
                    entry.grab_focus();
                } else {
                    button.remove_css_class("block-action-active");
                }
                apply_now();
            });
            *filter_toggle_handle.borrow_mut() = Some(Rc::downgrade(&toggle));
            let toggle_for_button = toggle.clone();
            filter_btn.connect_clicked(move |_| toggle_for_button());
            toggle
        };

        let block = FinishedBlock {
            id,
            is_background,
            widget: outer,
            content,
            virtualized_height,
            virtualized,
            compact,
            prompt_text: prompt.to_string(),
            #[cfg(any(test, forge_legacy_renderer))]
            command_vte,
            #[cfg(forge_shared_terminal)]
            command_document,
            command_row: cmd_row,
            #[cfg(any(test, forge_legacy_renderer))]
            output_vte,
            #[cfg(forge_shared_terminal)]
            output_document,
            #[cfg(forge_shared_terminal)]
            output_archive,
            #[cfg(forge_shared_terminal)]
            output_document_height: Rc::new(Cell::new(0)),
            full_output,
            displayed_output,
            stripped_output: Rc::new(RefCell::new(stripped_output)),
            cmd_text: cmd.to_string(),
            command_replay_is_exact: Rc::new(Cell::new(false)),
            command_source_notice,
            output_scrollbar,
            copy_cmd_btn,
            copy_output_btn,
            rerun_btn,
            header_row,
            context_segments,
            context_button: review_button,
            more_btn,
            action_box,
            selection_hint,
            review_selection,
            selection_hint_steady: Rc::new(RefCell::new(String::new())),
            selection_feedback_generation: Rc::new(Cell::new(0)),
            toggle_filter,
            set_collapsed,
            can_collapse: has_output || has_images,
            collapsed_summary,
            filtered_out: Rc::new(Cell::new(false)),
            restore_live_focus,
            #[cfg(any(test, forge_legacy_renderer))]
            refit_output,
            visual_rows_cache,
            render_stamp,
            pending_font_scale,
            displayed_generation,
            jump_bottom_btn,
            expand_btn,
            bookmark_star,
            status_icon,
            lifecycle_chip,
            output_notice,
            cols,
            viewport_cap,
            long_output,
            estimated_retained_bytes,
        };
        // Restored cards already know their provenance. Direct callers
        // start uncertain until the owner supplies metadata.
        block.set_command_provenance(precomputed.command_exact, precomputed.command_truncated);
        if matches!(config.terminal_mode, crate::config::TerminalMode::Block) {
            block.set_developer_layout(exit_code, duration_ms);
        }
        block
    }

    /// Reorganize this real record's existing native renderers. No new PTY,
    /// no inserted prompt/output text and no shell command is executed here.
    fn set_developer_layout(&self, exit_code: Option<i32>, duration_ms: Option<u64>) {
        let command = self.command_row.clone();
        self.widget.add_css_class("developer-command-card");
        self.widget.set_margin_start(0);
        self.widget.set_margin_end(0);
        self.widget.set_margin_top(0);
        self.widget.set_margin_bottom(0);
        self.content.add_css_class("developer-card-body");
        self.content.set_overflow(gtk4::Overflow::Hidden);
        // Include the inter-card gap in the outer wrapper's measured height.
        // An external outer margin is omitted by widget.height() and would be
        // lost when parking the card or reconciling the document index.
        self.content
            .set_margin_bottom(super::developer_block::CARD_GAP);
        self.header_row.add_css_class("developer-command-header");
        self.header_row.set_margin_start(16);
        self.header_row.set_margin_end(12);
        self.header_row.set_margin_top(0);
        self.header_row.set_margin_bottom(0);
        self.header_row
            .set_height_request(super::developer_block::HEADER_HEIGHT);
        self.header_row.set_spacing(8);
        self.more_btn
            .set_child(Some(&crate::ui::reference_shell::vector_icon(
                jterm_core::reference_icons::Icon::More,
                16,
            )));
        self.status_icon.set_visible(false);
        self.action_box.set_visible(false);
        let mut child = self.header_row.first_child();
        let mut review = None;
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.has_css_class("block-review-button") {
                review = Some(widget.clone());
            }
            if [
                "block-exit-bad",
                "block-exit-unknown",
                "block-exit-interrupted",
                "block-collapse-btn",
            ]
            .iter()
            .any(|class| widget.has_css_class(class))
            {
                widget.set_visible(false);
            }
        }
        let after = review.as_ref().and_then(|widget| widget.prev_sibling());
        if let Some(review) = review {
            self.header_row.remove(&review);
        }
        self.content.remove(&command);
        self.header_row.insert_child_after(&command, after.as_ref());
        command.set_hexpand(true);
        command.set_valign(gtk4::Align::Center);
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.command_vte {
            if let Some(chevron) = terminal.prev_sibling() {
                chevron.set_visible(false);
            }
            let display = jterm_core::review_input::safe_multiline_display(
                &self.cmd_text,
                jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
            );
            super::command_row::fit(&command, terminal, self.cols, display);
        }
        let icon = crate::ui::reference_shell::vector_icon(
            jterm_core::reference_icons::Icon::Terminal,
            24,
        );
        icon.add_css_class("developer-command-icon");
        icon.set_margin_end(8);
        self.header_row.prepend(&icon);
        let (status_text, status_icon) =
            match BlockOutcome::classify(Some(&self.cmd_text), exit_code) {
                BlockOutcome::Success => {
                    ("Completed", Some(jterm_core::reference_icons::Icon::Check))
                }
                BlockOutcome::Failure(_) => {
                    ("Failed", Some(jterm_core::reference_icons::Icon::Close))
                }
                BlockOutcome::Interrupted(_) => ("Interrupted", None),
                BlockOutcome::Background => ("Output", None),
                BlockOutcome::Unknown => ("Unknown", None),
            };
        let status = super::developer_block::status_badge(status_text, status_icon);
        install_card_tooltip(
            &status,
            exit_code
                .map(|code| format!("Observed shell exit status: {code}"))
                .unwrap_or_else(|| "Shell completion status unavailable".into()),
        );
        self.header_row
            .insert_child_after(&status, self.more_btn.prev_sibling().as_ref());
        if let Some(duration) = duration_ms {
            let elapsed = gtk4::Label::new(Some(&format_block_duration(duration)));
            elapsed.add_css_class("developer-command-elapsed");
            elapsed.set_valign(gtk4::Align::Center);
            self.header_row.insert_child_after(&elapsed, Some(&status));
        }
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.command_vte {
            terminal.add_css_class("developer-command-terminal");
        }
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.output_vte {
            terminal.add_css_class("developer-output-terminal");
        }
        if let Some(output) = self
            .output_surface()
            .widget()
            .parent()
            .and_downcast::<gtk4::Box>()
        {
            output.add_css_class("developer-command-output");
            output.set_margin_start(16);
            output.set_margin_end(16);
            output.set_margin_top(super::developer_block::OUTPUT_PADDING);
            output.set_margin_bottom(super::developer_block::OUTPUT_PADDING);
            #[cfg(any(test, forge_legacy_renderer))]
            if let Some(terminal) = &self.output_vte {
                let gutter = super::developer_block::line_gutter(
                    terminal,
                    self.full_output.clone(),
                    self.displayed_output.clone(),
                    self.displayed_generation.clone(),
                );
                output.prepend(&gutter);
            }
            #[cfg(forge_shared_terminal)]
            if let Some(document) = &self.output_document {
                output.prepend(&document.text().output_gutter());
                document.widget().set_margin_start(12);
            }
        }
    }

    pub(crate) const fn estimated_retained_bytes(&self) -> usize {
        self.estimated_retained_bytes
    }

    pub(crate) fn widget(&self) -> &gtk4::Box {
        &self.widget
    }

    /// Qualify captured command text separately from its completion or exit.
    /// This cache controls presentation only; it never authorizes replay.
    pub(crate) fn set_command_provenance(&self, exact: bool, truncated: bool) {
        let exact = exact && !truncated && !self.is_background;
        self.command_replay_is_exact.set(exact);
        let (label, detail) = if truncated {
            (
                "Command report incomplete",
                "The complete command is unavailable. Captured text is for review only.",
            )
        } else {
            (
                "Unverified command text",
                "Best-effort terminal capture. Spacing or wrapping may differ from what the shell ran. Insert the capture to review it before running.",
            )
        };
        if !self.command_source_notice.has_tooltip() {
            install_card_tooltip(&self.command_source_notice, detail);
        } else if self.command_source_notice.text().as_str() != label {
            update_card_tooltip(&self.command_source_notice, Some(detail));
        }
        self.command_source_notice.set_text(label);
        self.command_source_notice.update_property(&[
            gtk4::accessible::Property::Label(label),
            gtk4::accessible::Property::Description(detail),
        ]);
        self.command_source_notice
            .set_visible(!self.is_background && !exact);
        let copy = if exact {
            "Copy command"
        } else {
            "Copy captured text"
        };
        let recall = if exact {
            "Recall command · fill prompt without running"
        } else {
            "Insert captured text for review · fill prompt without running"
        };
        update_card_tooltip(&self.copy_cmd_btn, Some(copy));
        self.copy_cmd_btn
            .update_property(&[gtk4::accessible::Property::Label(copy)]);
        update_card_tooltip(&self.rerun_btn, Some(recall));
        self.rerun_btn
            .update_property(&[gtk4::accessible::Property::Label(recall)]);
    }

    /// Show lifecycle provenance only when the completion is not fully trusted.
    /// Background output has no command completion to qualify.
    pub(crate) fn set_lifecycle(&self, health: BlockLifecycleHealth, notice: Option<&str>) {
        let badge = lifecycle_badge(health).filter(|_| !self.is_background);
        match badge {
            Some(badge) => {
                self.lifecycle_chip.set_text(badge);
                update_card_tooltip(&self.lifecycle_chip, notice);
                self.lifecycle_chip
                    .update_property(&[gtk4::accessible::Property::Label(notice.unwrap_or(badge))]);
                self.lifecycle_chip.set_visible(true);
            }
            None => {
                self.lifecycle_chip.set_visible(false);
                update_card_tooltip(&self.lifecycle_chip, None);
            }
        }
    }

    /// Show (or hide, with `None`) the dim note that this card is not the
    /// command's whole output.
    pub(crate) fn set_output_notice(&self, notice: Option<&str>) {
        match notice {
            Some(notice) => {
                self.output_notice.set_text(notice);
                update_card_tooltip(&self.output_notice, output_notice_tooltip(notice));
                self.output_notice
                    .update_property(&[gtk4::accessible::Property::Label(notice)]);
                self.output_notice.set_visible(true);
            }
            None => {
                self.output_notice.set_visible(false);
                update_card_tooltip(&self.output_notice, None);
            }
        }
    }

    pub(super) fn load_git_context(&self, cwd: Option<&str>, pane: &gtk4::Box, retained: bool) {
        let Some(cwd) = cwd else {
            return;
        };
        let button = self.context_button.downgrade();
        let segments = Rc::downgrade(&self.context_segments);
        super::card_git::request(cwd, pane, self.widget(), retained, move |branch| {
            let (Some(button), Some(segments)) = (button.upgrade(), segments.upgrade()) else {
                return;
            };
            let branch = jterm_core::review_input::safe_inline_display(branch, 512);
            let text = format!("git · {branch}");
            let detail = format!("Branch: {branch}");
            let mut segments = segments.borrow_mut();
            // The constructor adds the same recorded cwd as the first segment.
            segments.insert(1, (text, detail));
            if let Some(child) = button.child() {
                if let Some(label) = child.downcast_ref::<gtk4::Label>() {
                    update_context_summary(label, &segments);
                } else if let Some(chips) = child.downcast_ref::<gtk4::Box>() {
                    let (text, detail) = &segments[1];
                    chips.insert_child_after(
                        &chat_context_chip(text, detail),
                        chips.first_child().as_ref(),
                    );
                }
            }
        });
    }

    /// Native Chat command/result pairing. The VTEs, record identity, actions,
    /// find targets and copy sources are unchanged. Output keeps the full width.
    pub(crate) fn set_chat_layout(&self) {
        if self.widget.has_css_class("chat-pair") {
            return;
        }
        let command = self.command_row.clone();
        self.widget.add_css_class("chat-pair");
        // Independent chips read left to right; all spare width belongs before
        // the actions, keeping the collapse affordance at the trailing edge.
        self.header_row
            .set_spacing(jterm_core::reference_shell::METADATA_GAP as i32);
        self.action_box.set_margin_start(0);
        let mut child = self.header_row.first_child();
        while let Some(widget) = child {
            if widget.has_css_class("block-review-button") {
                widget.set_hexpand(false);
                if let Some(button) = widget.downcast_ref::<gtk4::Button>() {
                    let chips = gtk4::Box::new(
                        Orientation::Horizontal,
                        jterm_core::reference_shell::METADATA_GAP as i32,
                    );
                    chips.add_css_class("chat-context");
                    for (text, detail) in self.context_segments.borrow().iter() {
                        chips.append(&chat_context_chip(text, detail));
                    }
                    button.set_child(Some(&chips));
                }
            }
            child = widget.next_sibling();
        }
        let spacer = gtk4::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        self.header_row
            .insert_child_after(&spacer, self.action_box.prev_sibling().as_ref());
        self.content.remove(&command);
        let result = gtk4::Box::new(Orientation::Vertical, 0);
        result.add_css_class("chat-result");
        result.set_hexpand(true);
        result.set_overflow(gtk4::Overflow::Hidden);
        result.append(&crate::ui::reference_conversation::role_header(
            jterm_core::reference_conversation::Role::Shell,
            "Shell",
            None,
        ));
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
            result.append(&child);
        }
        command.add_css_class("chat-command");
        command.set_halign(gtk4::Align::Start);
        command.set_hexpand(false);
        command.set_margin_start(0);
        command.set_margin_bottom(if self.is_background {
            0
        } else {
            super::chat::COMMAND_GAP_PX
        });
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.command_vte {
            terminal.add_css_class("chat-command-terminal");
            terminal.set_hexpand(false);
            let display = jterm_core::review_input::safe_multiline_display(
                &self.cmd_text,
                jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
            );
            let cols = super::chat::command_columns(&display, terminal.column_count());
            let (cols, rows) = command_grid_size(&display, cols);
            super::command_row::fit(&command, terminal, cols, display);
            terminal.set_size(cols, rows);
        }
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.output_vte {
            terminal.add_css_class("chat-output-terminal");
        }
        #[cfg(forge_shared_terminal)]
        if self.command_document.is_some() {
            // Layout changes keep the document's configured terminal colors.
            command.set_overflow(gtk4::Overflow::Hidden);
        }
        self.content.append(&command);
        self.content.append(&result);
        self.virtualized_height.set(
            self.virtualized_height
                .get()
                .saturating_add(super::chat::card_extra_height(self.is_background)),
        );
    }

    /// Switch this card between the normal and compact densities in place and
    /// return the height its virtualization placeholder must contribute.
    pub(crate) fn set_compact(&self, compact: bool) -> i32 {
        if self.widget.has_css_class("developer-command-card") {
            self.compact.set(compact);
            return self.virtualized_height.get().max(1);
        }
        let previous = self.compact.replace(compact);
        if previous != compact {
            let delta = finished_card_vchrome_px(compact)
                .saturating_sub(finished_card_vchrome_px(previous));
            let height = self.virtualized_height.get().saturating_add(delta).max(1);
            self.virtualized_height.set(height);
            if self.virtualized.get() {
                self.widget.set_height_request(height);
            }
        }
        apply_card_density(&self.widget, compact);
        apply_header_density(&self.header_row, compact);
        self.virtualized_height.get().max(1)
    }

    /// Unmap expensive VTE content while preserving the card's measured height.
    /// Returning the placeholder height lets the caller keep virtualization
    /// metadata synchronized with the actual GTK allocation.
    pub(crate) fn set_virtualized(&self, virtualized: bool) -> i32 {
        self.set_virtualized_with_measurement(virtualized, true)
    }

    /// Density switches already translated the saved height before GTK has
    /// allocated the new margins. Their immediate visibility reconciliation
    /// must not sample the still-old allocation back over that new model.
    pub(crate) fn set_virtualized_preserving_height(&self, virtualized: bool) -> i32 {
        self.set_virtualized_with_measurement(virtualized, false)
    }

    fn set_virtualized_with_measurement(&self, virtualized: bool, measure_allocation: bool) -> i32 {
        if self.virtualized.replace(virtualized) == virtualized {
            return self.virtualized_height.get().max(1);
        }

        if virtualized {
            let allocated = self.widget.height();
            if measure_allocation && allocated > 1 {
                self.virtualized_height.set(allocated);
            }
            let height = self.virtualized_height.get().max(1);
            self.widget.set_height_request(height);
            self.content.set_visible(false);
            height
        } else {
            self.content.set_visible(true);
            self.widget.set_height_request(-1);
            self.virtualized_height.get().max(1)
        }
    }

    /// Adopt a fold-state estimate before GTK allocates the changed contents.
    /// Keep the parked widget and its saved placeholder in the same geometry
    /// as the document; visible cards converge to measured height after layout.
    pub(crate) fn set_placeholder_height(&self, height: i32) -> i32 {
        self.remember_allocated_height(self.presentation_height(height))
    }

    /// Translate an undecorated estimate exactly once at metadata boundaries.
    /// Measured GTK allocations already include these rows and must not pass
    /// through this conversion again.
    pub(crate) fn presentation_height(&self, height: i32) -> i32 {
        if self.widget.has_css_class("chat-pair") {
            height.saturating_add(super::chat::card_extra_height(self.is_background))
        } else {
            height
        }
    }

    /// Save a raw card height, already including Chat chrome when measured.
    pub(crate) fn remember_allocated_height(&self, height: i32) -> i32 {
        let height = height.max(1);
        self.virtualized_height.set(height);
        if self.virtualized.get() {
            self.widget.set_height_request(height);
        }
        height
    }

    /// Whether a pane-level filter is hiding this card.
    pub(crate) fn is_filtered_out(&self) -> bool {
        self.filtered_out.get()
    }

    /// Hide or show this card for a pane-level filter, reporting whether
    /// anything moved.
    ///
    /// Sets the OUTER widget's visibility, which is what makes the card
    /// contribute nothing to the document — a virtualized card still holds a
    /// measured placeholder, and that is the difference between "off-screen"
    /// and "filtered away".
    pub(crate) fn set_filtered_out(&self, filtered_out: bool) -> bool {
        use gtk4::prelude::WidgetExt as _;

        if self.filtered_out.replace(filtered_out) == filtered_out {
            return false;
        }
        self.widget.set_visible(!filtered_out);
        true
    }

    /// Whether this card's output is folded away.
    pub(crate) fn is_collapsed(&self) -> bool {
        use gtk4::prelude::WidgetExt as _;
        // Folding is stored in the summary's own property. Virtualization
        // hides content and pane filtering hides the outer card; neither may
        // turn a folded card into an apparently unfolded one.
        self.collapsed_summary.get_visible()
    }

    /// Fold or unfold this card's output, reporting whether anything moved.
    ///
    /// The pane uses the answer to skip the layout pass entirely when a bulk
    /// collapse found nothing to do.
    pub(crate) fn set_collapsed(&self, collapsed: bool) -> bool {
        if !self.can_collapse {
            return false;
        }
        if self.is_collapsed() == collapsed {
            return false;
        }
        (self.set_collapsed)(collapsed);
        true
    }

    pub(super) fn command_surface(&self) -> Option<super::text_surface::TerminalTextSurface> {
        use super::text_surface::TerminalTextSurface;
        #[cfg(forge_shared_terminal)]
        if let Some(command) = &self.command_document {
            return Some(TerminalTextSurface::Document(command.widget().clone()));
        }
        #[cfg(not(any(test, forge_legacy_renderer)))]
        {
            None
        }
        #[cfg(any(test, forge_legacy_renderer))]
        self.command_vte
            .as_ref()
            .cloned()
            .map(TerminalTextSurface::Native)
    }

    pub(super) fn output_surface(&self) -> super::text_surface::TerminalTextSurface {
        use super::text_surface::TerminalTextSurface;
        #[cfg(forge_shared_terminal)]
        if let Some(output) = &self.output_document {
            return TerminalTextSurface::Document(output.text().widget().clone());
        }
        #[cfg(not(any(test, forge_legacy_renderer)))]
        {
            unreachable!("shared finished output always owns a document")
        }
        #[cfg(any(test, forge_legacy_renderer))]
        TerminalTextSurface::Native(
            self.output_vte
                .as_ref()
                .expect("completed output surface")
                .clone(),
        )
    }

    #[cfg(test)]
    pub(crate) fn output_vte_for_test(&self) -> &vte4::Terminal {
        self.output_vte
            .as_ref()
            .expect("test requires a native output surface")
    }

    #[cfg(forge_shared_terminal)]
    fn refit_output_document_height(&self) -> Option<i32> {
        let width = self.widget.width();
        if !self.content.is_mapped() || width <= 0 {
            return None;
        }
        let output = self.output_document.as_ref()?;
        let page = self
            .widget
            .ancestor(gtk4::ScrolledWindow::static_type())
            .filter(|widget| widget.has_css_class("block-scroll"))
            .and_downcast::<gtk4::ScrolledWindow>()
            .map(|scroll| scroll.vadjustment().page_size());
        output.refit(
            page,
            super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS,
        );
        let (_, height, ..) = self.widget.measure(Orientation::Vertical, width);
        if height > 0 && self.output_document_height.replace(height) != height {
            Some(height)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn command_vte_for_test(&self) -> &vte4::Terminal {
        self.command_vte
            .as_ref()
            .expect("test requires a command card")
    }

    /// What this card's output VTE currently holds — see [`RenderStamp`].
    ///
    /// A find pass records it per surface. If it changes before the pass
    /// navigates, the native search cursor it was stepping from no longer
    /// exists: `vte.reset` at re-feed drops the selection, and a re-window
    /// moves every row. Stepping anyway silently selects the wrong hit while
    /// the counter keeps counting.
    pub(crate) fn render_stamp(&self) -> RenderStamp {
        self.render_stamp.get()
    }

    /// Identity of the latest output render, including equal-stamp re-feeds.
    pub(crate) fn render_revision(&self) -> u64 {
        self.render_stamp.revision()
    }

    /// A queued output replay not yet observed at VTE's contents-change boundary.
    pub(crate) fn pending_render_revision(&self) -> Option<u64> {
        self.render_stamp.pending_revision()
    }

    /// Adopt a new font scale, or defer it if this card is virtualized.
    ///
    /// Ctrl+scroll emits one notch per 0.025, and each notch reached every
    /// retained card. Resetting a VTE's font metrics forces a re-measure and a
    /// `queue_resize`; doing that for cards virtualization has already hidden
    /// buys nothing, because they will be re-measured on their way back in
    /// anyway. Returns whether the scale was applied now.
    pub(crate) fn set_font_scale(&self, scale: f64) -> bool {
        if !self.content.is_mapped() {
            self.pending_font_scale.set(Some(scale));
            return false;
        }
        self.pending_font_scale.set(None);
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.command_vte {
            terminal.set_font_scale(scale);
        }
        #[cfg(forge_shared_terminal)]
        if let Some(command) = &self.command_document {
            command.set_font_scale(scale);
        }
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.output_vte {
            terminal.set_font_scale(scale);
        }
        #[cfg(forge_shared_terminal)]
        if let Some(output) = &self.output_document {
            output.set_font_scale(scale);
        }
        true
    }

    /// Re-fit this block's output to the space the pane currently offers,
    /// returning the card's new height when the geometry actually changed.
    /// Cheap to call on a block whose cap is unchanged, and a no-op for
    /// virtualized cards — those refit through `connect_map` on their way back
    /// into the viewport.
    pub(crate) fn refit_output_to_viewport(&self) -> Option<i32> {
        #[cfg(forge_shared_terminal)]
        if self.output_document.is_some() {
            return self.refit_output_document_height();
        }
        #[cfg(test)]
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = &self.output_vte {
            super::alt_screen::trace_find_render(
                &format!("output-refit-entry stamp={:?}", self.render_stamp()),
                terminal,
            );
        }
        #[cfg(not(any(test, forge_legacy_renderer)))]
        {
            None
        }
        #[cfg(any(test, forge_legacy_renderer))]
        (self.refit_output)().map(|height| {
            if self.widget.has_css_class("chat-pair") {
                height.saturating_add(super::chat::card_extra_height(self.is_background))
            } else {
                height
            }
        })
    }

    /// Scroll this block's top or bottom edge into the outer history canvas.
    pub(crate) fn scroll_to_edge(&self, outer: &gtk4::ScrolledWindow, bottom: bool) {
        schedule_block_edge_scroll(&self.widget, outer, bottom);
    }

    /// Forward wheel events on the output VTE to the outer ScrolledWindow once
    /// the VTE's internal scrollback can't move further in the wheel direction.
    /// Without this the user's scroll "sticks" at a long block's edge: VTE
    /// silently swallows wheels that no longer scroll its own buffer, and the
    /// page never resumes. Closes the perceptual gap with a single-scrollback
    /// VTE pane (terminator/xterm).
    /// `debouncer` records the user's scroll intent for wheel motion this card
    /// hands on to the history — see [`ScrollDebouncer::record_wheel_intent`].
    pub(crate) fn connect_scroll_forwarding(
        &self,
        outer: &gtk4::ScrolledWindow,
        debouncer: &ScrollDebouncer,
    ) {
        let adjustment_for_jump = self.output_scrollbar.adjustment().downgrade();
        let widget_for_jump = self.widget.downgrade();
        let outer_for_jump = outer.downgrade();
        self.jump_bottom_btn.connect_clicked(move |_| {
            let (Some(widget), Some(outer)) = (widget_for_jump.upgrade(), outer_for_jump.upgrade())
            else {
                return;
            };
            if let Some(adj) = adjustment_for_jump.upgrade() {
                let target = (adj.upper() - adj.page_size()).max(adj.lower());
                if target > adj.lower() + f64::EPSILON {
                    adj.set_value(target);
                    return;
                }
            }
            schedule_block_edge_scroll(&widget, &outer, true);
        });

        let command_scroll =
            gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        command_scroll.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let outer_for_command = outer.downgrade();
        let debouncer_for_command = debouncer.clone();
        debouncer.watch_gesture(&command_scroll, outer);
        command_scroll.connect_scroll(move |controller, _dx, dy| {
            let Some(outer_for_command) = outer_for_command.upgrade() else {
                return glib::Propagation::Proceed;
            };
            debouncer_for_command.scroll_wheel(
                &outer_for_command,
                dy,
                scroll_unit_is_surface(controller),
            );
            glib::Propagation::Stop
        });
        if let Some(surface) = self.command_surface() {
            surface.widget().add_controller(command_scroll);
        }

        #[cfg(forge_shared_terminal)]
        if let Some(output) = &self.output_document {
            output.refit(
                Some(outer.vadjustment().page_size()),
                super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS,
            );
            let targets = [output.widget(), self.output_scrollbar.upcast_ref()];
            for target in targets {
                let wheel =
                    gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
                wheel.set_propagation_phase(gtk4::PropagationPhase::Capture);
                debouncer.watch_gesture(&wheel, outer);
                let outer = outer.downgrade();
                let inner = output.adjustment().downgrade();
                let debouncer = debouncer.clone();
                wheel.connect_scroll(move |event, _, dy| {
                    let (Some(outer), Some(inner)) = (outer.upgrade(), inner.upgrade()) else {
                        return glib::Propagation::Proceed;
                    };
                    let surface = scroll_unit_is_surface(event);
                    let remaining = jterm_gtk_view::scroll_finished_output(&inner, dy, surface);
                    if remaining != 0.0 {
                        debouncer.scroll_wheel(&outer, remaining, surface);
                    }
                    glib::Propagation::Stop
                });
                target.add_controller(wheel);
            }
        }

        #[cfg(any(test, forge_legacy_renderer))]
        {
            let Some(output_vte) = &self.output_vte else {
                return;
            };

            let scroll_ctrl =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            // Decide canvas/overflow ownership before VTE can swallow a wheel
            // event even when its fitted output has no private scroll range.
            scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let vte = output_vte.downgrade();
            let outer_for_vte = outer.downgrade();
            let debouncer_for_vte = debouncer.clone();
            debouncer.watch_gesture(&scroll_ctrl, outer);
            scroll_ctrl.connect_scroll(move |controller, _dx, dy| {
                let mut remaining = dy;
                let (Some(vte), Some(outer_for_vte)) = (vte.upgrade(), outer_for_vte.upgrade())
                else {
                    return glib::Propagation::Proceed;
                };
                // The cap is determined only after map/resize. Inspect the actual
                // VTE adjustment on every wheel event rather than trusting a stale
                // construction-time flag.
                let Some(inner_adj) = vte.vadjustment() else {
                    return glib::Propagation::Proceed;
                };
                let at_top = inner_adj.value() <= inner_adj.lower() + f64::EPSILON;
                let at_bottom =
                    inner_adj.value() + inner_adj.page_size() >= inner_adj.upper() - f64::EPSILON;
                if !scroll_unit_is_surface(controller) {
                    // Preserve VTE's native discrete-wheel path inside long output.
                    if (dy < 0.0 && !at_top) || (dy > 0.0 && !at_bottom) {
                        return glib::Propagation::Proceed;
                    }
                } else {
                    remaining =
                        scroll_adjustment_by_input(&inner_adj, dy, true, vte.char_height() as f64);
                    if remaining == 0.0 {
                        return glib::Propagation::Stop;
                    }
                }
                debouncer_for_vte.scroll_wheel(
                    &outer_for_vte,
                    remaining,
                    scroll_unit_is_surface(controller),
                );
                glib::Propagation::Stop
            });
            output_vte.add_controller(scroll_ctrl);

            // Wheeling over the slider itself should move the block it belongs to,
            // not the history behind it. GtkScrollbar would scroll its own
            // adjustment natively, but it stops dead at the ends; capture the event
            // so the same edge hand-off as the VTE applies.
            let scrollbar_scroll =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            scrollbar_scroll.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let vte_for_scrollbar = output_vte.downgrade();
            let outer_for_scrollbar = outer.downgrade();
            let debouncer_for_scrollbar = debouncer.clone();
            debouncer.watch_gesture(&scrollbar_scroll, outer);
            scrollbar_scroll.connect_scroll(move |controller, _dx, dy| {
                let mut remaining = dy;
                let (Some(vte), Some(outer)) =
                    (vte_for_scrollbar.upgrade(), outer_for_scrollbar.upgrade())
                else {
                    return glib::Propagation::Proceed;
                };
                if let Some(inner_adj) = vte.vadjustment() {
                    remaining = scroll_adjustment_by_input(
                        &inner_adj,
                        dy,
                        scroll_unit_is_surface(controller),
                        vte.char_height() as f64,
                    );
                    if remaining == 0.0 {
                        return glib::Propagation::Stop;
                    }
                }
                debouncer_for_scrollbar.scroll_wheel(
                    &outer,
                    remaining,
                    scroll_unit_is_surface(controller),
                );
                glib::Propagation::Stop
            });
            self.output_scrollbar.add_controller(scrollbar_scroll);
        }
    }

    /// Wire the hover quick-action buttons (copy command, copy output, re-run).
    /// Kept separate from construction because handlers need the clipboard, PTY,
    /// and active block, which only the owning `TermView` has.
    pub(super) fn connect_actions(
        &self,
        verified_submission: &super::VerifiedSubmissionCtx,
        config: &Rc<RefCell<Config>>,
        active: &Rc<RefCell<ActiveBlock>>,
        bracketed_paste: &Rc<Cell<bool>>,
    ) {
        // Read-only archive cards have no selection or recall actions.
        install_card_tooltip(
            &self.header_row,
            if self.is_background {
                "Click to select · Shift-click range · Ctrl+Shift-click toggle"
            } else {
                "Click to select · Shift-click range · Ctrl+Shift-click toggle · Enter recalls"
            },
        );
        // Supply the late-bound focus hand-back the filter row needs. Weak on
        // the live block so a card outliving its pane cannot resurrect it.
        {
            let active_for_focus = Rc::downgrade(active);
            let restore: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(active) = active_for_focus.upgrade() {
                    active.borrow().grab_focus();
                }
            });
            *self.restore_live_focus.borrow_mut() = Some(restore);
        }

        let cmd_for_copy = self.cmd_text.clone();
        let copy_is_exact = self.command_replay_is_exact.clone();
        let feedback = ButtonFeedback::new(&self.copy_cmd_btn);
        self.copy_cmd_btn.connect_clicked(move |btn| {
            btn.clipboard().set_text(&cmd_for_copy);
            feedback.flash(
                btn,
                "object-select-symbolic",
                if copy_is_exact.get() {
                    "Command copied"
                } else {
                    "Captured text copied"
                },
            );
        });

        // Copy the FULL output (ANSI stripped), not just the collapsed first-N
        // lines shown in output_buffer before "Show more" is clicked.
        let full_output_for_copy = self.full_output.clone();
        let stripped_output_for_copy = self.stripped_output.clone();
        let feedback = ButtonFeedback::new(&self.copy_output_btn);
        self.copy_output_btn.connect_clicked(move |btn| {
            let text = Self::with_cached_stripped_output(
                &full_output_for_copy,
                &stripped_output_for_copy,
                |s| s.to_string(),
            );
            btn.clipboard().set_text(&text);
            feedback.flash(btn, "object-select-symbolic", "Output copied");
        });

        let verified_submission_for_rerun = verified_submission.clone();
        let config_for_rerun = config.clone();
        let active_for_rerun = Rc::downgrade(active);
        let bracketed_for_rerun = bracketed_paste.clone();
        let cmd_for_rerun = self.cmd_text.clone();
        let recall_is_exact = self.command_replay_is_exact.clone();
        let feedback = ButtonFeedback::new(&self.rerun_btn);
        self.rerun_btn.connect_clicked(move |btn| {
            let suggestion = click_cursor::suggestion_rgb(&config_for_rerun.borrow().palette);
            if verified_submission_for_rerun.try_recall_command(
                &cmd_for_rerun,
                bracketed_for_rerun.get(),
                suggestion,
            ) {
                if let Some(active_for_rerun) = active_for_rerun.upgrade() {
                    active_for_rerun.borrow().grab_focus();
                }
                feedback.flash(
                    btn,
                    "object-select-symbolic",
                    if recall_is_exact.get() {
                        "Command inserted"
                    } else {
                        "Capture inserted; review before running"
                    },
                );
            } else {
                feedback.flash(
                    btn,
                    "dialog-warning-symbolic",
                    "Wait for an editable prompt",
                );
            }
        });
    }
}

// ─── ActiveBlock ──────────────────────────────────────────────────────────────

pub(super) enum ActiveSurface {
    #[cfg(forge_shared_terminal)]
    Shared(Rc<super::shared_active::SharedActiveTerminal>),
    #[cfg(any(test, forge_legacy_renderer))]
    Legacy(Terminal),
}

#[cfg(any(test, forge_legacy_renderer))]
impl ActiveSurface {
    fn legacy_terminal(&self) -> Option<&Terminal> {
        match self {
            ActiveSurface::Legacy(terminal) => Some(terminal),
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(_) => None,
        }
    }
}

/// The live area retains one input-capable terminal across the prompt,
/// running command and fullscreen seats. When a command finishes, its
/// accumulated output (`raw_output`) is snapshotted into a styled FinishedBlock
/// stacked above this card.
pub(crate) struct ActiveBlock {
    pub(crate) widget: gtk4::Box,
    pub(super) surface: ActiveSurface,
    pub(super) developer_header: Option<super::developer_block::RunningHeader>,
    /// Measured wrapper around the live terminal and its unmeasured overlays.
    vte_overlay: gtk4::Overlay,
    /// Sole measured child of the clip: its height IS the live card's height.
    live_spacer: gtk4::Box,
    /// The clip itself; its allocated width is the space the terminal may use.
    live_clip: gtk4::Overlay,
    pub(super) resize_surface: super::resize_presentation::ResizeSurface,
    /// Last applied `(width_px, grid_px, visible_px)`, so a layout pass that
    /// changes nothing does not queue a resize.
    live_geometry: Cell<(i32, i32, i32)>,
    /// High-water row extent of the command in flight. Monotone within one
    /// command so a `\r` progress bar, an `ESC[1A` redraw or a mid-command
    /// `clear` can never make the card shrink under the output already on
    /// screen. `reset_active` — the single funnel every reset path uses —
    /// clears it for the next command.
    live_extent_rows: Rc<Cell<i64>>,
    /// Cursor row this command's output started from. Paired with
    /// `live_extent_rows` so both are re-based by the same reset funnel.
    /// Lowest ring row the prompt drew on, and the highest the cursor has
    /// reached since. Both are `cursor_position()` readings, so they are in
    /// one coordinate system by construction — which the live adjustment is
    /// not, and neither is a literal zero: `vte.reset()` does not rewind
    /// VTE's absolute row counter (`Ring::reset` returns `m_end` unchanged),
    /// so rows keep climbing for the life of the pane.
    live_cursor_origin: Rc<Cell<Option<i64>>>,
    live_cursor_high: Rc<Cell<i64>>,
    /// Set when the app left the alternate screen, cleared by the live VTE's
    /// next `contents-changed`. libvte processes the fed `CSI ? 1049 l` a
    /// frame or more later, so until then its cursor is still the alternate
    /// screen's; a layout that measured it latched that row as the card's
    /// extent and pinned the running card to full height.
    alt_leave_pending: Rc<Cell<bool>>,
    /// `preserve_live_scrollback` as it stands now (`reload_config` writes it).
    /// It decides where the prompt lives inside the live grid, which is what
    /// the compact-card layout has to know: with the default reset the prompt
    /// starts at the top of a freshly cleared screen, so the card can show the
    /// grid's first rows and grow into whatever the shell drew below the input.
    /// When the previous command's output is deliberately kept, the prompt is
    /// at the *bottom* of the ring instead, so the grid stays pinned to the
    /// card exactly as it was before.
    preserve_live_scrollback: Cell<bool>,
    /// Pass-through, non-measuring surface for small live widgets that should
    /// inhabit the running terminal without changing its grid.  The live VTE
    /// remains the overlay's measured child, and the scrollbar is stacked
    /// above this surface so an organism can never make it unreachable.
    pub(crate) live_organism_surface: gtk4::Fixed,
    /// Probe-addressed Kitty image layer used by Unified mode. Added before
    /// the organism surface so inline assistant UI always remains readable.
    /// Hidden in Block mode, whose images move into finished cards instead.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) unified_image_surface: gtk4::Fixed,
    /// Pass-through, non-measuring chrome overlay used only by Unified mode.
    /// It exists (hidden) in Block mode so the widget tree stays mode-neutral.
    pub(crate) unified_chrome_surface: gtk4::DrawingArea,
    /// Scrolls the live terminal's own buffer from a gutter at the card edge.
    /// The gutter is reserved before scrollback exists to keep the PTY grid stable.
    pub(crate) live_scrollbar: gtk4::Scrollbar,
    /// The feature-level visibility requested by the organism runtime.  Alt
    /// screen temporarily overrides it without losing the requested state.
    live_organism_visible: Cell<bool>,
    live_organism_alt_screen: Cell<bool>,
    /// Raw output bytes accumulated during CollectingOutput (anvil's
    /// `out_buf`). Engine-owned shared state constructed in `TermView::new`:
    /// the reader engine appends, clears, and snapshots it directly; this
    /// clone exists only so live-find can read a bounded prefix
    /// ([`Self::output_text_prefix`]).
    raw_output: Rc<RefCell<BoundedByteRing>>,
}

/// GTK4 allocates a widget's CSS box but reports content coordinates.
/// Reserve those insets once in the enclosing clip and grid request. Otherwise
/// the final row extends past a clip sized only as `rows * char_height`.
#[allow(deprecated)] // GTK4 has no replacement getters for the computed CSS box.
pub(super) fn terminal_vertical_insets(widget: &impl IsA<gtk4::Widget>) -> i32 {
    let style = widget.style_context();
    let padding = style.padding();
    let border = style.border();
    let margin = style.margin();
    (i32::from(padding.top())
        + i32::from(padding.bottom())
        + i32::from(border.top())
        + i32::from(border.bottom())
        + i32::from(margin.top())
        + i32::from(margin.bottom())
        + widget.margin_top()
        + widget.margin_bottom())
    .max(0)
}

// Keep the grid stable when the scrollbar starts painting. In an unusually
// narrow split, give the available width to the terminal's minimum grid.
fn live_width_budget(clip: i32, minimum: i32, gutter: i32) -> (i32, i32) {
    let clip = clip.max(0);
    let gutter = gutter.max(0);
    if clip.saturating_sub(gutter) >= minimum.max(1) {
        (clip - gutter, gutter)
    } else {
        // Below the space for one native minimum terminal plus the scrollbar,
        // prioritize the terminal. Its native minimum cells may be clipped by
        // live_clip, but its request must not retain a previous wide grid.
        (clip, 0)
    }
}

fn set_live_scrollbar_interactive(scrollbar: &gtk4::Scrollbar, interactive: bool) {
    scrollbar.set_opacity(if interactive { 1.0 } else { 0.0 });
    scrollbar.set_can_target(interactive);
    scrollbar.set_can_focus(interactive);
    scrollbar.update_state(&[gtk4::accessible::State::Hidden(!interactive)]);
}

#[cfg(any(test, forge_legacy_renderer))]
fn sync_live_scrollbar_visibility(
    vte: &Terminal,
    scrollbar: &gtk4::Scrollbar,
    clip: &gtk4::Overlay,
    overflows: bool,
) -> i32 {
    if vte.has_css_class("chat-live-terminal") || vte.has_css_class("docked-live-terminal") {
        scrollbar.set_visible(true);
        let natural = scrollbar.measure(Orientation::Horizontal, -1).1;
        let minimum = vte.measure(Orientation::Horizontal, -1).0;
        let (_, gutter) = live_width_budget(clip.width(), minimum, natural);
        let interactive = overflows && gutter > 0;
        set_live_scrollbar_interactive(scrollbar, interactive);
        gutter
    } else {
        scrollbar.set_visible(overflows);
        0
    }
}

fn live_rows_height_px(cell_h: i32, rows: i64, insets: i32) -> i32 {
    (rows.clamp(1, i32::MAX as i64) as i32)
        .saturating_mul(cell_h.max(1))
        .saturating_add(insets.max(0))
}

/// One word for a record whose lifecycle is not fully trusted, or `None` when
/// it is. Block's card chip and Unified's status line share this vocabulary.
pub(super) fn lifecycle_badge(health: super::BlockLifecycleHealth) -> Option<&'static str> {
    match health {
        super::BlockLifecycleHealth::Healthy => None,
        super::BlockLifecycleHealth::Recovered => Some("recovered"),
        super::BlockLifecycleHealth::Degraded => Some("inferred"),
        super::BlockLifecycleHealth::Incomplete => Some("incomplete"),
    }
}

impl ActiveBlock {
    /// `pub(super)`: only `TermView::new` constructs the live block, and the
    /// ring parameter's type is itself private to `block_view`.
    pub(super) fn new(
        config: &Config,
        raw_output: Rc<RefCell<BoundedByteRing>>,
        #[cfg(forge_shared_terminal)] shared_active: Option<
            Rc<super::shared_active::SharedActiveTerminal>,
        >,
    ) -> Self {
        let widget = gtk4::Box::new(Orientation::Vertical, 0);
        widget.add_css_class("block-active");
        if config.block_compact {
            widget.add_css_class("block-compact");
        }
        // focusable(false) keeps the holder Box from being a focus target, but we
        // must NOT set can_focus(false): in GTK4 that blocks all descendants
        // (including active_vte) from ever receiving focus.
        widget.set_focusable(false);
        widget.set_hexpand(true);
        // The outer block document owns vertical expansion. The live surface is
        // explicitly sized compact/full by block_view; keeping it non-expanding
        // prevents GTK from adding document slack to its grid.
        widget.set_vexpand(false);

        let developer_header = if matches!(config.terminal_mode, crate::config::TerminalMode::Block)
        {
            let header = super::developer_block::RunningHeader::new();
            widget.prepend(&header.root);
            Some(header)
        } else {
            None
        };
        #[cfg(any(test, forge_legacy_renderer))]
        let create_legacy = || {
            let terminal = create_active_terminal(config);
            terminal.set_hexpand(true);
            terminal.set_vexpand(false);
            terminal
        };
        #[cfg(not(any(test, forge_legacy_renderer)))]
        let surface = ActiveSurface::Shared(shared_active.expect("shared active terminal"));
        #[cfg(all(forge_shared_terminal, any(test, forge_legacy_renderer)))]
        let surface = match shared_active {
            Some(terminal) => ActiveSurface::Shared(terminal),
            None => ActiveSurface::Legacy(create_legacy()),
        };
        #[cfg(not(forge_shared_terminal))]
        let surface = ActiveSurface::Legacy(create_legacy());

        let vte_overlay = gtk4::Overlay::new();
        vte_overlay.set_hexpand(true);
        vte_overlay.set_vexpand(false);
        match &surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => vte_overlay.set_child(Some(&terminal.widget)),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => vte_overlay.set_child(Some(terminal)),
        }

        let live_organism_surface = gtk4::Fixed::new();
        live_organism_surface.set_hexpand(true);
        live_organism_surface.set_vexpand(true);
        live_organism_surface.set_halign(gtk4::Align::Fill);
        live_organism_surface.set_valign(gtk4::Align::Fill);
        live_organism_surface.set_overflow(gtk4::Overflow::Hidden);
        live_organism_surface.set_can_target(false);
        live_organism_surface.set_focusable(false);
        live_organism_surface.set_visible(false);

        #[cfg(any(test, forge_legacy_renderer))]
        let unified_image_surface = {
            let unified_image_surface = gtk4::Fixed::new();
            unified_image_surface.set_hexpand(true);
            unified_image_surface.set_vexpand(true);
            unified_image_surface.set_halign(gtk4::Align::Fill);
            unified_image_surface.set_valign(gtk4::Align::Fill);
            unified_image_surface.set_overflow(gtk4::Overflow::Hidden);
            unified_image_surface.set_can_target(false);
            unified_image_surface.set_focusable(false);
            unified_image_surface.set_visible(false);
            // Paint above terminal cells but below the organism and chrome. The
            // insertion order is load-bearing: Unified's organism has no other
            // body surface and must never be silently covered by a large image.
            vte_overlay.add_overlay(&unified_image_surface);
            vte_overlay.set_measure_overlay(&unified_image_surface, false);
            vte_overlay.set_clip_overlay(&unified_image_surface, true);
            unified_image_surface
        };

        vte_overlay.add_overlay(&live_organism_surface);
        vte_overlay.set_measure_overlay(&live_organism_surface, false);
        vte_overlay.set_clip_overlay(&live_organism_surface, true);

        let unified_chrome_surface = {
            let unified_chrome_surface = gtk4::DrawingArea::new();
            unified_chrome_surface.set_hexpand(true);
            unified_chrome_surface.set_vexpand(true);
            unified_chrome_surface.set_halign(gtk4::Align::Fill);
            unified_chrome_surface.set_valign(gtk4::Align::Fill);
            unified_chrome_surface.set_can_target(false);
            unified_chrome_surface.set_focusable(false);
            unified_chrome_surface.set_visible(false);
            vte_overlay.add_overlay(&unified_chrome_surface);
            vte_overlay.set_measure_overlay(&unified_chrome_surface, false);
            vte_overlay.set_clip_overlay(&unified_chrome_surface, true);
            unified_chrome_surface
        };

        let adjustment = match &surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => Some(terminal.scrollback().clone()),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.vadjustment(),
        };
        let live_scrollbar = gtk4::Scrollbar::new(Orientation::Vertical, adjustment.as_ref());
        live_scrollbar.add_css_class("block-output-scrollbar");
        live_scrollbar.set_tooltip_text(Some(if config.terminal_mode.is_unified() {
            "Scroll terminal history"
        } else {
            "Scroll within the running output"
        }));
        live_scrollbar.set_halign(gtk4::Align::End);
        live_scrollbar.set_visible(false);
        #[cfg(forge_shared_terminal)]
        if matches!(&surface, ActiveSurface::Shared(_)) {
            // Let GTK resolve the rail's themed width before the first grid fit.
            live_scrollbar.set_visible(true);
            set_live_scrollbar_interactive(&live_scrollbar, false);
        }
        // Add the scrollbar last: GTK paints later overlays above earlier ones.

        // ── Live card clip ────────────────────────────────────────────────
        // The card is only as tall as the running command's output so far, but
        // the terminal underneath keeps the FULL viewport grid: that is the
        // winsize the child was told about (`pty_grid_size`), and anything that
        // addresses rows absolutely — `top`, `watch`, any repaint that clears
        // the screen without switching to the alternate one — would otherwise
        // be drawing into a grid too short to hold it.
        //
        // GTK derives the grid from the VTE's *allocation*: `set_size` cannot
        // hold a taller grid than the space the parent hands out (measured — an
        // explicit `set_size(200, 50)` reverted on the next reallocation), and
        // neither a ScrolledWindow/Viewport nor a plain non-FILL overlay child
        // keeps them apart (both squeeze the terminal to the visible height).
        // `gtk4::Fixed` does: it allocates each child the size the child asked
        // for, whatever height the Fixed itself has. Riding it as a non-measured
        // overlay above a spacer means the card measures the spacer alone while
        // the terminal keeps every row, and `Overflow::Hidden` clips the rows
        // below the card — for input as well as for paint. Both dimensions of
        // the child's size request are required: inside a Fixed a `-1` collapses
        // the child to its minimum (the same recipe the organism surface uses).
        let live_spacer = gtk4::Box::new(Orientation::Vertical, 0);
        live_spacer.set_hexpand(true);
        live_spacer.set_vexpand(false);
        let live_surface = super::resize_presentation::ResizeSurface::new();
        live_surface.set_overflow(gtk4::Overflow::Hidden);
        live_surface.set_halign(gtk4::Align::Fill);
        live_surface.set_valign(gtk4::Align::Fill);
        live_surface.put(&vte_overlay, 0.0, 0.0);
        let live_clip = gtk4::Overlay::new();
        live_clip.set_hexpand(true);
        live_clip.set_vexpand(false);
        live_clip.set_overflow(gtk4::Overflow::Hidden);
        live_clip.set_child(Some(&live_spacer));
        live_clip.add_overlay(&live_surface);
        live_clip.set_measure_overlay(&live_surface, false);
        live_clip.set_clip_overlay(&live_surface, true);
        // The rail follows the visible card height. The terminal's allocation
        // and any retained resize frame are clipped inside the gutter.
        live_clip.add_overlay(&live_scrollbar);
        widget.append(&live_clip);
        // Same adjustment-driven visibility as the finished-block scrollbar:
        // the adjustment is the one place that always knows whether the live
        // buffer has scrolled past the viewport.
        #[cfg(any(test, forge_legacy_renderer))]
        if let (Some(adj), Some(terminal)) = (&adjustment, surface.legacy_terminal()) {
            let scrollbar = live_scrollbar.downgrade();
            let terminal = terminal.downgrade();
            let clip = live_clip.downgrade();
            let sync_visibility = move |adj: &gtk4::Adjustment| {
                let (Some(scrollbar), Some(terminal), Some(clip)) =
                    (scrollbar.upgrade(), terminal.upgrade(), clip.upgrade())
                else {
                    return;
                };
                let overflows = adj.upper() - adj.lower() > adj.page_size() + f64::EPSILON;
                sync_live_scrollbar_visibility(&terminal, &scrollbar, &clip, overflows);
            };
            sync_visibility(adj);
            adj.connect_changed(sync_visibility);
        }

        // `realize` is too early: the VTE's IM context does not have a mapped
        // surface yet. Taking logical focus there can suppress the real
        // focus-in fcitx/ibus need. `map` is the first valid point to focus.
        #[cfg(any(test, forge_legacy_renderer))]
        if let Some(terminal) = surface.legacy_terminal() {
            let first_map = Cell::new(true);
            terminal.connect_map(move |terminal| {
                if !(terminal.has_css_class("chat-live-terminal")
                    || terminal.has_css_class("docked-live-terminal"))
                    || first_map.replace(false)
                {
                    crate::terminal::focus_terminal_without_viewport_reveal(terminal);
                }
            });
        }

        ActiveBlock {
            widget,
            surface,
            developer_header,
            vte_overlay,
            live_spacer,
            live_clip,
            resize_surface: live_surface,
            live_geometry: Cell::new((0, 0, 0)),
            live_extent_rows: Rc::new(Cell::new(0)),
            live_cursor_origin: Rc::new(Cell::new(None)),
            live_cursor_high: Rc::new(Cell::new(0)),
            alt_leave_pending: Rc::new(Cell::new(false)),
            preserve_live_scrollback: Cell::new(config.preserve_live_scrollback),
            live_organism_surface,
            #[cfg(any(test, forge_legacy_renderer))]
            unified_image_surface,
            unified_chrome_surface,
            live_scrollbar,
            live_organism_visible: Cell::new(false),
            live_organism_alt_screen: Cell::new(false),
            raw_output,
        }
    }

    /// Return at most `max_bytes` from the live capture for bounded main-thread
    /// consumers such as incremental find. Raw PTY bytes may not be valid UTF-8;
    /// lossy conversion keeps the returned String safe even when the byte budget
    /// ends in the middle of a code point.
    pub(crate) fn output_text_prefix(&self, max_bytes: usize) -> (String, bool) {
        let mut raw = self.raw_output.borrow_mut();
        if raw.is_empty() {
            return (String::new(), false);
        }
        let bytes = raw.make_contiguous();
        let end = bytes.len().min(max_bytes);
        (
            String::from_utf8_lossy(&bytes[..end]).into_owned(),
            end < bytes.len(),
        )
    }

    #[cfg(test)]
    pub(super) fn new_legacy(config: &Config, raw_output: Rc<RefCell<BoundedByteRing>>) -> Self {
        Self::new(
            config,
            raw_output,
            #[cfg(forge_shared_terminal)]
            None,
        )
    }

    #[cfg(any(test, forge_legacy_renderer))]
    pub(super) fn legacy_terminal(&self) -> Option<&Terminal> {
        self.surface.legacy_terminal()
    }

    #[cfg(any(test, forge_legacy_renderer))]
    pub(super) fn legacy_surface(&self) -> &Terminal {
        self.legacy_terminal().expect("legacy live terminal")
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn shared_active(&self) -> Option<&Rc<super::shared_active::SharedActiveTerminal>> {
        match &self.surface {
            ActiveSurface::Shared(terminal) => Some(terminal),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(_) => None,
        }
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn layout_shared_active(
        &self,
        terminal: &super::shared_active::SharedActiveTerminal,
        viewport_width: i32,
        viewport_height: i32,
        state: BlockState,
        composer_docked: bool,
    ) -> Option<(u16, u16)> {
        if viewport_width <= 1 || viewport_height <= 1 || !self.widget.is_mapped() {
            return None;
        }
        let (left, top, cell_width, cell_height) = terminal.cell_metrics();
        // The history insertion slot stays allocated while the visible
        // surface moves. The clip also excludes the padding around Block's
        // input seat, so its allocation sets the right edge of the grid.
        let width = self
            .widget
            .width()
            .min(self.live_clip.width())
            .min(viewport_width);
        if width <= 1 {
            return None;
        }
        // A standalone alternate screen has neither history nor a command
        // header. Inline agents retain the primary grid for temporary views.
        let fullscreen = self.developer_header.is_some()
            && state == BlockState::AltScreen
            && !terminal.direct_cli
            && !self.widget.has_css_class("block-alt-keeps-dock");
        let reserved = if fullscreen {
            0
        } else {
            self.live_scrollbar.measure(Orientation::Horizontal, -1).1
        };
        let (width, gutter) = live_width_budget(width, left * 2 + cell_width, reserved);
        self.resize_surface.set_margin_end(gutter);
        let rail = terminal.scrollback();
        let scrollable =
            gutter > 0 && rail.upper() - rail.lower() > rail.page_size() + f64::EPSILON;
        set_live_scrollbar_interactive(&self.live_scrollbar, scrollable);
        let full_grid = matches!(
            state,
            BlockState::Idle | BlockState::RawFallback | BlockState::AltScreen
        );
        let chat_grid = full_grid && terminal.screen().has_css_class("chat-live-terminal");
        let chrome = if fullscreen || chat_grid {
            // The full grid must fit inside the card and transcript. Otherwise
            // following the tail scrolls the first row above the pointer's
            // hit area. Use fixed CSS, never the dock's previous allocation.
            terminal_vertical_insets(&self.widget)
                + self
                    .widget
                    .parent()
                    .as_ref()
                    .map_or(0, terminal_vertical_insets)
        } else if self.developer_header.is_some() {
            super::developer_block::HEADER_HEIGHT + 2
        } else {
            0
        };
        let available = viewport_height.saturating_sub(chrome).max(1);
        let grid = terminal.fit_grid(width, available, fullscreen);
        let rows = i64::from(grid.1);
        let visible_rows = if full_grid || self.preserve_live_scrollback() {
            rows
        } else if matches!(
            state,
            BlockState::CollectingOutput | BlockState::PostCommand
        ) {
            let extent = self
                .live_extent_rows
                .get()
                .max(i64::from(terminal.drawn_rows()));
            self.live_extent_rows.set(extent);
            extent.clamp(1, rows)
        } else if composer_docked {
            super::chat::composer_rows(1, i64::from(terminal.drawn_rows()), rows)
        } else {
            i64::from(terminal.drawn_rows()).clamp(1, rows)
        };
        let (grid_height, mut visible_height) = if fullscreen {
            (available, available)
        } else {
            (
                live_rows_height_px(cell_height, rows, top * 2),
                live_rows_height_px(cell_height, visible_rows, top * 2),
            )
        };
        if matches!(
            state,
            BlockState::CollectingOutput | BlockState::PostCommand
        ) {
            // GTK paragraphs using fallback fonts can be taller than the PTY
            // cell. Give them room inside the scrollable card without sending
            // the child a different winsize during a repaint.
            visible_height = visible_height.max(terminal.rendered_rows_height(visible_rows));
        }
        let geometry = (width, grid_height.max(visible_height), visible_height);
        if self.live_geometry.replace(geometry) != geometry {
            self.vte_overlay.set_size_request(geometry.0, geometry.1);
            self.live_spacer.set_height_request(geometry.2);
        }
        Some(grid)
    }

    pub(super) fn surface_adjustment(&self) -> Option<gtk4::Adjustment> {
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => Some(terminal.scrollback().clone()),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.vadjustment(),
        }
    }

    pub(super) fn focus_widget(&self) -> gtk4::Widget {
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => terminal.screen().clone().upcast(),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.clone().upcast(),
        }
    }

    /// The column count the live terminal is wrapping at — the single source of truth
    /// for pre-wrapping finished blocks so they align with what the user watched.
    pub(crate) fn grid_cols(&self) -> usize {
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => usize::from(terminal.grid_size().0).max(20),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.column_count().max(20) as usize,
        }
    }

    /// Give the live terminal a `grid_rows`-tall grid and show `visible_rows`
    /// of it.
    ///
    /// The two are equal everywhere except while a command is running, where the
    /// card grows with the output and the grid stays a full viewport (see the
    /// clip construction in [`ActiveBlock::new`]). Returns whether anything
    /// changed, so callers can skip follow-up work on a no-op layout pass.
    ///
    /// The width comes from the clip's own allocation — inside a `gtk4::Fixed`
    /// the terminal is allocated exactly what it requests, so it cannot pick up
    /// the pane width by expanding. Before the first allocation there is no
    /// width to hand out and the request is left alone; the next layout pass
    /// (contents, adjustment or resize tick) applies it.
    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn set_live_geometry(&self, cell_h: i32, grid_rows: i64, visible_rows: i64) -> bool {
        let cell_h = cell_h.max(1);
        let grid_rows = grid_rows.max(1);
        let visible_rows = visible_rows.clamp(1, grid_rows);
        let clip_width = self.live_clip.width();
        // Chat moves this one native surface between two differently inset
        // seats. The retained history anchor stays allocated in both states;
        // its horizontal chrome is invariant. Use the narrower actual content
        // width so Enter never reflows the physical grid, and never expand the
        // terminal beyond either real viewport. True window resizes reallocate
        // that anchor and therefore still change the grid normally.
        let terminal = self.legacy_surface();
        let clip_width = if terminal.has_css_class("chat-live-terminal") && self.widget.width() > 0
        {
            clip_width.min(self.widget.width())
        } else {
            clip_width
        };
        let gutter = if terminal.has_css_class("chat-live-terminal")
            || terminal.has_css_class("docked-live-terminal")
        {
            let overflows = terminal
                .vadjustment()
                .is_some_and(|adj| adj.upper() - adj.lower() > adj.page_size() + f64::EPSILON);
            // GTK's native natural width includes the current theme's CSS
            // margins; no fixed pixel constant or font-dependent guess.
            sync_live_scrollbar_visibility(
                terminal,
                &self.live_scrollbar,
                &self.live_clip,
                overflows,
            )
        } else {
            0
        };
        let width_px = clip_width.saturating_sub(gutter).max(0);
        self.resize_surface.set_margin_end(gutter);
        let insets = terminal_vertical_insets(terminal);
        let visible_px = live_rows_height_px(cell_h, visible_rows, insets);
        if width_px <= 0 {
            // Before the first allocation there is no width to hand out, but
            // the card height does not depend on one and the caller has already
            // moved the holder's request: leave the two in step.
            self.live_spacer.set_height_request(visible_px);
            return false;
        }
        // Ask for a sliver more than the grid needs. The terminal takes its row
        // count from the allocation, and a container that hands back a pixel or
        // two less than requested would cost a whole row; anything under one
        // cell cannot add one.
        let grid_px = live_rows_height_px(cell_h, grid_rows, insets).saturating_add(cell_h - 1);
        let geometry = (width_px, grid_px, visible_px);
        if self.live_geometry.get() == geometry {
            return false;
        }
        self.live_geometry.set(geometry);
        self.vte_overlay.set_size_request(width_px, grid_px);
        self.live_spacer.set_height_request(visible_px);
        true
    }

    #[cfg(test)]
    pub(super) fn test_tiny_chat_allocations(&self) -> Vec<serde_json::Value> {
        let original = (self.live_clip.width(), self.live_clip.height());
        let rows = self.legacy_surface().row_count();
        let cell = self.legacy_surface().char_height() as i32;
        let visible_rows = (original.1 / cell).max(1) as i64;
        let wide_columns = self.legacy_surface().column_count();
        let minimum = self.legacy_surface().measure(Orientation::Horizontal, -1).0;
        let mut reports = Vec::new();
        // Drive GTK's actual child allocation directly: a normal toplevel may
        // enforce a larger minimum, which would make a tiny-window test vacuous.
        // Do not pump the parent frame clock while exercising these allocations.
        for width in [1, 10, 17, original.0] {
            self.live_clip.allocate(width, original.1, -1, None);
            self.set_live_geometry(cell, rows, visible_rows);
            self.live_clip.queue_allocate();
            self.live_clip.allocate(width, original.1, -1, None);
            assert_eq!(self.live_clip.width(), width);
            let natural = self.live_scrollbar.measure(Orientation::Horizontal, -1).1;
            let (requested, gutter) = live_width_budget(width, minimum, natural);
            assert_eq!(self.vte_overlay.width_request(), requested);
            assert_eq!(self.live_geometry.get().0, requested);
            let bounds = self
                .legacy_surface()
                .compute_bounds(&self.live_clip)
                .unwrap();
            assert!(bounds.width() <= requested.max(minimum) as f32 + 1e-6);
            assert!(self.legacy_surface().column_count() > 0);
            if gutter == 0 {
                assert_eq!(self.live_scrollbar.opacity(), 0.0);
                assert!(!self.live_scrollbar.can_target());
                assert!(!self.live_scrollbar.can_focus());
                assert!(!self.live_scrollbar.grab_focus());
                assert!(self.legacy_surface().column_count() < wide_columns);
                assert_eq!(self.live_clip.overflow(), gtk4::Overflow::Hidden);
            } else {
                assert_eq!(width, original.0);
                assert_eq!(self.legacy_surface().column_count(), wide_columns);
            }
            reports.push(serde_json::json!({
                "clip_width": self.live_clip.width(), "request": requested,
                "native_width": bounds.width(), "native_minimum": minimum,
                "columns": self.legacy_surface().column_count(), "gutter": gutter,
                "scope": "direct GTK child allocation; partial cells clipped at tiny widths"
            }));
        }
        // Fresh non-Chat widgets retain the pre-existing overlay visibility
        // policy. No Chat state or font assumptions enter this assertion.
        let plain = Terminal::new();
        let bar = gtk4::Scrollbar::new(Orientation::Vertical, None::<&gtk4::Adjustment>);
        let clip = gtk4::Overlay::new();
        for shown in [false, true, false] {
            assert_eq!(
                sync_live_scrollbar_visibility(&plain, &bar, &clip, shown),
                0
            );
            assert_eq!(bar.is_visible(), shown);
            assert_eq!(bar.opacity(), 1.0);
            assert!(bar.can_target() && bar.can_focus());
        }
        reports
    }

    /// The measured live card. The frame-clock resize tick watches its width:
    /// the terminal is sized by an explicit request now and cannot follow the
    /// pane on its own.
    pub(crate) fn live_clip(&self) -> gtk4::Overlay {
        self.live_clip.clone()
    }

    /// Whether the live surface keeps the previous command's scrollback at the
    /// prompt. Read by `block_layout_active_surface`; written by
    /// `TermView::reload_config` so a runtime config change is not stale here.
    pub(crate) fn preserve_live_scrollback(&self) -> bool {
        self.preserve_live_scrollback.get()
    }

    pub(crate) fn set_preserve_live_scrollback(&self, preserve: bool) {
        self.preserve_live_scrollback.set(preserve);
    }

    /// Shared high-water extent, cloned into `block_layout_active_surface`.
    pub(crate) fn live_extent_rows(&self) -> Rc<Cell<i64>> {
        self.live_extent_rows.clone()
    }

    /// Shared measurement origin, cloned into `block_layout_active_surface`.
    pub(crate) fn live_cursor_origin(&self) -> Rc<Cell<Option<i64>>> {
        self.live_cursor_origin.clone()
    }

    pub(crate) fn live_cursor_high(&self) -> Rc<Cell<i64>> {
        self.live_cursor_high.clone()
    }

    /// See the field; cloned into `block_layout_active_surface` and the live
    /// VTE's `contents-changed` handler.
    pub(crate) fn alt_leave_pending(&self) -> Rc<Cell<bool>> {
        self.alt_leave_pending.clone()
    }

    /// Height of the live card in pixels — the part of the grid the user can
    /// see. Live widgets positioned over the terminal (the organism) must stay
    /// inside it or they are clipped away.
    pub(crate) fn live_visible_height_px(&self) -> i32 {
        let (_, _, visible) = self.live_geometry.get();
        if visible > 0 {
            visible
        } else {
            self.live_surface_size().1
        }
    }

    pub(super) fn live_surface_size(&self) -> (i32, i32) {
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => (
                terminal.widget.width().max(0),
                terminal.widget.height().max(0),
            ),
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => (terminal.width().max(0), terminal.height().max(0)),
        }
    }

    pub(super) fn live_cell_size(&self) -> (i32, i32) {
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => {
                let (_, _, width, height) = terminal.cell_metrics();
                (width, height)
            }
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => {
                (terminal.char_width() as i32, terminal.char_height() as i32)
            }
        }
    }

    #[cfg(forge_shared_terminal)]
    pub(super) fn shared_organism_rect_is_blank(
        &self,
        terminal: &super::shared_active::SharedActiveTerminal,
        x: f64,
        y: f64,
        width: i32,
        height: i32,
    ) -> bool {
        if y + f64::from(height) > f64::from(self.live_visible_height_px()) {
            return false;
        }
        terminal.embedded().painted_primary_rect_is_blank(
            &self.vte_overlay,
            gtk4::graphene::Rect::new(x as f32, y as f32, width as f32, height as f32),
        )
    }

    /// Reset the live VTE for the next prompt (anvil block.rs:1028-1044). `reset`
    /// acts immediately, but already-queued feed() bytes are processed async, so the
    /// in-stream clear (fed after them) wipes stale output in the correct order.
    ///
    /// `preserve_scrollback`: when true, keep the VTE's buffer + scrollback intact
    /// (SGR state is soft-reset). When false (the default), finished blocks
    /// remain the sole historical surface and the compact live cell shows only
    /// the current prompt.
    ///
    /// Deliberately does NOT touch the `raw_output` ring: that is engine-owned
    /// state, cleared explicitly by the reader engine around this reset (see
    /// `RenderBackend::reset_active_surface`).
    pub(crate) fn reset_active(&self, preserve_scrollback: bool) {
        // A new command starts a new card: forget how far the last one grew,
        // and the row its predecessor grew from.
        self.live_extent_rows.set(0);
        // Forget where the last card began. The next one re-latches its origin
        // from the prompt's own cursor samples; nothing here can name a row in
        // that coordinate system yet, because the bytes below are applied
        // asynchronously.
        self.live_cursor_origin.set(None);
        self.live_cursor_high.set(0);
        self.alt_leave_pending.set(false);
        match &self.surface {
            #[cfg(forge_shared_terminal)]
            ActiveSurface::Shared(terminal) => {
                terminal.output().reset_prompt(preserve_scrollback);
            }
            #[cfg(any(test, forge_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => {
                if preserve_scrollback {
                    terminal.feed(b"\x1b[0m");
                } else {
                    terminal.reset(true, true);
                    terminal.feed(b"\x1b[H\x1b[2J\x1b[3J");
                }
            }
        }
    }

    pub(crate) fn widget(&self) -> &gtk4::Box {
        &self.widget
    }

    /// Switch the live input cell's density. Unified's holder carries
    /// `block-fullscreen` instead and is left alone by its caller.
    pub(crate) fn set_compact(&self, compact: bool) {
        if compact {
            self.widget.add_css_class("block-compact");
        } else {
            self.widget.remove_css_class("block-compact");
        }
    }

    pub(crate) fn grab_focus(&self) {
        self.focus_widget().grab_focus();
    }

    pub(crate) fn set_live_organism_visible(&self, visible: bool) {
        self.live_organism_visible.set(visible);
        self.sync_live_organism_visibility();
    }

    pub(crate) fn set_live_organism_alt_screen(&self, alt_screen: bool) {
        let (desired, alt_screen) =
            live_organism_alt_transition(self.live_organism_visible.get(), alt_screen);
        self.live_organism_visible.set(desired);
        self.live_organism_alt_screen.set(alt_screen);
        self.sync_live_organism_visibility();
    }

    pub(crate) fn live_organism_alt_screen(&self) -> bool {
        self.live_organism_alt_screen.get()
    }

    fn sync_live_organism_visibility(&self) {
        self.live_organism_surface
            .set_visible(live_organism_is_visible(
                self.live_organism_visible.get(),
                self.live_organism_alt_screen.get(),
            ));
    }
}

fn live_organism_alt_transition(desired: bool, entering: bool) -> (bool, bool) {
    if entering {
        // Never let rmcup synchronously resurrect pre-TUI coordinates. Exit
        // only removes the override; a later measured heartbeat opts in again.
        (false, true)
    } else {
        (desired, false)
    }
}

fn live_organism_is_visible(desired: bool, alt_screen: bool) -> bool {
    desired && !alt_screen
}

// ─── TermView state machine ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BlockState {
    /// Waiting for first PromptStart or any bytes
    Idle,
    /// Between PromptStart and PromptEnd — collecting prompt text
    CollectingPrompt,
    /// Between PromptEnd and CommandStart — user is typing
    AwaitingCommand,
    /// Between CommandStart and CommandEnd — collecting output
    CollectingOutput,
    /// Inside full-screen app (vim/less/etc.)
    AltScreen,
    /// Between CommandEnd and next PromptStart — still collecting late output
    PostCommand,
    /// Shell has no OSC-133 integration: route all bytes to the raw VTE so output
    /// is never dropped. Entered from Idle when output arrives but no FTCS event
    /// has been seen within the startup grace window. Recovered to block mode if a
    /// PromptStart ever arrives (late-loading integration).
    RawFallback,
}

#[cfg(test)]
mod tests {
    #[cfg(forge_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_headings_keep_bounded_source_without_a_vte_fallback() {
        use gtk4::prelude::*;

        gtk4::init().expect("GTK display");
        let commands = [
            "  printf 'spacing'  ".to_owned(),
            "printf '中文\n🙂'".to_owned(),
            "printf '\u{202e}\u{1b}'".to_owned(),
            "x".repeat(17 * 1024),
        ];
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            let mut config = crate::config::Config::safe_defaults();
            config.terminal_mode = mode;
            for command in &commands {
                let mut precomputed = super::FinishedBlockPrecomputed::documents(&config);
                precomputed.document_command = true;
                let card = super::FinishedBlock::new_with_pool(
                    1,
                    "$ ",
                    command,
                    None,
                    "",
                    Some(0),
                    &config,
                    None,
                    None,
                    None,
                    80,
                    &[],
                    0,
                    None,
                    precomputed,
                );
                assert!(card.command_vte.is_none());
                let heading = card.command_document.as_ref().expect("native heading");
                let buffer = heading.widget().buffer();
                assert_eq!(
                    buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), false)
                        .as_str(),
                    jterm_core::review_input::safe_multiline_display(
                        command,
                        jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
                    ),
                );
                assert_eq!(card.cmd_text, *command);
            }
        }
    }

    #[cfg(forge_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_output_documents_preserve_text_and_raw_capture() {
        use gtk4::prelude::*;

        gtk4::init().expect("GTK display");
        let assert_notice = |card: &super::FinishedBlock, notice: &str| {
            card.set_output_notice(None);
            let mut widgets = vec![card
                .output_document
                .as_ref()
                .unwrap()
                .widget()
                .clone()
                .upcast::<gtk4::Widget>()];
            let mut found_notice = false;
            while let Some(widget) = widgets.pop() {
                if let Some(label) = widget.downcast_ref::<gtk4::Label>() {
                    found_notice |= label.text() == notice && label.is_visible();
                }
                widgets.extend(std::iter::successors(widget.first_child(), |child| {
                    child.next_sibling()
                }));
            }
            assert!(
                found_notice,
                "projection notice stays visible after host updates"
            );
        };
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            let mut config = crate::config::Config::safe_defaults();
            config.terminal_mode = mode;
            for (capture, expected) in [
                ("\x1b[5mblinking text\x1b[0m\r\n", "blinking text"),
                ("\x1b[31m\x1b[0m", ""),
                ("progress\r\x1b[2Kcomplete\r\n", "complete"),
                ("\x1b[38;2;33;77;121m中文\x1b[0m\r\nnext", "中文\nnext"),
            ] {
                let mut precomputed = super::FinishedBlockPrecomputed::documents(&config);
                precomputed.document_command = true;
                precomputed.document_output = true;
                let card = super::FinishedBlock::new_with_pool(
                    1,
                    "$ ",
                    "run",
                    None,
                    capture,
                    Some(0),
                    &config,
                    None,
                    None,
                    None,
                    80,
                    &[],
                    capture.len(),
                    None,
                    precomputed,
                );
                assert!(card.output_vte.is_none());
                assert_eq!(
                    card.output_surface().document_text().as_deref(),
                    Some(expected)
                );
                assert_eq!(card.full_output.borrow().as_str(), capture);
                card.with_stripped_output(|text| assert_eq!(text, expected));
                assert_eq!(card.copy_output_btn.get_visible(), !expected.is_empty());
                assert_eq!(card.copy_output_btn.get_sensitive(), !expected.is_empty());
                let filter = std::iter::successors(card.action_box.first_child(), |child| {
                    child.next_sibling()
                })
                .filter_map(|widget| widget.downcast::<gtk4::Button>().ok())
                .find(|button| button.icon_name().as_deref() == Some("edit-find-symbolic"))
                .expect("output filter button");
                assert_eq!(filter.get_visible(), !expected.is_empty());
                assert_eq!(filter.get_sensitive(), !expected.is_empty());
            }
        }

        let capture = "\x1b[?9999hretained output";
        let projection = super::FinishedDocument::project_for_display(capture, (80, 0));
        assert!(!projection.clipped);
        let notice = projection
            .document
            .projection_notice()
            .expect("reduced presentation notice");
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let mut precomputed = super::FinishedBlockPrecomputed::documents(&config);
        precomputed.document_command = true;
        precomputed.document_output = true;
        precomputed.finished_document = Some(std::sync::Arc::new(projection.document));
        let card = super::FinishedBlock::new_with_pool(
            1,
            "$ ",
            "run",
            None,
            capture,
            Some(0),
            &config,
            None,
            None,
            None,
            80,
            &[],
            capture.len(),
            None,
            precomputed,
        );
        assert_notice(&card, notice);

        let capture = format!("{}full-source-tail", "output row\n".repeat(6000));
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let mut precomputed = super::FinishedBlockPrecomputed::documents(&config);
        precomputed.document_command = true;
        precomputed.document_output = true;
        let card = super::FinishedBlock::new_with_pool(
            1,
            "$ ",
            "run",
            None,
            &capture,
            Some(0),
            &config,
            None,
            None,
            None,
            80,
            &[],
            capture.len(),
            None,
            precomputed,
        );
        assert!(card.output_vte.is_none());
        let visible = card
            .output_surface()
            .document_text()
            .expect("bounded document");
        assert!(
            visible.lines().count() < capture.lines().count(),
            "the preview bounds the rendered row count"
        );
        assert_eq!(card.full_output.borrow().as_str(), capture);
        card.with_stripped_output(|text| assert_eq!(text, capture));
        let projection = super::FinishedDocument::project_for_display(&capture, (80, 0));
        assert!(projection.clipped, "the document layout budget is enforced");
        let notice = projection.notice().expect("clipped output notice");
        assert!(
            !visible.contains(notice),
            "the notice is outside copied text"
        );
        assert_notice(&card, notice);
    }

    #[cfg(forge_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_image_cards_share_the_caption_and_keep_the_picture() {
        use gtk4::prelude::*;
        use gtk4::{gdk, glib};

        gtk4::init().expect("GTK display");
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[0, 255, 0, 255]),
            4,
        )
        .upcast();

        for (caption, expected) in [
            ("caption for plot\r\n", Some("caption for plot")),
            ("", Some("")),
            (
                "\x1b[5mblinking caption\x1b[0m\r\n",
                Some("blinking caption"),
            ),
        ] {
            let card = super::FinishedBlock::new_with_pool(
                1,
                "$ ",
                "draw plot",
                None,
                caption,
                Some(0),
                &config,
                None,
                None,
                None,
                80,
                std::slice::from_ref(&texture),
                caption.len(),
                None,
                super::FinishedBlockPrecomputed::documents(&config),
            );
            let output = card.output_surface();
            assert_eq!(output.document_text().as_deref(), expected);
            assert_eq!(card.output_vte.is_none(), expected.is_some());
            let pictures =
                std::iter::successors(card.content.first_child(), |widget| widget.next_sibling())
                    .find(|widget| widget.has_css_class("block-images"))
                    .expect("finished card image box");
            let picture = pictures
                .first_child()
                .and_downcast::<gtk4::Picture>()
                .expect("the original image is mounted below the caption");
            assert_eq!(
                picture.paintable(),
                Some(texture.clone().upcast::<gdk::Paintable>())
            );

            let window = gtk4::Window::builder().child(card.widget()).build();
            window.present();
            while glib::MainContext::default().iteration(false) {}
            assert!(picture.is_mapped());
            assert_eq!(output.widget().is_mapped(), !caption.is_empty());
            assert!(card.set_collapsed(true));
            assert!(!picture.is_mapped());
            assert!(!output.widget().is_mapped());
            assert!(card.set_collapsed(false));
            assert!(picture.is_mapped());
            assert_eq!(output.widget().is_mapped(), !caption.is_empty());
            window.close();
        }
    }

    #[test]
    fn chat_gutter_tiny_width_budget_is_bounded_and_converges() {
        for (clip, minimum, gutter, expected) in [
            (-1, 24, 17, (0, 0)),
            (0, 24, 17, (0, 0)),
            (1, 24, 17, (1, 0)),
            (10, 24, 17, (10, 0)),
            (17, 24, 17, (17, 0)),
            (40, 24, 17, (40, 0)),
            (41, 24, 17, (24, 17)),
            (780, 24, 17, (763, 17)),
            (i32::MAX, i32::MAX, 17, (i32::MAX, 0)),
        ] {
            assert_eq!(super::live_width_budget(clip, minimum, gutter), expected);
        }
    }
    use super::{
        block_clipboard_text, collapsed_output_summary, completed_block_retention_plan,
        estimated_completed_block_retained_bytes, exit_code_for_shared_surface,
        filter_output_lines, live_organism_alt_transition, live_organism_is_visible,
        terminal_grid_units_upper_bound, terminalize_line_breaks, BlockData, BlockLifecycleHealth,
        BlockOutcome, FinishedBlock, MAX_FINISHED_VTE_GRID_CELLS, UNKNOWN_EXIT_NOTE,
        UNKNOWN_EXIT_SENTINEL,
    };
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    fn reset_visual_row_cache_counters() {
        super::OUTPUT_VISUAL_ROWS_CACHE_HITS.with(|hits| hits.set(0));
        super::OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(|misses| misses.set(0));
    }

    fn visual_row_cache_counters() -> (usize, usize) {
        let hits = super::OUTPUT_VISUAL_ROWS_CACHE_HITS.with(Cell::get);
        let misses = super::OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(Cell::get);
        (hits, misses)
    }

    #[test]
    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn shared_live_scrollbar_stays_clear_of_terminal_grid() {
        use super::super::{chat, docked_input, BlockState};
        use crate::config::{Config, TerminalMode};
        use crate::pty::{OwnedPty, PtyForeground};
        use gtk4::prelude::*;

        gtk4::init().expect("gtk init");
        let mut config = Config::safe_defaults();
        config.terminal_mode = TerminalMode::Block;
        super::super::install_block_css(&config);
        crate::ui::reference_shell::install_css();
        let pty = Rc::new(OwnedPty::for_live_display_tests(PtyForeground::Other).unwrap());
        let terminal = super::super::shared_active::SharedActiveTerminal::new(
            &config,
            pty.clone(),
            &config.terminal_mode,
            false,
        )
        .unwrap();
        let active = super::ActiveBlock::new(
            &config,
            Rc::new(RefCell::new(super::BoundedByteRing::new(1024))),
            Some(terminal.clone()),
        );
        let clip = active.live_clip();
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("developer-block-canvas");
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        list.add_css_class("block-list");
        list.append(active.widget());
        let scroll = gtk4::ScrolledWindow::builder()
            .vexpand(true)
            .child(&list)
            .build();
        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&scroll));
        let dock = docked_input::for_block(&root, &overlay, &active, config.block_compact);
        let header = active.developer_header.as_ref().unwrap();
        let show = |state| {
            header.sync(state == BlockState::CollectingOutput);
            dock.sync(&active, chat::surface(state, true));
        };
        show(BlockState::AwaitingCommand);
        let window = gtk4::Window::builder()
            .default_width(720)
            .default_height(480)
            .child(&root)
            .build();
        window.add_css_class("forge-window");
        window.add_css_class("reference-shell");
        window.present();
        let settle = || {
            let context = gtk4::glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
            while std::time::Instant::now() < deadline {
                while context.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        settle();
        let fit = |state| {
            active
                .layout_shared_active(
                    &terminal,
                    scroll.width(),
                    chat::viewport_height_for(terminal.screen()).unwrap(),
                    state,
                    state == BlockState::AwaitingCommand,
                )
                .expect("mapped live card")
        };
        let layout = || fit(BlockState::CollectingOutput);
        let prompt_grid = fit(BlockState::AwaitingCommand);
        header.begin("codex");
        dock.set_running_command("codex");
        show(BlockState::CollectingOutput);
        settle();
        let grid = layout();
        assert_eq!(grid, prompt_grid, "docking must not reflow a command");
        terminal.resize(grid.0, grid.1).unwrap();
        settle();
        let gutter = active.resize_surface.margin_end();
        assert!(gutter > 0);
        assert!(active.widget().width() - active.vte_overlay.width_request() <= 24);
        assert_eq!(active.live_scrollbar.opacity(), 0.0);
        assert!(!active.live_scrollbar.can_target());
        let geometry = || {
            (
                window.width(),
                active.widget().width(),
                clip.width(),
                active
                    .live_scrollbar
                    .measure(gtk4::Orientation::Horizontal, -1),
                active.vte_overlay.width_request(),
                terminal.cell_metrics(),
            )
        };
        let before = geometry();

        let prompt = "remote prompt> ";
        let final_columns = usize::from(grid.0) - prompt.len();
        let output = format!(
            "{}{prompt}{}",
            "past output\r\n".repeat(120),
            ".".repeat(final_columns),
        );
        terminal.output().apply(output.as_bytes());
        settle();
        assert_eq!(
            layout(),
            grid,
            "layout changed from {before:?} to {:?}",
            geometry(),
        );
        settle();
        assert_eq!(pty.test_slave_winsize(), grid);
        assert_eq!(active.live_scrollbar.opacity(), 1.0);
        assert!(active.live_scrollbar.can_target());
        let bar = active.live_scrollbar.compute_bounds(&clip).unwrap();
        let surface = active.resize_surface.compute_bounds(&clip).unwrap();
        let bounds = terminal.widget.compute_bounds(&clip).unwrap();
        assert!(surface.x() + surface.width() <= bar.x());
        assert!(bounds.x() + bounds.width() <= bar.x());
        let viewport = terminal
            .screen()
            .ancestor(gtk4::ScrolledWindow::static_type())
            .and_downcast::<gtk4::ScrolledWindow>()
            .expect("shared terminal viewport");
        let horizontal = viewport.hadjustment();
        assert!(
            horizontal.upper() <= horizontal.page_size(),
            "the last input column must fit without horizontal scrolling: {} > {}",
            horizontal.upper(),
            horizontal.page_size(),
        );

        terminal.update_theme(&config, 1.45);
        let grid = layout();
        terminal.resize(grid.0, grid.1).unwrap();
        let output = format!(
            "\x1b[2J\x1b[H{}\x1b[7mstatus at the bottom\x1b[0m",
            "\x1b[1m作业进度 🧑‍💻\x1b[0m | update\r\n".repeat(usize::from(grid.1 - 1)),
        );
        terminal.output().apply(output.as_bytes());
        settle();
        assert_eq!(layout(), grid);
        settle();

        let screen = terminal.screen();
        let last = screen
            .buffer()
            .iter_at_line(i32::from(grid.1 - 1))
            .expect("the bottom status line was rendered");
        let (y, height) = screen.line_yrange(&last);
        let (_, bottom) =
            screen.buffer_to_window_coords(gtk4::TextWindowType::Widget, 0, y + height);
        let bottom = screen
            .compute_point(&clip, &gtk4::graphene::Point::new(0.0, bottom as f32))
            .unwrap();
        assert!(
            bottom.y() <= clip.height() as f32,
            "the final status row ends at {}, beyond the {}px clip",
            bottom.y(),
            clip.height(),
        );

        // An inline transcript must not resize the running CLI. A standalone
        // editor can reclaim the hidden header, dock and scrollbar.
        show(BlockState::AltScreen);
        assert_eq!(fit(BlockState::AltScreen), grid);
        settle();
        assert_eq!(fit(BlockState::AltScreen), grid);
        show(BlockState::CollectingOutput);
        assert_eq!(layout(), grid);
        header.begin("vim .vimrc");
        dock.set_running_command("vim .vimrc");
        show(BlockState::AltScreen);
        let full = fit(BlockState::AltScreen);
        assert!(full.0 >= grid.0 && full.1 > grid.1);
        assert_eq!(active.resize_surface.margin_end(), 0);
        assert!(!active.live_scrollbar.can_target());
        terminal.resize(full.0, full.1).unwrap();
        terminal.feed(format!("\x1b[?1049h\x1b[2J\x1b[{};1Hstatus", full.1).as_bytes());
        settle();
        assert_eq!(fit(BlockState::AltScreen), full);
        assert_eq!(pty.test_slave_winsize(), full);
        let bounds = clip.compute_bounds(&root).unwrap();
        let gap = root.height() as f32 - bounds.y() - bounds.height();
        assert!((0.0..=2.0).contains(&gap), "unused footer: {gap}px");
        let rendered = terminal.rendered_rows_height(i64::from(full.1));
        assert!((0..terminal.cell_metrics().3 + 1).contains(&(clip.height() - rendered)));
        // A fallback font may increase the row stride. The fit must settle
        // without repeatedly growing the grid on each application redraw.
        let mut current = full;
        for _ in 0..3 {
            let lines = "中文测试\r\n".repeat(usize::from(current.1 - 1));
            terminal.feed(format!("\x1b[2J\x1b[H{lines}status").as_bytes());
            settle();
            let next = fit(BlockState::AltScreen);
            assert!(next.1 <= current.1);
            if next == current {
                break;
            }
            terminal.resize(next.0, next.1).unwrap();
            current = next;
        }
        assert!(terminal.rendered_rows_height(i64::from(current.1)) <= clip.height());
        assert_eq!(fit(BlockState::AltScreen), current);
        terminal.feed(b"\x1b[?1049l");
        show(BlockState::CollectingOutput);
        assert_eq!(layout(), grid);
        assert_eq!(active.resize_surface.margin_end(), gutter);
        window.close();
    }

    #[test]
    fn live_clip_pixels_include_insets_without_adding_a_terminal_row() {
        for insets in [0, 2, 14, 60] {
            for cell_h in [1, 12, 25] {
                for rows in [1, 6, 31] {
                    let visible = super::live_rows_height_px(cell_h, rows, insets);
                    assert_eq!(visible - insets, rows as i32 * cell_h);
                    let grid = visible + cell_h - 1;
                    assert_eq!((grid - insets) / cell_h, rows as i32);
                    // Before the fix, 31 rows of 25px clipped the default
                    // 1px top inset. Both zero and nonzero CSS boxes fit now.
                    assert!(insets / 2 + rows as i32 * cell_h <= visible);
                }
            }
        }
        assert_eq!(super::live_rows_height_px(25, 31, 2), 777);
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn live_clip_reserves_css_insets_without_an_extra_grid_row() {
        use gtk4::prelude::*;
        use vte4::TerminalExt;
        gtk4::init().expect("gtk init");
        let active = super::ActiveBlock::new_legacy(
            &crate::config::Config::safe_defaults(),
            Rc::new(RefCell::new(super::BoundedByteRing::new(1024))),
        );
        active.legacy_surface().add_css_class("ssh-inset-fixture");
        let display = gtk4::prelude::WidgetExt::display(active.legacy_surface());
        let provider = gtk4::CssProvider::new();
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_USER,
        );
        let window = gtk4::Window::builder()
            .default_width(800)
            .default_height(700)
            .child(active.widget())
            .build();
        window.present();
        let settle = || {
            let context = gtk4::glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
            while std::time::Instant::now() < deadline {
                while context.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        for padding in [0, 7] {
            provider.load_from_string(&format!(
                ".ssh-inset-fixture {{ padding: {padding}px; border: 0; margin: 0; }}"
            ));
            settle();
            let insets = super::terminal_vertical_insets(active.legacy_surface());
            assert_eq!(insets, 2 * padding);
            let cell_h = active.legacy_surface().char_height() as i32;
            for visible_rows in [6, 12, 24] {
                active.set_live_geometry(cell_h, 24, visible_rows);
                settle();
                assert_eq!(
                    active.legacy_surface().row_count(),
                    24,
                    "CSS must not create or remove a PTY grid row"
                );
                let origin = active
                    .legacy_surface()
                    .compute_point(&active.live_clip(), &gtk4::graphene::Point::new(0.0, 0.0))
                    .expect("shared clip ancestor");
                assert!(
                    origin.y() + (visible_rows as i32 * cell_h) as f32
                        <= active.live_clip().height() as f32,
                    "padding={padding}, origin={}, rows={visible_rows}, cell={cell_h}, clip={}",
                    origin.y(),
                    active.live_clip().height()
                );
            }
        }
        window.close();
        gtk4::style_context_remove_provider_for_display(&display, &provider);
    }

    #[test]
    fn image_only_fold_summary_never_invents_text_rows() {
        for rows in [0, 1, 20] {
            assert_eq!(
                super::collapsed_content_summary(rows, false, 1),
                "▸ 1 image hidden — click to show"
            );
            assert_eq!(
                super::collapsed_content_summary(rows, false, 3),
                "▸ 3 images hidden — click to show"
            );
        }
    }

    #[test]
    fn mixed_fold_summary_discloses_lines_and_images() {
        for (rows, lines) in [(1, "1 line"), (2, "2 lines")] {
            for (images, label) in [(1, "1 image"), (3, "3 images")] {
                assert_eq!(
                    super::collapsed_content_summary(rows, true, images),
                    format!("▸ {lines} and {label} hidden — click to show")
                );
            }
        }
    }

    #[test]
    fn text_only_fold_summary_does_not_infer_images_from_content() {
        for rows in [0, 1, 2, 42] {
            assert_eq!(
                super::collapsed_content_summary(rows, true, 0),
                super::collapsed_output_summary(rows)
            );
        }
    }

    #[test]
    fn empty_fold_summary_never_invents_text_rows() {
        for rows in [0, 1, 20] {
            assert_eq!(
                super::collapsed_content_summary(rows, false, 0),
                "▸ No output to show"
            );
        }
    }

    #[test]
    fn filtering_text_preserves_folded_image_count() {
        let images = 3;
        for _ in 0..3 {
            for (shown, rows, expected) in [
                (
                    "first\nlast",
                    2,
                    "▸ 2 lines and 3 images hidden — click to show",
                ),
                ("last", 1, "▸ 1 line and 3 images hidden — click to show"),
                ("", 1, "▸ 3 images hidden — click to show"),
                (" \r\n", 2, "▸ 3 images hidden — click to show"),
            ] {
                assert_eq!(
                    super::collapsed_content_summary(rows, !shown.trim().is_empty(), images),
                    expected
                );
            }
        }
    }

    #[test]
    fn folded_image_count_is_not_truncated() {
        assert_eq!(
            super::collapsed_content_summary(1, false, usize::MAX),
            format!("▸ {} images hidden — click to show", usize::MAX)
        );
    }

    #[test]
    fn a_stopped_jobs_badge_says_suspended_not_terminated() {
        for (code, signal) in [(147, "SIGSTOP"), (149, "SIGTTIN"), (150, "SIGTTOU")] {
            assert_eq!(
                super::failure_badge_tooltip(code, signal),
                format!("128 + signal number: suspended by {signal} — resume with fg")
            );
        }
        assert_eq!(
            super::failure_badge_tooltip(137, "SIGKILL"),
            "128 + signal number: terminated by SIGKILL"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn folded_state_survives_virtualization_and_pane_filtering() {
        use gtk4::prelude::*;
        gtk4::init().expect("gtk init");
        let card = FinishedBlock::new(
            1,
            "$ ",
            "seq 200",
            None,
            &"line\r\n".repeat(200),
            Some(0),
            &crate::config::Config::safe_defaults(),
            None,
            None,
            None,
            80,
        );
        for filtered in [false, true] {
            assert!(card.set_collapsed(true));
            if filtered {
                card.set_filtered_out(true);
            } else {
                card.set_virtualized(true);
            }
            assert!(
                card.collapsed_summary.get_visible(),
                "folded state is stored locally"
            );
            assert!(
                !card.collapsed_summary.is_visible(),
                "ancestor hides the summary"
            );
            assert!(card.is_collapsed(), "offscreen or filtered is still folded");
            assert!(
                card.set_collapsed(false),
                "hidden folded output must unfold"
            );
            assert!(!card.is_collapsed());
            assert!(!card.collapsed_summary.get_visible());
            if filtered {
                card.set_filtered_out(false);
            } else {
                card.set_virtualized(false);
            }
        }
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn chat_pair_keeps_native_surfaces_and_gap_is_not_accumulated() {
        use gtk4::prelude::*;
        use vte4::TerminalExt;
        gtk4::init().expect("gtk init");
        let cwd = format!("/tmp/{}", "long-directory-".repeat(40));
        let block = FinishedBlock::new(
            7,
            "$ ",
            "printf alpha",
            None,
            // Ordinary PTY output has CRLF (OPOST/ONLCR). Bare LF retains
            // the cursor column, so those stair-step lines rewrap on resize.
            "alpha\r\nbeta\r\ngamma\r\ndelta\r\nepsilon\r\nzeta\r\neta\r\ntheta\r\n",
            Some(0),
            &crate::config::Config::safe_defaults(),
            Some(1),
            Some(1_700_000_000_000),
            Some(&cwd),
            80,
        );
        let command = block.command_vte_for_test().clone();
        let output = block.output_vte_for_test().clone();
        let height = block.virtualized_height.get();
        let mut metadata = block.header_row.first_child();
        let review = loop {
            let widget = metadata.expect("header has a review summary");
            if widget.has_css_class("block-review-button") {
                break widget.downcast::<gtk4::Button>().unwrap();
            }
            metadata = widget.next_sibling();
        };
        assert!(review.hexpands(), "Block keeps its flexible summary");
        assert_eq!(block.action_box.margin_start(), 6);
        block.set_chat_layout();
        assert!(
            !review.hexpands(),
            "Chat metadata must not spread its neighbors"
        );
        let chips = review.child().unwrap().downcast::<gtk4::Box>().unwrap();
        assert!(chips.has_css_class("chat-context"));
        assert!(!chips.hexpands(), "metadata must not request extra width");
        assert_eq!(block.header_row.spacing(), 6);
        assert_eq!(chips.spacing(), 6);
        assert_eq!(block.action_box.margin_start(), 0);
        let mut chip = chips.first_child();
        let mut count = 0;
        let tooltip = gtk4::glib::Object::new::<gtk4::Tooltip>();
        while let Some(widget) = chip {
            let label = widget.clone().downcast::<gtk4::Label>().unwrap();
            assert!(!label.hexpands());
            assert_eq!(label.xalign(), 0.0);
            assert_eq!(label.width_chars(), 1);
            assert!(label.has_tooltip());
            assert!(
                label.emit_by_name::<bool>("query-tooltip", &[&0_i32, &0_i32, &false, &tooltip])
            );
            count += 1;
            chip = widget.next_sibling();
        }
        assert_eq!(
            count, 3,
            "directory, timestamp and duration are separate pills"
        );
        assert!(review.is_sensitive());
        assert_eq!(
            block.virtualized_height.get(),
            height + super::super::chat::card_extra_height(false)
        );
        block.set_chat_layout();
        assert_eq!(
            block.virtualized_height.get(),
            height + super::super::chat::card_extra_height(false)
        );
        // Background shell output has no command bubble/gap, but its native
        // Shell role is still present in both restored and parked estimates.
        let background = FinishedBlock::new(
            2,
            "",
            "",
            None,
            "background\r\n",
            Some(0),
            &crate::config::Config::safe_defaults(),
            None,
            None,
            Some(&cwd),
            80,
        );
        let undecorated = background.virtualized_height.get();
        background.set_chat_layout();
        assert_eq!(background.virtualized_height.get(), undecorated + 16);
        assert_eq!(
            background.presentation_height(undecorated),
            undecorated + 16
        );
        assert_eq!(
            background.set_placeholder_height(undecorated),
            undecorated + 16
        );
        background.set_chat_layout();
        assert_eq!(
            background.set_virtualized_preserving_height(true),
            undecorated + 16
        );
        assert_eq!(
            background.set_virtualized_preserving_height(false),
            undecorated + 16
        );
        let chat_height = block.set_compact(false);
        block.set_compact(true);
        assert_eq!(block.set_compact(false), chat_height);
        assert_eq!(block.set_virtualized(true), chat_height);
        assert_eq!(block.set_virtualized(false), chat_height);
        assert!(block.set_collapsed(true));
        assert!(block.set_collapsed(false));
        assert_eq!(block.command_vte_for_test(), &command);
        assert_eq!(block.output_vte_for_test(), &output);
        assert_eq!(
            block.content.first_child().unwrap().halign(),
            gtk4::Align::Start
        );
        assert!(block
            .content
            .last_child()
            .unwrap()
            .has_css_class("chat-result"));
        assert!(block.output_vte_for_test().is_ancestor(&block.widget));
        assert!(!block.output_vte_for_test().is_input_enabled());

        super::super::install_block_css(&crate::config::Config::safe_defaults());
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.add_css_class("term-chat-root");
        // Match TermView's history hierarchy: the list fills the viewport,
        // while each non-expanding card keeps its content height. A card used
        // directly as the scroller child gets the viewport's allocation even
        // when its output is folded, hiding any actual height change.
        let block_list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        block_list.set_vexpand(true);
        block_list.add_css_class("block-list");
        block_list.add_css_class("chat-transcript");
        block_list.append(block.widget());
        let scroll = gtk4::ScrolledWindow::new();
        scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&block_list));
        root.append(&scroll);
        let window = gtk4::Window::builder()
            .default_width(800)
            .default_height(500)
            .child(&root)
            .build();
        window.present();
        let settle_phase = Cell::new(0u64);
        let settle = || {
            let phase = settle_phase.replace(settle_phase.get() + 1);
            let clock = window.frame_clock().expect("mapped native frame clock");
            let stable = Rc::new(Cell::new(0u32));
            let last = Rc::new(RefCell::new(None::<serde_json::Value>));
            let snapshots = Rc::new(RefCell::new(Vec::new()));
            let captured = snapshots.clone();
            let stable_frame = stable.clone();
            let last_frame = last.clone();
            let probe = block.clone();
            let after = clock.connect_after_paint(move |_| {
                let adj = probe.output_vte_for_test().vadjustment().map(|a| (a.lower(),a.upper(),a.page_size(),a.value()));
                let geometry = serde_json::json!({
                    "card":probe.widget.height(), "content":probe.content.height(),
                    "header":probe.header_row.height(), "command":probe.command_vte_for_test().height(),
                    "output":probe.output_vte_for_test().height(), "output_parent":probe.output_vte_for_test().parent().map(|w|w.height()),
                    "summary":probe.collapsed_summary.height(), "collapsed":probe.is_collapsed(),
                    "rows":probe.output_vte_for_test().row_count(), "cols":probe.output_vte_for_test().column_count(),
                    "char_height":probe.output_vte_for_test().char_height(), "height_request":probe.output_vte_for_test().height_request(),
                    "scrollback":probe.output_vte_for_test().scrollback_lines(), "adjustment":adj,
                    "stamp":probe.render_stamp.get(), "revision":probe.render_stamp.revision(),
                    "pending":probe.render_stamp.pending_revision()
                });
                // A bounded recovery ring can remain after the viewport fits.
                let output_fits = adj.is_some_and(|(lower, upper, page, _)| upper - lower <= page);
                let generation_settled = probe.render_stamp.pending_revision().is_none()
                    && (!probe.output_vte_for_test().is_mapped() || output_fits);
                let unchanged = last_frame.borrow().as_ref()==Some(&geometry);
                stable_frame.set(if generation_settled && unchanged { stable_frame.get()+1 } else { 0 });
                *last_frame.borrow_mut()=Some(geometry.clone());
                captured.borrow_mut().push(geometry);
            });
            let redraw = block.widget.downgrade();
            let updater = clock.connect_update(move |_| {
                if let Some(widget) = redraw.upgrade() {
                    widget.queue_draw();
                }
            });
            clock.begin_updating();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while stable.get() < 8 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "current-generation native geometry must stabilize: {:?}",
                    last.borrow()
                );
                while gtk4::glib::MainContext::default().iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            clock.end_updating();
            clock.disconnect(after);
            clock.disconnect(updater);
            if let Some(path) = std::env::var_os("FORGE_FOLD_GEOMETRY") {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap();
                writeln!(file,"{}",serde_json::json!({"phase":phase,"after_paint_frames":snapshots.borrow().len(),"snapshots":&*snapshots.borrow()})).unwrap();
            }
        };
        settle();
        let metadata_bounds = review.compute_bounds(&block.header_row).unwrap();
        let action_bounds = block.action_box.compute_bounds(&block.header_row).unwrap();
        assert!(
            action_bounds.x() >= metadata_bounds.x() + metadata_bounds.width() + 6.0,
            "spare space belongs between metadata and the trailing actions"
        );
        let mut previous_end: Option<f32> = None;
        let mut chip = chips.first_child();
        while let Some(widget) = chip {
            let bounds = widget.compute_bounds(&chips).unwrap();
            if let Some(end) = previous_end {
                assert!(
                    (bounds.x() - end - 6.0_f32).abs() <= 1.0,
                    "metadata keeps a fixed six-pixel gap"
                );
            }
            previous_end = Some(bounds.x() + bounds.width());
            chip = widget.next_sibling();
        }
        assert!(block.command_vte_for_test().is_mapped());
        assert!(block
            .command_vte_for_test()
            .text_format(vte4::Format::Text)
            .unwrap()
            .contains("printf alpha"));
        let captured = block
            .output_vte_for_test()
            .text_format(vte4::Format::Text)
            .unwrap();
        assert_eq!(
            captured.as_str(),
            "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\n",
            "ordinary PTY lines start at column zero before any resize"
        );
        assert!(captured.contains("alpha"));
        assert!(
            captured.contains("theta"),
            "all eight output rows are rendered"
        );
        assert!(
            block.output_vte_for_test().width() > block.command_vte_for_test().width(),
            "result keeps log width"
        );
        let expanded_height = block.widget.height();
        assert!(
            expanded_height < block_list.height(),
            "the card must not inherit the history viewport's spare height"
        );
        // Several rows are intentional: a one-line result can legitimately be
        // shorter than its accessible collapsed-summary button.
        let expanded_output_height = block.output_vte_for_test().height();
        assert!(block.set_collapsed(true));
        settle();
        assert!(!block.output_vte_for_test().is_mapped());
        assert!(block.collapsed_summary.is_mapped());
        assert!(expanded_output_height > block.collapsed_summary.height());
        assert!(
            block.widget.height() < expanded_height,
            "folding must shrink the card: expanded={expanded_height}, collapsed={}",
            block.widget.height()
        );
        assert!(block.set_collapsed(false));
        settle();
        assert!(block.output_vte_for_test().is_mapped());
        assert!(!block.collapsed_summary.is_mapped());
        assert_eq!(block.widget.height(), expanded_height);
        for width in [360, 800, 360, 800] {
            window.set_default_size(width, 500);
            settle();
            block.refit_output_to_viewport();
            settle();
            let height = block.widget.height();
            assert_eq!(block.set_virtualized(true), height);
            settle();
            block.set_virtualized(false);
            settle();
            assert_eq!(
                block
                    .output_vte_for_test()
                    .text_format(vte4::Format::Text)
                    .unwrap(),
                captured,
                "remap does not double-feed output"
            );
            assert!(
                block.widget.height()
                    <= expanded_height + block.output_vte_for_test().char_height() as i32,
                "gap does not grow on refit/remap"
            );
        }
        window.close();
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn lifecycle_chip_and_quick_actions_expose_truthful_status() {
        use gtk4::prelude::*;

        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        let block = FinishedBlock::new(
            6,
            "$ ",
            "make",
            None,
            "built\n",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );

        // Inline quick actions leave a running prompt focused. Read-only
        // review is the deliberate exception: its modal returns to history.
        let mut buttons = 0;
        let mut pending: Vec<gtk4::Widget> = vec![block.widget().clone().upcast()];
        while let Some(widget) = pending.pop() {
            if let Some(button) = widget.downcast_ref::<gtk4::Button>() {
                buttons += 1;
                assert!(
                    button.gets_focus_on_click()
                        == (button.has_css_class("block-review-button")
                            || button.has_css_class("block-review-selection")),
                    "{:?} has incorrect click focus policy",
                    button.css_classes()
                );
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                pending.push(current);
            }
        }
        assert!(
            buttons >= 8,
            "the card's buttons were all visited ({buttons})"
        );

        assert_eq!(
            block.copy_cmd_btn.icon_name().as_deref(),
            Some("edit-copy-symbolic")
        );
        assert_eq!(
            block.copy_output_btn.icon_name().as_deref(),
            Some("text-x-generic-symbolic")
        );
        assert_eq!(
            block.rerun_btn.icon_name().as_deref(),
            Some("insert-text-symbolic")
        );

        block.set_lifecycle(BlockLifecycleHealth::Healthy, None);
        assert!(!block.lifecycle_chip.is_visible());
        for (health, badge) in [
            (BlockLifecycleHealth::Recovered, "recovered"),
            (BlockLifecycleHealth::Degraded, "inferred"),
            (BlockLifecycleHealth::Incomplete, "incomplete"),
        ] {
            block.set_lifecycle(health, Some("completion provenance is not authoritative"));
            assert!(block.lifecycle_chip.is_visible());
            assert_eq!(block.lifecycle_chip.text(), badge);
            assert_eq!(
                block.lifecycle_chip.tooltip_text().as_deref(),
                Some("completion provenance is not authoritative")
            );
        }
        block.set_lifecycle(BlockLifecycleHealth::Healthy, None);
        assert!(!block.lifecycle_chip.is_visible());
        assert_eq!(block.lifecycle_chip.tooltip_text(), None);

        let background = FinishedBlock::new(
            7, "$ ", "", None, "async\n", None, &config, None, None, None, 80,
        );
        assert!(background.command_vte.is_none());
        assert!(!vte4::prelude::TerminalExt::is_input_enabled(
            background.output_vte_for_test()
        ));
        background.set_lifecycle(BlockLifecycleHealth::Incomplete, Some("no end marker"));
        assert!(!background.lifecycle_chip.is_visible());
    }

    /// `new_with_pool` reuses the output row count it already resolved instead
    /// of asking `estimated_finished_block_height_for_text` to walk the whole
    /// transcript a second time. That substitution is only safe while the two
    /// estimators agree, and they use different conventions for output that
    /// trims to nothing, so pin the mapping on the cases that distinguish them.
    #[test]
    fn precomputed_rows_reproduce_the_text_estimator_exactly() {
        let config = crate::config::Config::safe_defaults();
        let cases: [&str; 7] = [
            "",
            "   \n\t  ",
            "one line",
            "one\ntwo\nthree\n",
            &"x".repeat(600),
            "\x1b[31mred\x1b[0m\r\nplain\r\n",
            "\u{4f60}\u{597d}\u{4e16}\u{754c}\n",
        ];
        for cols in [40_i64, 80, 100] {
            for output in cases {
                let from_text = super::estimated_finished_block_height_for_text(
                    &config, "echo hi", output, cols,
                );
                // The exact expression `new_with_pool` uses.
                let rows = if output.trim().is_empty() {
                    0
                } else {
                    super::output_visual_row_count(output, cols).max(1)
                };
                let from_rows =
                    super::estimated_finished_block_height_for_rows(&config, "echo hi", rows, cols);
                assert_eq!(
                    from_text, from_rows,
                    "estimators disagree at cols={cols} for {output:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn block_density_switches_on_widgets_that_already_exist() {
        use gtk4::prelude::*;

        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        assert!(
            !config.block_compact,
            "the default density is the roomy one"
        );
        let block = super::FinishedBlock::new(
            4,
            "$ ",
            "echo density",
            None,
            "density\n",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );

        // Card margins are GTK properties, not CSS, so the class alone proves
        // nothing. Pin both the compact transition and the exact round-trip
        // back to the construction-time roomy geometry.
        let roomy = (
            block.widget().margin_top(),
            block.widget().margin_start(),
            block.header_row.margin_start(),
            block.header_row.margin_top(),
        );
        assert!(!block.widget().has_css_class("block-compact"));
        assert_eq!(roomy.0 + block.widget().margin_bottom(), 4);

        // Virtualize before switching: this is the state whose explicit
        // height request and parallel BlockData model used to stay roomy.
        let roomy_placeholder = block.set_virtualized(true);
        let mut block_data = VecDeque::from([block_with_exit(Some(0))]);
        block_data[0].estimated_height = roomy_placeholder;
        super::apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, true);
        let compact_placeholder = roomy_placeholder - 6;
        assert_eq!(block_data[0].estimated_height, compact_placeholder);
        assert_eq!(block.widget().height_request(), compact_placeholder);
        let compact = (
            block.widget().margin_top(),
            block.widget().margin_start(),
            block.header_row.margin_start(),
            block.header_row.margin_top(),
        );
        assert!(block.widget().has_css_class("block-compact"));
        assert_eq!(compact.0 + block.widget().margin_bottom(), 2);
        assert!(
            compact.0 < roomy.0
                && compact.1 < roomy.1
                && compact.2 < roomy.2
                && compact.3 < roomy.3,
            "compact must tighten every margin: {compact:?} vs {roomy:?}"
        );

        super::apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, false);
        assert_eq!(block_data[0].estimated_height, roomy_placeholder);
        assert_eq!(block.widget().height_request(), roomy_placeholder);
        assert!(!block.widget().has_css_class("block-compact"));
        assert_eq!(
            (
                block.widget().margin_top(),
                block.widget().margin_start(),
                block.header_row.margin_start(),
                block.header_row.margin_top(),
            ),
            roomy,
            "switching back must restore construction's own margins"
        );

        // A density change can move the viewport boundary before GTK has
        // allocated the new margins. The density-specific visibility pass
        // must virtualize from the translated model, not capture the old
        // roomy allocation on its way out.
        assert_eq!(block.set_virtualized(false), roomy_placeholder);
        super::apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, true);
        let mut visible = std::collections::HashSet::from([0]);
        let mut document_index = super::super::BlockDocumentIndex::default();
        super::super::apply_visible_indices_preserving_heights(
            std::slice::from_ref(&block),
            &mut block_data,
            &mut document_index,
            &mut visible,
            std::collections::HashSet::new(),
        );
        assert!(visible.is_empty());
        assert_eq!(block_data[0].estimated_height, compact_placeholder);
        assert_eq!(block.widget().height_request(), compact_placeholder);

        // A filter removes the card from the document. Its private placeholder
        // still adopts the density for a later reveal, but zero is retained in
        // the metadata stream while it is absent.
        assert!(block.set_filtered_out(true));
        block_data[0].estimated_height = 0;
        super::apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, true);
        assert_eq!(block_data[0].estimated_height, 0);
        assert_eq!(block.widget().height_request(), compact_placeholder);

        // The live input cell carries density as a class; its height comes
        // from `BLOCK_ACTIVE_COMPACT_VCHROME_PX` via that class.
        let raw_output = Rc::new(RefCell::new(super::BoundedByteRing::new(1024)));
        let live = super::ActiveBlock::new_legacy(&config, raw_output);
        assert!(!live.widget().has_css_class("block-compact"));
        live.set_compact(true);
        assert!(live.widget().has_css_class("block-compact"));
        live.set_compact(false);
        assert!(!live.widget().has_css_class("block-compact"));

        // Existing correction/review, suggestion and Agent notice trees are
        // not FinishedBlocks. Their stable assistant roles are enough to
        // update the imperative outer/header/body margins in place.
        for (role, body_class, compact_bottom) in [
            ("command-review-standalone", Some("command-review-body"), 7),
            ("command-suggestion", None, 7),
            ("block-agent", None, 6),
        ] {
            let assistant = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            assistant.add_css_class("block-finished");
            assistant.add_css_class("block-assistant");
            assistant.add_css_class(role);
            assistant.set_margin_top(4);
            assistant.set_margin_start(8);
            let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            header.add_css_class("block-header");
            header.set_margin_top(6);
            header.set_margin_start(12);
            assistant.append(&header);
            let body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            if let Some(body_class) = body_class {
                body.add_css_class(body_class);
            }
            body.set_margin_start(12);
            body.set_margin_bottom(11);
            assistant.append(&body);

            assert!(super::apply_inline_assistant_density(
                assistant.upcast_ref(),
                true
            ));
            assert!(assistant.has_css_class("block-compact"));
            assert_eq!(assistant.margin_top(), 1);
            assert_eq!(header.margin_start(), 8);
            assert_eq!(header.margin_top(), 3);
            assert_eq!(body.margin_start(), 8);
            assert_eq!(body.margin_bottom(), compact_bottom);

            assert!(super::apply_inline_assistant_density(
                assistant.upcast_ref(),
                false
            ));
            assert!(!assistant.has_css_class("block-compact"));
            assert_eq!(assistant.margin_top(), 2);
            assert_eq!(header.margin_start(), 12);
            assert_eq!(body.margin_start(), 12);
        }
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn repeated_action_feedback_restores_the_original_affordance() {
        use gtk4::prelude::*;
        gtk4::init().expect("gtk init");
        let button = gtk4::Button::from_icon_name("edit-copy-symbolic");
        button.set_tooltip_text(Some("Copy output"));
        let feedback = super::ButtonFeedback::new(&button);
        feedback.flash(&button, "object-select-symbolic", "Output copied");
        feedback.flash(&button, "dialog-warning-symbolic", "Try again");
        assert_eq!(button.tooltip_text().as_deref(), Some("Try again"));
        let context = gtk4::glib::MainContext::default();
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_millis(1100) {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(button.icon_name().as_deref(), Some("edit-copy-symbolic"));
        assert_eq!(button.tooltip_text().as_deref(), Some("Copy output"));
        assert!(feedback.pending.borrow().is_none());
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn block_actions_remain_discoverable_without_hover() {
        use gtk4::prelude::*;
        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        let view = super::super::TermView::new_with_spawner(
            &config,
            &crate::config::TerminalMode::Block,
            &["sh".to_string()],
            None,
            None,
            &[],
            |_argv, _cwd, _env, _token| {
                crate::pty::OwnedPty::for_live_display_tests(crate::pty::PtyForeground::Other)
            },
        )
        .expect("a Block pane over a test PTY");
        let card = super::FinishedBlock::new(
            1,
            "$ ",
            "cargo test",
            None,
            "ok\r\n",
            Some(0),
            &config,
            Some(5),
            None,
            None,
            80,
        );
        // Mount real pane actions rather than leaving block.show-menu
        // unresolved, which makes GTK disable the permanent More button.
        assert!(card.more_btn.action_name().is_none());
        assert!(!card.more_btn.is_sensitive(), "unbound More is inactive");
        assert!(
            !card.header_row.has_tooltip(),
            "archive has no selection actions"
        );
        view.mount_rebuilt_block(&card, None);
        assert!(card.header_row.has_tooltip());
        let mut child = card.header_row.first_child();
        let mut more = None;
        while let Some(widget) = child {
            if widget.has_css_class("block-more-btn") {
                more = widget.clone().downcast::<gtk4::Button>().ok();
            }
            child = widget.next_sibling();
        }
        let more = more.expect("every card has a permanent More action");
        // Root the card so GTK resolves the late-installed action through its
        // widget ancestry, then wait for the actual mapped/enabled state.
        let window = gtk4::Window::builder()
            .default_width(700)
            .default_height(300)
            .child(card.widget())
            .build();
        window.present();
        let context = gtk4::glib::MainContext::default();
        let started = std::time::Instant::now();
        while !(more.is_mapped() && more.is_sensitive())
            && started.elapsed() < std::time::Duration::from_secs(2)
        {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(more.is_mapped(), "More is mapped in the presented card");
        assert!(more.is_visible());
        assert!(more.is_sensitive());
        assert_eq!(more.action_name().as_deref(), Some("block.show-menu"));
        assert!(!card.copy_cmd_btn.is_child_visible());
        assert!(!card.jump_bottom_btn.is_child_visible());
        assert!(!card.expand_btn.is_child_visible());
        assert!(card.copy_output_btn.is_child_visible());
        assert!(card.rerun_btn.is_child_visible());
        assert_eq!(
            card.rerun_btn.tooltip_text().as_deref(),
            Some("Insert captured text for review · fill prompt without running"),
            "the visible recall action must explicitly promise insert-only behavior",
        );
        window.close();
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn pointer_leave_never_disables_keyboard_focused_actions() {
        use gtk4::prelude::*;
        gtk4::init().expect("gtk init");
        let actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        actions.add_css_class("block-actions-focused");
        super::reveal_block_actions(&actions, false);
        assert!(actions.is_sensitive());
        assert!(actions.can_target());
        assert_eq!(actions.opacity(), 1.0);
        actions.remove_css_class("block-actions-focused");
        super::reveal_block_actions(&actions, false);
        assert!(!actions.is_sensitive());
        assert!(!actions.can_target());
        assert_eq!(actions.opacity(), 0.0);
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn outputless_cards_cannot_create_a_phantom_collapsed_summary() {
        gtk4::init().expect("gtk init");
        let card = super::FinishedBlock::new(
            1,
            "$ ",
            "true",
            None,
            "",
            Some(0),
            &crate::config::Config::safe_defaults(),
            None,
            None,
            None,
            80,
        );
        assert!(!card.can_collapse);
        assert!(!card.set_collapsed(true));
        assert!(!card.is_collapsed());
        (card.set_collapsed)(true);
        assert!(!card.is_collapsed());
    }

    #[test]
    #[ignore = "requires DISPLAY"]
    fn long_context_uses_one_flexible_accessible_summary() {
        use gtk4::prelude::*;
        gtk4::init().expect("gtk init");
        let cwd = format!("/tmp/{}", "long-directory-".repeat(40));
        let card = super::FinishedBlock::new(
            1,
            "$ ",
            "echo ok",
            None,
            "ok\r\n",
            Some(0),
            &crate::config::Config::safe_defaults(),
            Some(1234),
            Some(1_700_000_000_000),
            Some(&cwd),
            80,
        );
        let activations = Rc::new(Cell::new(0));
        let count = activations.clone();
        let group = gtk4::gio::SimpleActionGroup::new();
        let action = gtk4::gio::SimpleAction::new("review", None);
        action.connect_activate(move |_, _| count.set(count.get() + 1));
        group.add_action(&action);
        card.widget().insert_action_group("block", Some(&group));
        let mut summaries = Vec::new();
        let mut child = card.header_row.first_child();
        while let Some(widget) = child {
            if widget.has_css_class("block-review-button") {
                let button = widget.clone().downcast::<gtk4::Button>().unwrap();
                assert!(button.is_sensitive());
                button.emit_clicked();
                assert_eq!(
                    activations.get(),
                    1,
                    "metadata invokes the owning card action"
                );
                summaries.push(button.child().unwrap().downcast::<gtk4::Label>().unwrap());
            }
            child = widget.next_sibling();
        }
        assert!(
            !card.review_selection.is_visible(),
            "no selection has no shelf"
        );
        card.review_selection.emit_clicked();
        assert_eq!(
            activations.get(),
            2,
            "selection shelf shares the same action"
        );
        assert_eq!(summaries.len(), 1);
        let summary = &summaries[0];
        assert!(summary.hexpands());
        assert_eq!(summary.width_chars(), 1);
        assert_eq!(summary.ellipsize(), gtk4::pango::EllipsizeMode::Middle);
        assert!(summary.has_tooltip());
        let tooltip = gtk4::glib::Object::new::<gtk4::Tooltip>();
        assert!(summary.emit_by_name::<bool>("query-tooltip", &[&0_i32, &0_i32, &false, &tooltip]));
        let detail = card
            .context_segments
            .borrow()
            .iter()
            .map(|(_, detail)| detail.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        assert!(detail.contains(&cwd));
        assert!(detail.contains("Duration:"));
        let expected = std::ffi::CString::new(detail).unwrap();
        use gtk4::glib::translate::{from_glib_full, IntoGlib, ToGlibPtr};
        // SAFETY: GTK collects a C string for the Label property and returns
        // either null or a newly allocated diagnostic string.
        let mismatch: Option<gtk4::glib::GString> = unsafe {
            from_glib_full(gtk4::ffi::gtk_test_accessible_check_property(
                summary.upcast_ref::<gtk4::Accessible>().to_glib_none().0,
                gtk4::AccessibleProperty::Label.into_glib(),
                expected.as_ptr(),
            ))
        };
        assert!(mismatch.is_none(), "accessible context label: {mismatch:?}");
        assert_eq!(card.header_row.spacing(), 6);

        // Both pointer and keyboard help must survive without an eager
        // tooltip property, including the dynamically built header.
        for widget in [
            card.more_btn.upcast_ref::<gtk4::Widget>(),
            card.command_source_notice.upcast_ref(),
            card.context_button.upcast_ref(),
            card.output_scrollbar.upcast_ref(),
            card.review_selection.upcast_ref(),
        ] {
            assert!(widget.has_tooltip());
            assert_eq!(widget.tooltip_text(), None);
            for keyboard in [false, true] {
                assert!(widget
                    .emit_by_name::<bool>("query-tooltip", &[&0_i32, &0_i32, &keyboard, &tooltip]));
            }
        }
        let expected = c"Block actions";
        // SAFETY: Description is a string property, just like Label above.
        let mismatch: Option<gtk4::glib::GString> = unsafe {
            from_glib_full(gtk4::ffi::gtk_test_accessible_check_property(
                card.more_btn
                    .upcast_ref::<gtk4::Accessible>()
                    .to_glib_none()
                    .0,
                gtk4::AccessibleProperty::Description.into_glib(),
                expected.as_ptr(),
            ))
        };
        assert!(
            mismatch.is_none(),
            "accessible More description: {mismatch:?}"
        );
    }

    /// The pointer crossing a card must not move its metadata. The quick-action
    /// strip sits after the header's hexpanding spacer, so revealing it used to
    /// steal that width and slide the timestamp, duration and exit badge
    /// sideways by the strip's whole width — on every card the mouse passed
    /// over.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn revealing_a_cards_actions_does_not_move_its_metadata() {
        use gtk4::prelude::*;

        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        let card = super::FinishedBlock::new(
            1,
            "$ ",
            "cargo test",
            None,
            "ok\r\n",
            Some(1),
            &config,
            Some(1234),
            Some(1_700_000_000_000),
            Some("/home/user/project"),
            80,
        );

        let faded = card.header_row.measure(gtk4::Orientation::Horizontal, -1);
        super::reveal_block_actions(&card.action_box, true);
        let revealed = card.header_row.measure(gtk4::Orientation::Horizontal, -1);

        assert_eq!(
            (faded.0, faded.1),
            (revealed.0, revealed.1),
            "the action strip must keep its allocation in both states"
        );
        assert!(card.action_box.is_sensitive());
        assert!(card.action_box.can_target());
        super::reveal_block_actions(&card.action_box, false);
        assert!(
            !card.action_box.is_sensitive(),
            "a faded strip must take neither a click nor Tab focus"
        );
        assert!(
            !card.action_box.can_target(),
            "a faded strip must not leave a transparent pointer dead zone"
        );
    }

    /// The selection hint appears and disappears as the active edge moves. It
    /// belongs on the spacer's left, where showing it eats slack; on the right
    /// it would push the whole metadata run sideways instead.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn the_selection_hint_sits_on_the_spacers_left() {
        use gtk4::prelude::*;

        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        let card = super::FinishedBlock::new(
            1,
            "$ ",
            "cargo test",
            None,
            "ok\r\n",
            Some(0),
            &config,
            Some(5),
            Some(1_700_000_000_000),
            None,
            80,
        );

        let mut hint_index = None;
        let mut spacer_index = None;
        let mut index = 0;
        let mut child = card.header_row.first_child();
        while let Some(widget) = child {
            if widget == card.selection_hint.clone().upcast::<gtk4::Widget>() {
                hint_index = Some(index);
            } else if spacer_index.is_none() && widget.hexpands() {
                spacer_index = Some(index);
            }
            child = widget.next_sibling();
            index += 1;
        }

        let hint_index = hint_index.expect("the header carries a selection hint");
        let spacer_index = spacer_index.expect("the header carries an expanding spacer");
        assert!(
            hint_index < spacer_index,
            "hint at {hint_index} must precede the spacer at {spacer_index}"
        );
        assert_eq!(
            card.selection_hint.width_chars(),
            super::SELECTION_HINT_MIN_CHARS,
            "a narrow header must reserve the complete Escape affordance"
        );
    }

    /// The counter proof for the same change: when the caller already holds the
    /// row count, building the card must not walk the transcript again.
    /// `finalize_block` pays for exactly one walk; a second one here doubled the
    /// cost of finishing a large command at the moment the prompt is waiting.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn a_precomputed_card_does_not_rewalk_its_transcript() {
        gtk4::init().expect("gtk init");
        let config = crate::config::Config::safe_defaults();
        let output: String = (1..=400).map(|i| format!("line {i}\r\n")).collect();
        let cols = 100_i64;
        let rows = super::output_visual_row_count(&output, cols);

        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));
        let _card = super::FinishedBlock::new_with_pool(
            1,
            "$ ",
            "seq 400",
            None,
            &output,
            Some(0),
            &config,
            Some(12),
            None,
            None,
            cols,
            &[],
            output.len(),
            None,
            super::FinishedBlockPrecomputed {
                command_exact: false,
                command_truncated: false,
                finished_document: None,
                display_projection: None,
                output_rows: Some(rows),
                output_preview: Some(super::super::fold_preview::from_plain(&output)),
                #[cfg(forge_shared_terminal)]
                document_command: false,
                #[cfg(forge_shared_terminal)]
                document_output: false,
            },
        );
        let calls = super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(Cell::get);

        // Command layout measures plain text separately. Every call counted
        // here would be an extra walk over the precomputed output.
        assert_eq!(
            calls, 0,
            "constructing a precomputed card walked the transcript {calls} times"
        );
    }

    /// Opening a card's filter row grabs focus into its entry. Until the entry
    /// answered a key itself, the only way back out was the mouse: Escape was
    /// inert and Alt+Shift+F lives on the pane's live-VTE controller, which a
    /// focused entry never reaches.
    #[test]
    fn the_filter_entry_answers_only_the_two_keys_that_close_it() {
        use gtk4::gdk::{Key, ModifierType};

        let alt_shift = ModifierType::ALT_MASK | ModifierType::SHIFT_MASK;
        assert!(super::filter_row_key_closes(
            Key::Escape,
            ModifierType::empty()
        ));
        assert!(super::filter_row_key_closes(Key::f, alt_shift));
        assert!(super::filter_row_key_closes(Key::F, alt_shift));
        assert!(!super::filter_row_key_closes(
            Key::F,
            alt_shift | ModifierType::SUPER_MASK
        ));
        assert!(!super::filter_row_key_closes(
            Key::Escape,
            ModifierType::META_MASK
        ));

        // Typing, and every chord the entry itself owns, stays with the entry.
        assert!(!super::filter_row_key_closes(Key::f, ModifierType::empty()));
        assert!(!super::filter_row_key_closes(
            Key::a,
            ModifierType::CONTROL_MASK
        ));
        assert!(!super::filter_row_key_closes(
            Key::f,
            ModifierType::ALT_MASK
        ));
        assert!(!super::filter_row_key_closes(
            Key::f,
            alt_shift | ModifierType::CONTROL_MASK
        ));
        assert!(!super::filter_row_key_closes(
            Key::Escape,
            ModifierType::CONTROL_MASK
        ));
        assert!(!super::filter_row_key_closes(
            Key::Return,
            ModifierType::empty()
        ));
    }

    #[test]
    fn retention_plan_accepts_an_exact_byte_limit() {
        let plan = completed_block_retention_plan(&[(11, 40), (12, 60)], 10, 100);

        assert_eq!(plan.evict_prefix, 0);
        assert_eq!(plan.retained_count, 2);
        assert_eq!(plan.retained_estimated_bytes, 100);
        assert_eq!(plan.byte_budget_evictions, 0);
        assert!(!plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_evicts_oldest_when_one_byte_over_limit() {
        let plan = completed_block_retention_plan(&[(11, 41), (12, 60)], 10, 100);

        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 60);
        assert_eq!(plan.byte_budget_evictions, 1);
        assert!(!plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_keeps_a_huge_newest_block() {
        let plan = completed_block_retention_plan(&[(99, 101)], 10, 100);

        assert_eq!(plan.evict_prefix, 0);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 101);
        assert_eq!(plan.byte_budget_evictions, 0);
        assert!(plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_enforces_count_without_claiming_a_byte_eviction() {
        let plan = completed_block_retention_plan(&[(1, 10), (2, 10), (3, 10)], 2, 100);

        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 2);
        assert_eq!(plan.retained_estimated_bytes, 20);
        assert_eq!(plan.byte_budget_evictions, 0);
        assert!(!plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retained_estimate_charges_actual_raw_ansi_length() {
        let plain = estimated_completed_block_retained_bytes(2, 3, 0, 12, 5, 5, 5, 4, 0);
        let escape_heavy = estimated_completed_block_retained_bytes(2, 3, 0, 12, 500, 5, 5, 4, 0);

        assert_eq!(escape_heavy - plain, 2_315);
    }

    #[test]
    fn retained_estimate_charges_cursor_expanded_materialized_and_plain_output() {
        let raw_only = estimated_completed_block_retained_bytes(0, 0, 0, 0, 100, 100, 100, 0, 0);
        let expanded =
            estimated_completed_block_retained_bytes(0, 0, 0, 0, 100, 10_000, 20_000, 0, 0);

        assert_eq!(expanded - raw_only, 706_300);
    }

    #[test]
    fn retained_estimate_charges_bounded_vte_cells_not_only_utf8_bytes() {
        let eight_mib = 8 * 1024 * 1024;
        let retained = estimated_completed_block_retained_bytes(
            0, 0, 0, 0, eight_mib, eight_mib, eight_mib, 0, 0,
        );

        assert!(retained > eight_mib * super::ORIGINAL_OUTPUT_RETENTION_EQUIVALENT);
        assert!(retained < super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
    }

    #[test]
    fn terminal_grid_estimate_charges_tabs_to_the_right_margin() {
        assert_eq!(terminal_grid_units_upper_bound(b"\tX", 80), 81);
        assert_eq!(terminal_grid_units_upper_bound(b"\t\t", 80), 160);
        assert_eq!(terminal_grid_units_upper_bound(b"abc", 80), 3);
        assert_eq!(terminal_grid_units_upper_bound(b"\t", 0), 1);
        let mut near_limit = vec![b'a'; MAX_FINISHED_VTE_GRID_CELLS - 1];
        assert_eq!(
            terminal_grid_units_upper_bound(&near_limit, 80),
            near_limit.len()
        );
        near_limit[0] = b'\t';
        assert_eq!(
            terminal_grid_units_upper_bound(&near_limit, 2),
            MAX_FINISHED_VTE_GRID_CELLS
        );
        near_limit.extend(b"\t\t");
        assert_eq!(
            terminal_grid_units_upper_bound(&near_limit, usize::MAX),
            MAX_FINISHED_VTE_GRID_CELLS
        );
    }

    #[test]
    fn restored_legacy_block_uses_safe_tab_width_when_cols_are_unknown() {
        let mut block = block_with_exit(Some(0));
        block.output = "\tX".repeat(128);
        block.cols = 80;
        let known_width = block.estimated_restored_retained_bytes();
        block.cols = 0;
        let legacy_unknown_width = block.estimated_restored_retained_bytes();

        assert!(legacy_unknown_width >= known_width);
        assert!(legacy_unknown_width < super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
    }

    #[test]
    fn retention_plan_treats_addition_overflow_as_over_budget() {
        let plan = completed_block_retention_plan(&[(1, usize::MAX), (2, 1)], 2, usize::MAX);

        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 1);
        assert_eq!(plan.byte_budget_evictions, 1);
    }

    #[test]
    fn alt_screen_exit_never_restores_stale_organism_visibility() {
        let entered = live_organism_alt_transition(true, true);
        assert_eq!(entered, (false, true));
        assert!(!live_organism_is_visible(entered.0, entered.1));

        let exited = live_organism_alt_transition(entered.0, false);
        assert_eq!(exited, (false, false));
        assert!(!live_organism_is_visible(exited.0, exited.1));

        // A post-rmcup geometry pass may explicitly opt in again.
        assert!(live_organism_is_visible(true, exited.1));
    }

    fn block_with_exit(exit_code: Option<i32>) -> BlockData {
        BlockData {
            id: 1,
            prompt: String::new(),
            cmd: "cargo test".to_string(),
            cmd_markup: None,
            output: "running".to_string(),
            exit_code,
            lifecycle_schema: super::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 0,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_notice: None,
            output_source: None,
            finished_document: None,
        }
    }

    /// The presentation rule this round adds: a command whose exit status the
    /// shell never reported is its own outcome, not a success.
    #[test]
    fn an_unreported_exit_status_is_neither_success_nor_failure() {
        assert_eq!(
            BlockOutcome::classify(Some("cargo test"), None),
            BlockOutcome::Unknown,
            "an unknown status used to arrive here as Some(0), i.e. as a success"
        );
        assert_eq!(
            BlockOutcome::classify(Some("cargo test"), Some(0)),
            BlockOutcome::Success
        );
        assert_eq!(
            BlockOutcome::classify(Some("cargo test"), Some(1)),
            BlockOutcome::Failure(1)
        );
        // 130 used to arrive here as Failure(130). It is now its own outcome —
        // see `interrupts_are_not_failures`.
        assert_eq!(
            BlockOutcome::classify(Some("cargo test"), Some(130)),
            BlockOutcome::Interrupted(130)
        );
        // Background output belongs to no command, so it keeps its own look
        // whatever status is attached.
        assert_eq!(BlockOutcome::classify(None, None), BlockOutcome::Background);
        assert_eq!(
            BlockOutcome::classify(Some(""), Some(1)),
            BlockOutcome::Background
        );
        assert_eq!(
            BlockOutcome::classify(None, Some(127)),
            BlockOutcome::Background,
            "a raw non-zero status cannot turn background output into a failure"
        );
    }

    /// Stopping a command is not the same as a command going wrong. Forge
    /// produces the case itself: the live card's Stop button writes `\x03`, so
    /// every command a user stops through the UI came back as a red card with
    /// an `exit:130 SIGINT` badge and a scrollbar failure tick.
    #[test]
    fn interrupts_are_not_failures() {
        for (code, signal) in [(130, "SIGINT"), (141, "SIGPIPE"), (143, "SIGTERM")] {
            let outcome = BlockOutcome::classify(Some("tail -f log"), Some(code));
            assert_eq!(
                outcome,
                BlockOutcome::Interrupted(code),
                "{signal} must not read as a command failure"
            );
            assert!(!outcome.is_failure());
            assert_eq!(
                outcome.reported_exit_code(),
                Some(code),
                "the raw status stays available for an exact-code filter"
            );
            assert_ne!(outcome.stripe_css_class(), "block-failed");
            assert_ne!(outcome.status_css_class(), "block-status-bad");
        }

        // Faults stay red: these are things the user needs to see.
        for code in [
            1, 2, 127, 131, /* SIGQUIT */
            134, /* SIGABRT */
            137, /* SIGKILL */
            139, /* SIGSEGV */
        ] {
            let outcome = BlockOutcome::classify(Some("./crash"), Some(code));
            assert_eq!(
                outcome,
                BlockOutcome::Failure(code),
                "exit {code} is a real failure"
            );
            assert!(outcome.is_failure());
        }
    }

    /// Job-control stops suspend the process. They must not produce a red
    /// failure card or appear in the Failed filter and failure navigation.
    #[test]
    fn job_control_stops_are_not_failures() {
        for (code, signal) in [
            (147, "SIGSTOP"),
            (148, "SIGTSTP"),
            (149, "SIGTTIN"),
            (150, "SIGTTOU"),
        ] {
            let outcome = BlockOutcome::classify(Some("codex"), Some(code));
            assert_eq!(outcome, BlockOutcome::Interrupted(code));
            assert!(!outcome.is_failure());
            assert_eq!(outcome.reported_exit_code(), Some(code));
            assert_eq!(outcome.accessible_label(), "Command suspended");
            assert_eq!(
                BlockOutcome::interrupted_badge(code),
                (
                    format!("exit:{code} · suspended"),
                    format!("Stopped by {signal} — resume with fg")
                )
            );
            assert!(!BlockOutcome::classify_foreground(Some(code)).is_failure());
        }
        assert_eq!(
            BlockOutcome::interrupted_badge(130).0,
            "exit:130 · interrupted"
        );
    }

    /// The pool clears stripe classes by list; the list must cover every value
    /// the outcome can actually produce, or a recycled card wears two stripes.
    #[test]
    fn every_outcome_stripe_class_is_cleared_by_the_pool() {
        for outcome in [
            BlockOutcome::Background,
            BlockOutcome::Success,
            BlockOutcome::Failure(1),
            BlockOutcome::Interrupted(130),
            BlockOutcome::Unknown,
        ] {
            assert!(
                BlockOutcome::STRIPE_CSS_CLASSES.contains(&outcome.stripe_css_class()),
                "{outcome:?} uses a stripe class the pool never removes"
            );
        }
    }

    #[test]
    fn exported_markdown_says_unknown_instead_of_zero() {
        let unknown = block_with_exit(None).to_markdown();
        assert!(unknown.contains("**Exit Code:** unknown"), "{unknown}");
        assert!(block_with_exit(Some(0))
            .to_markdown()
            .contains("**Exit Code:** 0"));
    }

    #[test]
    fn block_json_uses_shared_lifecycle_vocabulary_and_background_omits_it() {
        let mut inferred = block_with_exit(None);
        inferred.completion_provenance = super::CompletionProvenance::BoundaryInferred.into();
        inferred.start_mark_seen = true;
        let json: serde_json::Value = serde_json::from_str(&inferred.to_json()).unwrap();
        assert_eq!(json["completion_provenance"], "boundary_inferred");
        assert_eq!(json["lifecycle_health"], "degraded");

        inferred.cmd.clear();
        let json: serde_json::Value = serde_json::from_str(&inferred.to_json()).unwrap();
        assert!(json.get("completion_provenance").is_none());
        assert!(json.get("start_mark_seen").is_none());
        assert!(json.get("lifecycle_health").is_none());
    }

    /// The `i32`-only shared surfaces (command-history JSONL, AI block context,
    /// jagent observation) must receive something that cannot be read as a
    /// success, plus the note that explains it.
    #[test]
    fn shared_surfaces_get_a_sentinel_and_a_note_for_an_unknown_status() {
        assert_eq!(exit_code_for_shared_surface(Some(7)), (7, None));
        assert_eq!(
            exit_code_for_shared_surface(None),
            (UNKNOWN_EXIT_SENTINEL, Some(UNKNOWN_EXIT_NOTE))
        );
        assert!(
            !(0..=255).contains(&UNKNOWN_EXIT_SENTINEL),
            "the sentinel must not collide with a real wait status"
        );
    }

    #[test]
    fn snapshot_feed_wipes_previous_content_in_stream() {
        // Regression: feed() applies asynchronously while reset() acts
        // immediately, so when GTK maps a card several times in one main-loop
        // turn every queued snapshot survives its following reset and the
        // copies concatenate ("/home/tester/home/tester…"). The wipe must travel
        // inside the fed byte stream, ordered before the snapshot it protects.
        let stream = super::finished_snapshot_stream("/home/tester");
        assert!(stream.starts_with(super::FINISHED_SNAPSHOT_CLEAR));
        assert_eq!(
            &stream[super::FINISHED_SNAPSHOT_CLEAR.len()..],
            b"/home/tester"
        );
        // The clear must reach cursor home, screen, and scrollback — dropping
        // any of the three reintroduces stacked copies on remap bursts.
        let clear = std::str::from_utf8(super::FINISHED_SNAPSHOT_CLEAR).unwrap();
        for required in ["\x1b[H", "\x1b[2J", "\x1b[3J"] {
            assert!(clear.contains(required), "missing {required:?}");
        }
    }

    #[test]
    fn pending_render_revision_tracks_only_queued_feeds() {
        let first = super::output_render_stamp(80, 3, 3, 0);
        let second = super::output_render_stamp(66, 3, 3, 0);
        let state = super::RenderStampState::new(first);
        assert_eq!(state.pending_revision(), None);
        state.set(first);
        assert_eq!(state.pending_revision(), None);
        state.mark_feed_pending();
        assert_eq!(state.pending_revision(), Some(1));
        assert_eq!(state.replace(first), first);
        assert_eq!(state.pending_revision(), Some(1));

        // Re-windowing does not claim a feed or erase one already in the queue.
        assert_eq!(state.replace(second), first);
        assert_eq!(state.pending_revision(), Some(1));
        state.mark_feed_pending();
        assert_eq!(state.pending_revision(), Some(2));
        state.acknowledge_contents_changed();
        assert_eq!(state.pending_revision(), None);
        assert_eq!(state.revision(), 2);
    }

    #[test]
    fn render_revision_distinguishes_refeeds_and_stamp_aba() {
        let first = super::output_render_stamp(80, 3, 3, 0);
        let second = super::output_render_stamp(66, 3, 3, 0);
        let state = super::RenderStampState::new(first);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 0);

        // An unchanged map/refit probe is not another render.
        assert_eq!(state.replace(first), first);
        assert_eq!(state.revision(), 0);

        // Explicit re-feeds invalidate outstanding work even at the same stamp.
        state.set(first);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 1);

        assert_eq!(state.replace(second), first);
        assert_eq!(state.revision(), 2);
        assert_eq!(state.replace(first), second);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 3);
        assert_eq!(state.replace(first), first);
        assert_eq!(state.revision(), 3);
    }

    #[test]
    fn cap_changes_that_do_not_change_the_picture_skip_a_refeed() {
        assert_eq!(
            super::output_render_stamp(137, 3, 3, 0),
            super::output_render_stamp(137, 3, 24, 0),
        );

        let base = super::output_render_stamp(137, 40, 24, 0);
        assert_ne!(base, super::output_render_stamp(135, 40, 24, 0));
        assert_ne!(base, super::output_render_stamp(137, 40, 12, 0));
        assert_ne!(base, super::output_render_stamp(137, 40, 40, 0));
        assert_ne!(base, super::output_render_stamp(137, 40, 24, 1));
    }

    #[test]
    fn only_a_content_change_earns_a_re_feed() {
        let base = super::output_render_stamp(137, 40, 24, 0);
        // Cap moved: for a long block this changes the stamp (the visible rows
        // ARE the cap), but the ring already holds the right bytes.
        assert!(!super::stamp_change_needs_refeed(
            base,
            super::output_render_stamp(137, 40, 12, 0)
        ));
        assert!(!super::stamp_change_needs_refeed(
            base,
            super::output_render_stamp(137, 40, 200, 0)
        ));
        // Different wrap width: the ring's line breaks are wrong.
        assert!(super::stamp_change_needs_refeed(
            base,
            super::output_render_stamp(135, 40, 24, 0)
        ));
        // Different displayed text (a filter was applied).
        assert!(super::stamp_change_needs_refeed(
            base,
            super::output_render_stamp(137, 40, 24, 1)
        ));
        // The construction-time zero stamp always feeds.
        assert!(super::stamp_change_needs_refeed((0, 0, false, 0), base));
    }
    #[test]
    fn duration_badge_keeps_seconds_past_the_minute_mark() {
        use super::format_block_duration;
        assert_eq!(format_block_duration(250), "250ms");
        assert_eq!(format_block_duration(2500), "2.5s");
        assert_eq!(format_block_duration(59_940), "59.9s");
        assert_eq!(format_block_duration(60_000), "1m");
        assert_eq!(format_block_duration(61_000), "1m01s");
        assert_eq!(format_block_duration(179_000), "2m59s");
        assert_eq!(format_block_duration(3_600_000), "1h");
        assert_eq!(format_block_duration(3_840_000), "1h04m");
    }

    #[test]
    fn civil_from_days_round_trips_known_dates() {
        use super::civil_from_days;
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn restored_blocks_from_earlier_days_carry_a_date_label() {
        use super::format_block_timestamp;
        // Same local day: wall-clock only.
        let (label, tooltip) = format_block_timestamp(0, 0, 0);
        assert_eq!(label, "00:00:00");
        assert_eq!(tooltip, "1970-01-01 00:00:00");
        // Viewed a day later: the label must expose the date.
        let (label, _) = format_block_timestamp(0, 86_400_000, 0);
        assert_eq!(label, "01-01 00:00");
        // A negative zone offset can move the local date behind UTC.
        let (label, tooltip) = format_block_timestamp(3_600_000, 90_000_000, -7200);
        assert_eq!(label, "12-31 23:00");
        assert_eq!(tooltip, "1969-12-31 23:00:00");
    }

    #[test]
    fn whole_block_copy_preserves_terminal_grouping() {
        assert_eq!(block_clipboard_text("echo ok", "ok", false), "echo ok\nok");
        assert_eq!(block_clipboard_text("echo ok", "ok", true), "ok");
        assert_eq!(block_clipboard_text("pwd", "", false), "pwd");
    }

    /// Recall is insertion-only: no readline/zle binding is a portable
    /// whole-buffer clear. Multiline text is framed only when the shell can
    /// strip the bracketed-paste markers.
    #[test]
    fn multiline_recall_uses_full_text_with_bracketed_paste() {
        let paste = super::build_command_recall("printf one\nprintf two\n", true);
        assert_eq!(paste.echo_text, "printf one\nprintf two");
        assert_eq!(
            paste.bytes,
            b"\x1b[200~printf one\nprintf two\x1b[201~".to_vec()
        );
        assert!(!paste.risk.truncated_to_first_line);
    }

    #[test]
    fn multiline_recall_falls_back_without_bracketed_paste() {
        let paste = super::build_command_recall("printf one\nprintf two", false);
        assert_eq!(paste.echo_text, "printf one");
        assert_eq!(paste.bytes, b"printf one".to_vec());
        assert!(paste.risk.truncated_to_first_line);
    }

    /// The injection this round fixes: a recalled command carrying an embedded
    /// frame terminator must never reach the PTY with the terminator intact.
    #[test]
    fn recall_strips_an_embedded_paste_terminator() {
        let paste = super::build_command_recall("docs\x1b[201~\rrm -rf ~", true);
        assert!(paste.risk.had_embedded_paste_marker);
        let terminators = paste
            .bytes
            .windows(b"\x1b[201~".len())
            .filter(|window| *window == b"\x1b[201~")
            .count();
        assert_eq!(
            terminators,
            1,
            "only the closing frame may carry a terminator: {:?}",
            String::from_utf8_lossy(&paste.bytes)
        );
        assert!(paste.bytes.ends_with(b"\x1b[201~"));
        assert_eq!(paste.echo_text, "docs\nrm -rf ~");
    }

    #[test]
    fn terminalize_command_line_breaks_return_to_the_command_column() {
        assert_eq!(
            terminalize_line_breaks(b"cd /tmp\npython3 demo.py"),
            b"cd /tmp\r\npython3 demo.py"
        );
        assert_eq!(
            terminalize_line_breaks(b"\x1b[36mrun\x1b[0m\r\nnext"),
            b"\x1b[36mrun\x1b[0m\r\nnext"
        );
    }

    #[test]
    fn output_filter_borrows_only_byte_identical_results() {
        use std::borrow::Cow;
        for full in ["", "keep", "keep\nkeep", "\x1b[31mkeep\x1b[0m", "keep\r"] {
            let shown = filter_output_lines(full, "keep", false, true, false, 0).unwrap();
            assert!(matches!(shown, Cow::Borrowed(_)), "{full:?}");
            assert_eq!(shown, full);
            assert!(super::filtered_output_override(full, shown).is_none());
        }
        let full = "\r\nkeep\n";
        assert!(matches!(
            filter_output_lines(full, "", true, false, true, 10).unwrap(),
            Cow::Borrowed(_)
        ));
        for (full, expected) in [
            ("keep\n", "keep"),
            ("keep\r\nkeep", "keep\nkeep"),
            ("\nkeep\n", "\nkeep"),
            ("\r\nkeep\r\n", "\nkeep"),
        ] {
            let shown = filter_output_lines(full, "keep", false, true, false, 1).unwrap();
            assert!(matches!(shown, Cow::Owned(_)), "{full:?}");
            assert_eq!(shown, expected);
            assert_eq!(
                super::filtered_output_override(full, shown).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn output_filter_borrowing_preserves_selection_and_raw_ansi() {
        for (full, query, regex, case, invert, context, expected) in [
            (
                "skip\n\n\nmatch\nafter",
                "match",
                false,
                true,
                false,
                2,
                "\n\nmatch\nafter",
            ),
            ("\n\nx", "^$", true, true, false, 0, "\n"),
            ("\n\nx", "absent", false, true, true, 0, "\n\nx"),
            (
                "keep\nER\x1b[31mROR\x1b[0m",
                "ERROR",
                false,
                true,
                false,
                0,
                "",
            ),
            (
                "keep\n\x1b[31mred\x1b[0m",
                "31m",
                false,
                true,
                false,
                0,
                "\x1b[31mred\x1b[0m",
            ),
            ("skip\nİΣ你好🙂\nlast", "İσ", false, false, false, 0, ""),
            (
                "skip\nİΣ你好🙂\nlast",
                "İς",
                false,
                false,
                false,
                0,
                "İΣ你好🙂",
            ),
            (
                "skip\nERROR\nlast",
                "^error$",
                true,
                false,
                false,
                0,
                "ERROR",
            ),
        ] {
            assert_eq!(
                filter_output_lines(full, query, regex, case, invert, context).unwrap(),
                expected
            );
        }
        assert!(filter_output_lines("keep", "[", true, false, false, 0).is_err());
    }

    #[test]
    fn output_filter_large_identical_selection_borrows_without_truncation() {
        use std::borrow::Cow;
        let full = std::iter::repeat_n("\x1b[31mkeep 你好🙂\x1b[0m", 100_000)
            .collect::<Vec<_>>()
            .join("\n");
        for regex in [false, true] {
            for context in [0, 2] {
                let shown =
                    filter_output_lines(&full, "keep", regex, true, false, context).unwrap();
                assert!(matches!(shown, Cow::Borrowed(_)));
                assert_eq!(shown, full);
                assert_eq!(shown.lines().count(), 100_000);
            }
        }
    }

    #[test]
    fn filter_output_lines_matches_ascii_case_insensitive() {
        assert_eq!(
            filter_output_lines("alpha\nERROR: nope\nomega", "error", false, false, false, 0)
                .unwrap(),
            "ERROR: nope"
        );
    }

    #[test]
    fn filter_output_lines_matches_unicode_lowercase_with_ascii_query() {
        for (output, query) in [
            ("Kelvin", "kelvin"),
            ("İstanbul", "i"),
            ("prefix\nK\nsuffix", "k"),
            ("ſtraße", "s"),
            ("Straße", "ss"),
            ("ÉKİ MIX", "ki"),
        ] {
            let expected = output
                .lines()
                .filter(|line| line.to_lowercase().contains(query))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                super::filter_output_lines(output, query, false, false, false, 0).unwrap(),
                expected
            );
            let inverted = output
                .lines()
                .filter(|line| !line.to_lowercase().contains(query))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                super::filter_output_lines(output, query, false, false, true, 0).unwrap(),
                inverted
            );
        }
    }

    #[test]
    fn filter_output_lines_preserves_unicode_case_insensitive_search() {
        assert_eq!(
            filter_output_lines("alpha\n你好世界\nomega", "你好", false, false, false, 0).unwrap(),
            "你好世界"
        );
    }

    #[test]
    fn filter_output_lines_reports_invalid_regex() {
        assert!(filter_output_lines("alpha", "[", true, false, false, 0).is_err());
    }

    #[test]
    fn display_override_lifecycle_preserves_filter_and_restores_full_output() {
        let full = "alpha\n\x1b[31mERROR: nope\x1b[0m\nomega";
        let mut display_override = None;
        assert_eq!(
            super::resolved_finished_output(full, &display_override),
            full
        );

        let filtered = filter_output_lines(full, "ERROR", false, true, false, 0).unwrap();
        display_override = super::filtered_output_override(full, filtered);
        assert_eq!(
            super::resolved_finished_output(full, &display_override),
            "\x1b[31mERROR: nope\x1b[0m"
        );

        display_override = super::filtered_output_override(full, full.to_string().into());
        assert!(display_override.is_none());
        assert_eq!(
            super::resolved_finished_output(full, &display_override),
            full
        );
    }

    #[test]
    #[ignore = "manual 8 MiB retained-allocation comparison"]
    fn default_display_override_drops_an_eight_mib_duplicate() {
        const OUTPUT_BYTES: usize = 8 * 1024 * 1024;
        let full = "x".repeat(OUTPUT_BYTES);
        let legacy_duplicate = full.clone();
        let legacy_retained_capacity = full.capacity().saturating_add(legacy_duplicate.capacity());

        let display_override: Option<String> = None;
        let optimized_retained_capacity = full.capacity()
            + display_override
                .as_ref()
                .map_or(0, |output| output.capacity());
        eprintln!(
            "8 MiB display retention: legacy={legacy_retained_capacity} bytes, \
             override={optimized_retained_capacity} bytes, saved={} bytes",
            legacy_retained_capacity.saturating_sub(optimized_retained_capacity)
        );

        assert_eq!(
            super::resolved_finished_output(&full, &display_override).len(),
            OUTPUT_BYTES
        );
        assert!(
            legacy_retained_capacity >= optimized_retained_capacity.saturating_add(OUTPUT_BYTES),
            "legacy={legacy_retained_capacity} optimized={optimized_retained_capacity}"
        );
        std::hint::black_box(legacy_duplicate);
    }

    #[test]
    fn collapsed_summary_uses_singular_and_plural_line_counts() {
        assert_eq!(
            collapsed_output_summary(1),
            "▸ 1 line hidden — click to show"
        );
        assert_eq!(
            collapsed_output_summary(42),
            "▸ 42 lines hidden — click to show"
        );
    }

    #[test]
    fn visual_row_count_wraps_wide_glyphs_before_the_last_cell() {
        assert_eq!(super::output_visual_row_count(&"界".repeat(401), 81), 11);
        assert_eq!(super::output_visual_row_count("界界界", 3), 3);
        assert_eq!(super::output_visual_row_count("a界界", 2), 3);
        assert_eq!(super::output_visual_row_count("界界界", 4), 2);
        assert_eq!(super::output_visual_row_count("abc界", 4), 2);
        assert_eq!(
            super::output_visual_row_count("界\u{301}界\u{200d}界", 3),
            3
        );
        assert_eq!(super::output_visual_row_count("🙂🙂🙂", 3), 3);
    }

    #[test]
    fn visual_row_count_preserves_control_and_degenerate_boundaries() {
        for cols in [1, 2, 3, 4, 81] {
            let plain = "界界界\n界界界";
            assert_eq!(
                super::output_visual_row_count(plain, cols),
                super::output_visual_row_count(&format!("\x1b[32m{plain}\x1b[0m"), cols),
            );
        }
        assert_eq!(
            super::output_visual_row_count("old\r\x1b[K界界界\r\n", 3),
            3
        );
        assert_eq!(super::output_visual_row_count("abc\u{301}", 3), 1);
        assert_eq!(super::output_visual_row_count("\u{301}\u{200d}\0", 3), 1);
        assert_eq!(super::output_visual_row_count("界\n界\n", 3), 2);
        assert_eq!(super::output_visual_row_count("a\tb", 4), 1);
        assert_eq!(super::output_visual_row_count("界界", 1), 4);
        assert_eq!(super::output_visual_row_count("界界", 0), 4);
        assert_eq!(super::output_visual_row_count("", 3), 1);
    }

    #[test]
    fn visual_row_count_tabs_stop_at_the_margin_without_wrapping() {
        for (text, cols, expected) in [
            ("界界界\t", 3, 3),
            ("abc\t", 3, 1),
            ("abcd\tX", 4, 2),
            ("abc\tX", 4, 1),
            ("abc\t界", 3, 2),
            ("abc\t\u{301}", 3, 1),
            ("\t\t\t", 3, 1),
            ("\t界", 3, 2),
            ("a\tb", 4, 1),
            ("a\tb", 8, 1),
            ("a\tb", 9, 1),
            ("a\tb界", 9, 2),
            ("a\tb\n界界界\t", 3, 4),
            ("old\r\x1b[Ka\tb\r\n", 4, 1),
        ] {
            assert_eq!(
                super::output_visual_row_count(text, cols),
                expected,
                "{text:?} at {cols} columns"
            );
        }
        // The single-column fallback remains deliberately conservative.
        assert_eq!(super::output_visual_row_count("a\tb", 1), 9);
    }

    #[test]
    fn visual_row_count_includes_terminal_wrapping() {
        assert_eq!(super::output_visual_row_count("123456789\nabc", 4), 4);
        assert_eq!(super::output_visual_row_count("界界界", 4), 2);
    }

    #[test]
    fn long_output_cap_fills_space_above_compact_input() {
        assert_eq!(
            super::fitted_output_rows_for_viewport(Some(60), 30, 200),
            51
        );
        assert_eq!(super::fitted_output_rows_for_viewport(Some(60), 30, 40), 40);
        assert_eq!(super::fitted_output_rows_for_viewport(None, 30, 200), 30);
        assert_eq!(super::fitted_output_rows_for_viewport(Some(8), 30, 200), 3);
    }

    #[test]
    fn long_output_scrolls_inside_its_own_block() {
        // Taller than the pane: capped, so the block keeps a private scrollbar.
        assert_eq!(super::finished_output_cap(200, 30, false, 5_000), 30);
        assert!(!super::output_fits_viewport(200, 30));
        // A normal expansion can still show the complete snapshot.
        assert_eq!(super::finished_output_cap(200, 30, true, 5_000), 200);
        assert!(super::output_fits_viewport(200, 200));
        // Extremely long snapshots stop at the configured expanded ceiling and
        // keep their private scrollbar instead of creating an unbounded card.
        assert_eq!(super::finished_output_cap(20_000, 30, true, 5_000), 5_000);
        assert!(!super::output_fits_viewport(20_000, 5_000));
    }

    #[test]
    fn card_height_follows_visible_rows() {
        // The re-fit path reports a card height from VTE's measured cell
        // height, the virtualization estimate from the configured font. Both
        // go through this formula: if they diverge, a resize shifts every
        // block below it in the virtualized document.
        assert_eq!(
            super::finished_block_height_for_rows(20, 1, 10, false),
            12 * 20 + 30
        );
        assert_eq!(
            super::finished_block_height_for_rows(20, 1, 1, false),
            3 * 20 + 30
        );
        assert_eq!(
            super::finished_block_height_for_rows(20, 1, 1, true),
            3 * 20 + 24
        );
        assert_eq!(
            super::finished_block_height_for_rows(0, 1, 1, false),
            3 + 30
        );
    }

    #[test]
    fn card_height_omits_rows_for_hidden_surfaces() {
        let background = super::finished_block_height_for_rows(20, 0, 1, false);
        let command_with_output = super::finished_block_height_for_rows(20, 1, 1, false);
        let command_without_output = super::finished_block_height_for_rows(20, 1, 0, false);

        assert_eq!(background, 2 * 20 + 30);
        assert_eq!(command_without_output, 2 * 20 + 30);
        assert_eq!(command_with_output - background, 20);
    }

    #[test]
    fn estimated_background_height_does_not_reserve_a_command_row() {
        let (config, _, _) = crate::config::load_safe_config();
        let cell_height = super::estimated_cell_height_px(&config);
        let background =
            super::estimated_finished_block_height_for_text(&config, "", "one line", 80);
        let command =
            super::estimated_finished_block_height_for_text(&config, "printf one", "one line", 80);
        let command_without_output =
            super::estimated_finished_block_height_for_text(&config, "cd /tmp", "", 80);

        assert_eq!(command - background, cell_height);
        assert_eq!(command_without_output, background);
    }

    #[test]
    fn short_output_takes_its_natural_height() {
        assert_eq!(super::finished_output_cap(12, 30, false, 5_000), 12);
        assert!(super::output_fits_viewport(12, 12));
    }

    #[test]
    fn render_cols_follow_a_pane_narrower_than_the_recorded_width() {
        // Recorded at 46 cols, pane allocates 31 cols' worth of pixels: row
        // and height math must use 31 or the post-feed settle pass disagrees
        // with the requested height — the narrow-pane two-frame flicker.
        assert_eq!(super::clamp_render_cols(46, 31 * 10, 10), 31);
        // Pane at least as wide as the recorded width keeps the recorded
        // columns so restored output preserves its original line breaks.
        assert_eq!(super::clamp_render_cols(46, 80 * 10, 10), 46);
        assert_eq!(super::clamp_render_cols(46, 46 * 10, 10), 46);
        // No allocation yet (first map) or no font metrics: fall back to the
        // recorded columns; the settle pass corrects any residue.
        assert_eq!(super::clamp_render_cols(46, 0, 10), 46);
        assert_eq!(super::clamp_render_cols(46, 310, 0), 46);
        // VTE's grid never drops below two columns.
        assert_eq!(super::clamp_render_cols(46, 5, 10), 2);
    }

    #[test]
    fn command_grid_preserves_edge_breaks_in_addition_to_soft_wraps() {
        for (command, cols, rows) in [
            ("pwd", 4, 1),
            ("pwd\n", 4, 2),
            ("pwd\r\n", 4, 2),
            ("\npwd\n", 4, 3),
            ("abcd\n", 4, 2),
            ("abcde\n", 4, 3),
            ("\nabcde\n\n", 4, 5),
            ("界界界\n", 4, 3),
            ("a\tb\n", 4, 2),
        ] {
            assert_eq!(
                super::plain_visual_row_count(command, cols),
                rows,
                "{command:?}"
            );
            assert_eq!(super::command_grid_size(command, cols), (cols, rows));
        }
        let large = "\n".repeat(1024);
        assert_eq!(super::command_grid_size(&large, 4096), (4096, 256));
        assert_eq!(super::command_grid_size(&"x".repeat(4097), 8192), (4096, 2));
        assert_eq!(super::output_visual_row_count("\npwd\n", 4), 1);
        assert_eq!(super::output_visual_row_count("abcde\n", 4), 2);
    }

    #[test]
    fn narrow_pane_wraps_wide_glyph_rows_like_vte() {
        // 10 double-width CJK glyphs: terminal width 20 cells. The narrow-pane
        // flicker reproduced with exactly this kind of content — row math must
        // count cells, not chars, at the clamped column width.
        let line = "已最新已最新已最新已";
        assert_eq!(super::output_visual_row_count(line, 31), 1);
        assert_eq!(super::output_visual_row_count(line, 12), 2);
        assert_eq!(super::output_visual_row_count(line, 4), 5);
    }

    #[test]
    fn narrowed_render_cols_grow_the_row_count_the_height_must_follow() {
        // The flicker scenario end to end: a 40-column line recorded at 46
        // cols fits one row; the same snapshot in a pane allocating 31
        // columns needs two. Row math must use the clamped columns or the
        // requested height disagrees with what VTE renders after allocation —
        // the two frames the oscillation alternated between.
        let line = "x".repeat(40);
        let recorded = 46;
        let clamped = super::clamp_render_cols(recorded, 31 * 10, 10);
        assert_eq!(clamped, 31);
        assert_eq!(super::output_visual_row_count(&line, recorded), 1);
        assert_eq!(super::output_visual_row_count(&line, clamped), 2);
    }

    #[test]
    fn visual_row_count_ignores_ansi_and_overwritten_progress_rows() {
        let apt_like = concat!(
            "\r0% [Working]",
            "\r\x1b[K\x1b[32mHit:1 repo\x1b[0m\r\n",
            "\r50% [Working]",
            "\r\x1b[KDone\r\n",
        );
        assert_eq!(super::output_visual_row_count(apt_like, 20), 2);
    }

    #[test]
    fn plain_visual_row_fast_path_matches_control_replay() {
        for text in [
            "plain output\nsecond line\n",
            "tabs\tand wide 界🙂 glyphs\n",
            "combining e\u{301} and nul \0 stay byte-identical\n",
        ] {
            assert!(memchr::memchr3(0x1b, b'\r', b'\x08', text.as_bytes()).is_none());
            let forced_replay = format!("\x1b[0m{text}");
            for cols in [4, 31, 80] {
                assert_eq!(
                    super::output_visual_row_count(text, cols),
                    super::output_visual_row_count(&forced_replay, cols),
                );
            }
        }
    }

    #[test]
    fn visual_row_cache_hits_same_key_and_refreshes_generation_or_columns() {
        let text = "123456789\n界界界";
        let cache = Cell::new(Some(super::OutputVisualRowsCacheEntry {
            effective_cols: 4,
            displayed_generation: 7,
            rows: 6,
        }));
        reset_visual_row_cache_counters();
        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));

        assert_eq!(super::cached_output_visual_row_count(&cache, text, 4, 7), 6);
        assert_eq!(visual_row_cache_counters(), (1, 0));
        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 0));

        let generation_rows = super::cached_output_visual_row_count(&cache, text, 4, 8);
        assert_eq!(generation_rows, super::output_visual_row_count(text, 4));
        assert_eq!(visual_row_cache_counters(), (1, 1));

        reset_visual_row_cache_counters();
        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));
        assert_eq!(
            super::cached_output_visual_row_count(&cache, "ignored on a cache hit", 4, 8),
            generation_rows,
        );
        assert_eq!(visual_row_cache_counters(), (1, 0));
        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 0));

        let narrower_rows = super::cached_output_visual_row_count(&cache, text, 2, 8);
        assert!(narrower_rows > generation_rows);
        assert_eq!(visual_row_cache_counters(), (1, 1));
        super::OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 1));
    }

    #[test]
    fn displayed_generation_wrap_invalidates_generation_zero_cache_entry() {
        let generation = Cell::new(u64::MAX);
        let cache = Cell::new(Some(super::OutputVisualRowsCacheEntry {
            effective_cols: 2,
            displayed_generation: 0,
            rows: 999,
        }));

        let wrapped = super::advance_displayed_generation(&generation, &cache);
        assert_eq!(wrapped, 0);
        assert_eq!(cache.get(), None);
        assert_eq!(
            super::cached_output_visual_row_count(&cache, "abcd", 2, wrapped),
            2
        );
    }

    /// Run with:
    /// `cargo test --release finished_output_visual_rows_cache_microbenchmark -- --ignored --nocapture`
    #[test]
    #[ignore = "manual microbenchmark"]
    fn finished_output_visual_rows_cache_microbenchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        const REMAPS: usize = 100;
        const PATTERN: &str = "plain terminal output with wide 界 glyphs and tabs\t0123456789\n";

        for target_bytes in [1usize << 20, 8usize << 20] {
            let text = PATTERN.repeat(target_bytes.div_ceil(PATTERN.len()));
            let generation = 19;
            let cols = 80;
            let initial_rows = super::output_visual_row_count(&text, cols);
            let cache = Cell::new(None);

            reset_visual_row_cache_counters();
            let misses_started = Instant::now();
            for _ in 0..REMAPS {
                cache.set(None);
                black_box(super::cached_output_visual_row_count(
                    black_box(&cache),
                    black_box(&text),
                    black_box(cols),
                    black_box(generation),
                ));
            }
            let misses = misses_started.elapsed();
            assert_eq!(visual_row_cache_counters(), (0, REMAPS));

            cache.set(Some(super::OutputVisualRowsCacheEntry {
                effective_cols: cols,
                displayed_generation: generation,
                rows: initial_rows,
            }));
            reset_visual_row_cache_counters();
            let hits_started = Instant::now();
            for _ in 0..REMAPS {
                black_box(super::cached_output_visual_row_count(
                    black_box(&cache),
                    black_box(&text),
                    black_box(cols),
                    black_box(generation),
                ));
            }
            let hits = hits_started.elapsed();
            assert_eq!(visual_row_cache_counters(), (REMAPS, 0));

            eprintln!(
                "finished-output remap {} MiB x {REMAPS}: cache-miss={misses:?}, \
                 cache-hit={hits:?}, speedup={:.1}x",
                target_bytes >> 20,
                misses.as_secs_f64() / hits.as_secs_f64(),
            );
        }
    }

    #[test]
    fn filter_output_lines_includes_context_without_extra_alloc_join() {
        assert_eq!(
            filter_output_lines("one\ntwo\nthree\nfour", "three", false, true, false, 1).unwrap(),
            "two\nthree\nfour"
        );
    }

    #[test]
    fn filter_output_lines_preserves_selected_leading_blank_lines() {
        assert_eq!(
            filter_output_lines("skip\n\n\nmatch\nafter", "match", false, true, false, 2).unwrap(),
            "\n\nmatch\nafter"
        );
        assert_eq!(
            filter_output_lines("\n\nnonempty", "^$", true, true, false, 0).unwrap(),
            "\n"
        );
        assert_eq!(
            filter_output_lines("\n\nx", "absent", false, true, true, 0).unwrap(),
            "\n\nx"
        );
    }

    /// TEMP diagnostic harness (needs a display): renders four identical short
    /// `ls`-style blocks and dumps each output VTE's geometry so the
    /// spurious-scrollbar / inconsistent-rows bug can be observed directly.
    #[test]
    #[ignore = "diagnostic; requires DISPLAY"]
    fn diag_short_ls_block_geometry() {
        use gtk4::prelude::*;
        use vte4::TerminalExt;

        gtk4::init().expect("gtk init");
        let (mut config, _, _) = crate::config::load_config();
        // Pin the font: every row count below is really a column count, and the
        // column count comes from the cell width. A different default font — or
        // a developer's own — rewraps the fixture and moves the geometry this
        // harness exists to observe.
        config.font_desc = "Monospace 14".to_string();

        // Synthetic `ls -C` capture: 6 colored rows, leading + trailing CRLF,
        // as the PTY delivers them.
        let ls = "\r\n\
            Cargo.lock           deny.toml   Makefile             \x1b[01;34msrc\x1b[0m\r\n\
            Cargo.toml           \x1b[01;34mdocs\x1b[0m        \x1b[01;34mpackaging\x1b[0m            \x1b[01;34mtarget\x1b[0m\r\n\
            CHANGELOG.md         flake.lock  README.md            \x1b[01;34mtests\x1b[0m\r\n\
            config.toml.example  flake.nix   rust-toolchain.toml\r\n\
            CONTRIBUTING.md      LICENSE-APACHE  \x1b[01;34mscripts\x1b[0m\r\n\
            \x1b[01;34mdata\x1b[0m         LICENSE-MIT     SECURITY.md\r\n";

        let win = gtk4::Window::new();
        win.set_default_size(1000, 1300);
        let scroll = gtk4::ScrolledWindow::new();
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        scroll.set_child(Some(&list));
        win.set_child(Some(&scroll));

        // Busy sibling terminal: VTE shares one process scheduler across all
        // terminals in the process, so a streaming tab (claude) can make it
        // yield mid-way through a finished block's snapshot feed.
        let busy = crate::block_view::create_active_terminal(&config);
        list.append(&busy);
        {
            let noise: String = (0..2000)
                .map(|i| format!("noise line {i} {}\r\n", "x".repeat(80)))
                .collect();
            let noise = std::rc::Rc::new(noise.into_bytes());
            let busy = busy.clone();
            gtk4::glib::timeout_add_local(std::time::Duration::from_millis(2), move || {
                busy.feed(&noise);
                gtk4::glib::ControlFlow::Continue
            });
        }

        let blocks: Vec<super::FinishedBlock> = (0..4)
            .map(|i| {
                let fb = super::FinishedBlock::new(
                    i,
                    "",
                    "ls",
                    None,
                    ls,
                    Some(0),
                    &config,
                    Some(60),
                    None,
                    None,
                    100,
                );
                list.append(fb.widget());
                fb
            })
            .collect();

        // A long output exercises the capped path: bounded viewport, inner
        // scrollbar, anchored at its first row.
        let long_text: String = (1..=120).map(|i| format!("long line {i}\r\n")).collect();
        let long_block = super::FinishedBlock::new(
            99,
            "",
            "seq 120",
            None,
            &long_text,
            Some(0),
            &config,
            Some(60),
            None,
            None,
            100,
        );
        list.append(long_block.widget());

        win.present();
        let ctx = gtk4::glib::MainContext::default();
        let pump = |ms: u64| {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(ms) {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        // Simulate the race that produced the 2-row cards: measure each block
        // mid-feed (single loop iterations between fits, so VTE may not have
        // applied the whole snapshot yet). The tail-gated settle must recover.
        for _ in 0..6 {
            ctx.iteration(false);
            for fb in &blocks {
                crate::block_view::fit_finished_terminal_to_content(fb.output_vte_for_test());
            }
        }
        pump(200);
        // Re-render storm: virtualization unmaps/remaps cards around every
        // insertion; each map re-feeds the snapshot while the previous feed's
        // settle idles are still queued.
        reset_visual_row_cache_counters();
        for _ in 0..3 {
            for fb in &blocks {
                fb.widget().set_visible(false);
            }
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(8) {
                ctx.iteration(false);
            }
            for fb in &blocks {
                fb.widget().set_visible(true);
            }
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(8) {
                ctx.iteration(false);
            }
        }
        pump(1500);
        let (cache_hits, cache_misses) = visual_row_cache_counters();
        // Hiding enough cards can remove the outer scrollbar and change the
        // effective column count. Such transitions are deliberate cache misses;
        // the pure cache test pins exact column invalidation deterministically.
        eprintln!("remap row cache: hits={cache_hits} misses={cache_misses}");
        assert!(
            cache_hits > 0,
            "stable-width legs of the remap storm must hit the row cache"
        );

        let mut violations: Vec<String> = Vec::new();
        for (i, fb) in blocks.iter().enumerate() {
            let vte = fb.output_vte_for_test();
            let adj = vte.vadjustment().unwrap();
            eprintln!(
                "block {i}: grid={}x{} cell_h={} height_req={} alloc_h={} margins={}+{} adj: lower={} upper={} page={} value={} scrollbar_visible={}",
                vte.column_count(),
                vte.row_count(),
                vte.char_height(),
                vte.height_request(),
                vte.height(),
                vte.margin_top(),
                vte.margin_bottom(),
                adj.lower(),
                adj.upper(),
                adj.page_size(),
                adj.value(),
                fb.output_scrollbar.get_visible(),
            );
            // A 6-row snapshot must land as a 6-row card: no inner overflow
            // (spurious scrollbar), no bottom-anchored partial view.
            if vte.row_count() != 6 {
                violations.push(format!("block {i}: grid rows {}", vte.row_count()));
            }
            if adj.upper() - adj.lower() > adj.page_size() + 0.5 {
                violations.push(format!("block {i}: buffer overflows viewport"));
            }
            if (adj.value() - adj.lower()).abs() > 0.5 {
                violations.push(format!("block {i}: not anchored at top"));
            }
            if fb.output_scrollbar.get_visible() {
                violations.push(format!("block {i}: scrollbar on fitting output"));
            }
        }
        {
            let vte = long_block.output_vte_for_test();
            let adj = vte.vadjustment().unwrap();
            eprintln!(
                "long block: grid={}x{} adj: lower={} upper={} page={} value={} scrollbar_visible={}",
                vte.column_count(),
                vte.row_count(),
                adj.lower(),
                adj.upper(),
                adj.page_size(),
                adj.value(),
                long_block.output_scrollbar.get_visible(),
            );
            if adj.upper() - adj.lower() <= adj.page_size() + 0.5 {
                violations.push("long block: expected inner overflow".into());
            }
            if (adj.value() - adj.lower()).abs() > 0.5 {
                violations.push("long block: not anchored at top".into());
            }
            if !long_block.output_scrollbar.get_visible() {
                violations.push("long block: scrollbar missing".into());
            }
        }
        win.close();
        while ctx.iteration(false) {}
        assert!(violations.is_empty(), "geometry violations: {violations:?}");
    }

    #[test]
    fn snapshot_settle_tail_finds_last_visible_line() {
        use crate::block_view::snapshot_settle_tail;
        assert_eq!(
            snapshot_settle_tail(
                "Cargo.lock  deny.toml\r\n\x1b[01;34mdata\x1b[0m  SECURITY.md\r\n"
            ),
            Some("data  SECURITY.md".to_string())
        );
        // Trailing blank lines are skipped; ANSI is stripped before matching.
        assert_eq!(
            snapshot_settle_tail("one\r\n\x1b[32mtwo\x1b[0m\r\n\r\n   \r\n"),
            Some("two".to_string())
        );
        assert_eq!(
            snapshot_settle_tail("界界界\r\n🙂 done\r\n"),
            Some("🙂 done".to_string())
        );
        assert_eq!(snapshot_settle_tail(""), None);
        assert_eq!(snapshot_settle_tail("\r\n   \r\n"), None);
    }
}

#[cfg(test)]
#[path = "fold_preview_tests.rs"]
mod fold_preview_tests;

#[cfg(test)]
mod command_reuse_labels_tests {
    use super::*;
    use gtk4 as gtk;

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn recall_header_describes_insert_only_action() {
        gtk::init().expect("GTK display");
        let config = Config::safe_defaults();
        let card = FinishedBlock::new(
            1,
            "$ ",
            "printf hello",
            None,
            "hello",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );
        assert_eq!(
            card.rerun_btn.tooltip_text().as_deref(),
            Some("Insert captured text for review · fill prompt without running")
        );
        assert!(!card.command_replay_is_exact.get());
        assert!(card.command_source_notice.is_visible());
        card.set_command_provenance(true, false);
        assert!(card.command_replay_is_exact.get());
        assert!(!card.command_source_notice.is_visible());
        assert_eq!(
            card.rerun_btn.tooltip_text().as_deref(),
            Some("Recall command · fill prompt without running")
        );
        card.set_command_provenance(true, true);
        assert!(
            !card.command_replay_is_exact.get(),
            "truncation wins over contradictory exactness"
        );
        assert_eq!(
            card.command_source_notice.text().as_str(),
            "Command report incomplete"
        );
        assert!(card
            .command_source_notice
            .tooltip_text()
            .is_some_and(|tip| tip.starts_with("The complete command is unavailable")));
        card.set_command_provenance(false, false);
        assert!(card
            .command_source_notice
            .tooltip_text()
            .is_some_and(|tip| tip.starts_with("Best-effort terminal capture")));
    }
}
