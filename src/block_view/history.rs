//! Bounded, crash-safe persistence and restoration for Block-mode history.
//!
//! Persist the in-memory `block_data` deque to/from disk as length-prefixed
//! rkyv records (optional zstd). Truncate-on-save (not append) keeps the file
//! bounded, since the deque was already seeded from this file on startup.

#[cfg(test)]
use super::completed_block_retention_plan;
use super::zone_history;

pub(crate) mod archive;
use super::{
    next_block_id, BlockData, BlockFinishedCallback, TermView, MAX_COMPLETED_BLOCK_RETAINED_BYTES,
};
use crate::persistence::{self, PersistenceKey};
use gtk4::glib;
use gtk4::prelude::*;
use jterm_core::screen_replay::FinishedHistoryFrame;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::SystemTime;
use std::time::{Duration, Instant};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_ENCODED_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_DECODED_RECORD_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HISTORY_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_HISTORY_DECODED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_HISTORY_FRAMES: usize = 100_000;
const MAX_HISTORY_DECODE_DURATION: Duration = Duration::from_secs(5);
const MAX_SESSION_COMPONENT_BYTES: usize = 96;
const HISTORY_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const MAX_SCANNED_HISTORY_DIRECTORY_ENTRIES: usize = 4_096;

/// What answering the Block-history failure bar has to do for one pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRetryAction {
    /// The load failed, so the save is refusing on purpose. Saving again would
    /// refuse again — and must, or an unreadable file would become a licence to
    /// overwrite whatever is really on disk. Restart the load; the ordinary
    /// save path resumes from its result.
    ReloadFirst,
    /// A full volume, a permission change, a lock that never cleared, a
    /// revision that moved: a save that can simply be attempted again.
    SaveAgain,
}

fn history_retry_action(outcome: &HistoryLoadOutcome) -> HistoryRetryAction {
    match outcome {
        HistoryLoadOutcome::Failed { .. } => HistoryRetryAction::ReloadFirst,
        HistoryLoadOutcome::Idle | HistoryLoadOutcome::Pending | HistoryLoadOutcome::Loaded(_) => {
            HistoryRetryAction::SaveAgain
        }
    }
}

/// Persistence-worker label for a Block-history save.
///
/// Named rather than inline because the window routes this one operation to a
/// persistent surface with a retry instead of the ordinary eight-second toast:
/// its failures are fail-closed states that stay stuck until somebody acts, and
/// a toast that has already faded is not somebody acting.
pub(crate) const BLOCK_HISTORY_PERSIST_OPERATION: &str = "Save Block history";
const MAX_HISTORY_PROMPT_BYTES: usize = 64 * 1024;
const MAX_HISTORY_COMMAND_BYTES: usize = jterm_core::review_input::MAX_REVIEW_INPUT_BYTES;
const MAX_HISTORY_COMMAND_MARKUP_BYTES: usize = jterm_core::review_input::MAX_REVIEW_INPUT_BYTES;
const MAX_HISTORY_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_HISTORY_CWD_BYTES: usize = 16 * 1024;
const HISTORY_ZSTD_WINDOW_LOG_MAX: u32 = 24;
/// One decode can briefly own the 16 MiB encoded frame, a 16 MiB decompressed
/// archive, and the newly deserialized owned strings before either input Vec is
/// released. Reserve another 16 MiB for zstd/allocator scratch; the retained
/// result permit may legitimately be zero and cannot cover this peak.
const HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES: usize = 64 * 1024 * 1024;
/// Runtime-only save workspace. Pending closures are already charged for their
/// owned snapshots; the single worker reserves this only while it streams one
/// save. Half covers the worst overlap of one encoded frame, decode scratch,
/// two bounded BlockData values and target-codec serialization. Half covers
/// metadata for at most one complete incoming snapshot. Exact source revisions
/// are validated one record at a time and then discarded; stale sources are
/// rejected instead of being union-merged, so they never add candidate rows.
const HISTORY_SAVE_WORKING_ESTIMATED_BYTES: usize = 128 * 1024 * 1024;
const HISTORY_SAVE_RECORD_TRANSIENT_ESTIMATED_BYTES: usize = 64 * 1024 * 1024;
const HISTORY_SAVE_METADATA_BYTES_PER_RECORD: usize = 192;
const MAX_HISTORY_SAVE_CANDIDATE_RECORDS: usize = MAX_HISTORY_FRAMES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRevision {
    Missing,
    Present {
        device: u64,
        inode: u64,
        len: u64,
        modified_seconds: i64,
        modified_nanoseconds: i64,
    },
}

impl HistoryRevision {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self::Present {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
        }
    }
}

pub(super) struct LoadedHistory {
    blocks: Arc<Vec<BlockData>>,
    total_loaded: usize,
    /// `None` means this load did not observe every eligible disk record and
    /// therefore must reload before a normal save can authorize replacement.
    target_revision: Option<HistoryRevision>,
    retained_estimated_bytes: usize,
    _reservation: Option<persistence::EstimatedBytesReservation>,
}

#[derive(Clone)]
enum HistoryLoadOutcome {
    Idle,
    Pending,
    Loaded(Arc<LoadedHistory>),
    Failed {
        kind: io::ErrorKind,
        message: Arc<str>,
    },
}

struct HistoryLoadState {
    outcome: HistoryLoadOutcome,
    pre_apply_save_leases: usize,
    consume_requested: bool,
}

pub(super) struct HistoryLoadShared {
    state: Mutex<HistoryLoadState>,
    zone_persistence: Mutex<zone_history::SessionPersistence>,
    revision: Mutex<Option<HistoryRevision>>,
    applied: AtomicBool,
    discarded: AtomicBool,
    explicit_replace_epoch: AtomicU64,
    persisted_replace_epoch: AtomicU64,
}

impl Default for HistoryLoadShared {
    fn default() -> Self {
        Self {
            state: Mutex::new(HistoryLoadState {
                outcome: HistoryLoadOutcome::Idle,
                pre_apply_save_leases: 0,
                consume_requested: false,
            }),
            zone_persistence: Mutex::new(zone_history::SessionPersistence::default()),
            revision: Mutex::new(None),
            applied: AtomicBool::new(true),
            discarded: AtomicBool::new(false),
            explicit_replace_epoch: AtomicU64::new(0),
            persisted_replace_epoch: AtomicU64::new(0),
        }
    }
}

struct PreApplyHistorySaveLease {
    shared: Arc<HistoryLoadShared>,
}

impl Drop for PreApplyHistorySaveLease {
    fn drop(&mut self) {
        self.shared.release_pre_apply_save_lease();
    }
}

impl HistoryLoadShared {
    /// Cancel any in-flight restore and persist the user's explicit request to
    /// replace history. This intent is independent of load deletion authority:
    /// resource pressure may make ordinary saves require a complete reload,
    /// but must not make a successful Clear reappear on the next launch.
    pub(super) fn discard_for_explicit_clear(&self) {
        // compare_exchange_weak keeps this available on older Rust toolchains
        // without the now-deprecated fetch_update spelling.
        let mut epoch = self.explicit_replace_epoch.load(Ordering::Acquire);
        loop {
            let next = epoch
                .checked_add(1)
                .expect("explicit Block-history replacement epoch exhausted");
            match self.explicit_replace_epoch.compare_exchange_weak(
                epoch,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => epoch = observed,
            }
        }
        self.discarded.store(true, Ordering::Release);
        self.applied.store(true, Ordering::Release);
        let prior = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.consume_requested = true;
            (state.pre_apply_save_leases == 0)
                .then(|| std::mem::replace(&mut state.outcome, HistoryLoadOutcome::Idle))
        };
        drop(prior);
    }

    fn pending_explicit_replace_epoch(&self) -> Option<u64> {
        let requested = self.explicit_replace_epoch.load(Ordering::Acquire);
        let persisted = self.persisted_replace_epoch.load(Ordering::Acquire);
        (requested > persisted).then_some(requested)
    }

    fn mark_explicit_replace_persisted(&self, epoch: u64) {
        self.persisted_replace_epoch
            .fetch_max(epoch, Ordering::AcqRel);
    }

    fn begin(&self) {
        let prior = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            debug_assert_eq!(state.pre_apply_save_leases, 0);
            state.consume_requested = false;
            std::mem::replace(&mut state.outcome, HistoryLoadOutcome::Pending)
        };
        // LoadedHistory may own a persistence reservation. Its destructor must
        // never run while the history mutex is held: persistence replacement
        // drops save leases in the opposite lock order.
        drop(prior);
        self.discarded.store(false, Ordering::Release);
        self.applied.store(false, Ordering::Release);
    }

    fn complete(&self, result: &io::Result<Arc<LoadedHistory>>) {
        *self
            .revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = result
            .as_ref()
            .ok()
            .and_then(|loaded| loaded.target_revision);
        let outcome = match result {
            Ok(loaded) => HistoryLoadOutcome::Loaded(Arc::clone(loaded)),
            Err(error) => HistoryLoadOutcome::Failed {
                kind: error.kind(),
                message: Arc::from(error.to_string()),
            },
        };
        let prior = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = if self.discarded.load(Ordering::Acquire) {
                HistoryLoadOutcome::Idle
            } else {
                outcome
            };
            std::mem::replace(&mut state.outcome, next)
        };
        // See `begin`: both the displaced outcome and a discarded new result
        // can release a persistence permit, so drop them outside this mutex.
        drop(prior);
    }

    fn outcome(&self) -> HistoryLoadOutcome {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .outcome
            .clone()
    }

    fn revision(&self) -> Option<HistoryRevision> {
        *self
            .revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_revision(&self, revision: Option<HistoryRevision>) {
        *self
            .revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = revision;
    }

    fn acquire_pre_apply_save_lease(self: &Arc<Self>) -> Option<PreApplyHistorySaveLease> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.applied.load(Ordering::Acquire) || self.discarded.load(Ordering::Acquire) {
            return None;
        }
        state.pre_apply_save_leases = state
            .pre_apply_save_leases
            .checked_add(1)
            .expect("pre-apply history save lease count exhausted");
        Some(PreApplyHistorySaveLease {
            shared: Arc::clone(self),
        })
    }

    fn release_pre_apply_save_lease(&self) {
        let prior = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.pre_apply_save_leases = state
                .pre_apply_save_leases
                .checked_sub(1)
                .expect("pre-apply history save lease accounting underflow");
            (state.pre_apply_save_leases == 0
                && state.consume_requested
                && (self.discarded.load(Ordering::Acquire)
                    || !matches!(state.outcome, HistoryLoadOutcome::Failed { .. })))
            .then(|| std::mem::replace(&mut state.outcome, HistoryLoadOutcome::Idle))
        };
        drop(prior);
    }

    /// Mark the outcome consumed. A save which snapshotted the UI before apply
    /// holds a lease, keeping LoadedHistory (and its reservation) alive until
    /// that closure has streamed its prefix or its rejected task is dropped.
    fn mark_applied_and_consume(&self) {
        let prior = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.applied.store(true, Ordering::Release);
            state.consume_requested = true;
            // Failed carries no retained document. Keep its diagnostic so
            // a later explicit Retry reloads, even after GTK applied the error.
            (state.pre_apply_save_leases == 0
                && (self.discarded.load(Ordering::Acquire)
                    || !matches!(state.outcome, HistoryLoadOutcome::Failed { .. })))
            .then(|| std::mem::replace(&mut state.outcome, HistoryLoadOutcome::Idle))
        };
        drop(prior);
    }
}

fn decode_zstd_bounded(data: &[u8], max_decoded_bytes: u64) -> io::Result<Vec<u8>> {
    let mut decoder =
        zstd::Decoder::new(data).map_err(|error| io::Error::other(error.to_string()))?;
    // `Read::take` bounds produced bytes but not zstd's internal history
    // window. Refuse frames which advertise more working memory than one
    // maximum decoded record before the first read can allocate that window.
    decoder.window_log_max(HISTORY_ZSTD_WINDOW_LOG_MAX)?;
    let mut decoded = Vec::new();
    decoder
        .take(max_decoded_bytes + 1)
        .read_to_end(&mut decoded)?;
    if decoded.len() as u64 > max_decoded_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("block history record expands beyond {max_decoded_bytes} bytes"),
        ));
    }
    Ok(decoded)
}

/// Exact schema immediately before the finished card's output notice was
/// persisted. Its records carry `BLOCK_LIFECYCLE_SCHEMA_V3`, which the current
/// shape's schema check refuses, so they are decoded through this layout.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LegacyBlockDataV3 {
    id: u64,
    prompt: String,
    cmd: String,
    cmd_markup: Option<String>,
    output: String,
    exit_code: Option<i32>,
    lifecycle_schema: u32,
    completion_provenance: super::CompletionProvenanceWire,
    start_mark_seen: bool,
    estimated_height: i32,
    line_count: usize,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<String>,
    cols: u16,
    command_exact: bool,
    command_truncated: bool,
}

impl From<LegacyBlockDataV3> for BlockData {
    fn from(legacy: LegacyBlockDataV3) -> Self {
        Self {
            id: legacy.id,
            prompt: legacy.prompt,
            cmd: legacy.cmd,
            cmd_markup: legacy.cmd_markup,
            output: legacy.output,
            exit_code: legacy.exit_code,
            lifecycle_schema: super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: legacy.completion_provenance,
            start_mark_seen: legacy.start_mark_seen,
            estimated_height: legacy.estimated_height,
            line_count: legacy.line_count,
            start_time_ms: legacy.start_time_ms,
            end_time_ms: legacy.end_time_ms,
            duration_ms: legacy.duration_ms,
            cwd: legacy.cwd,
            cols: legacy.cols,
            command_exact: legacy.command_exact,
            command_truncated: legacy.command_truncated,
            output_notice: None,
            output_source: None,
            finished_document: None,
        }
    }
}

/// Exact schema immediately before lifecycle provenance was persisted.
/// Keeping this separate from the older bare-i32 V1 prevents a normal recent
/// history file from becoming undecodable when BlockData's archive grows.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LegacyBlockDataV2 {
    id: u64,
    prompt: String,
    cmd: String,
    cmd_markup: Option<String>,
    output: String,
    exit_code: Option<i32>,
    estimated_height: i32,
    line_count: usize,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<String>,
    cols: u16,
}

impl From<LegacyBlockDataV2> for BlockData {
    fn from(legacy: LegacyBlockDataV2) -> Self {
        let is_background = legacy.cmd.trim().is_empty();
        let trusted_completion = !is_background && legacy.exit_code.is_some();
        Self {
            id: legacy.id,
            prompt: legacy.prompt,
            cmd: legacy.cmd,
            cmd_markup: legacy.cmd_markup,
            output: legacy.output,
            exit_code: (!is_background).then_some(legacy.exit_code).flatten(),
            lifecycle_schema: super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: if trusted_completion {
                super::CompletionProvenance::JournalRecovered
            } else {
                super::CompletionProvenance::Unknown
            }
            .into(),
            start_mark_seen: trusted_completion,
            estimated_height: legacy.estimated_height,
            line_count: legacy.line_count,
            start_time_ms: trusted_completion.then_some(legacy.start_time_ms).flatten(),
            end_time_ms: trusted_completion.then_some(legacy.end_time_ms).flatten(),
            duration_ms: trusted_completion.then_some(legacy.duration_ms).flatten(),
            cwd: legacy.cwd,
            cols: legacy.cols,
            // Legacy snapshots predate command-text provenance: fail closed.
            command_exact: false,
            command_truncated: false,
            output_notice: None,
            output_source: None,
            finished_document: None,
        }
    }
}

/// The record shape every save before round 8 used: `exit_code` was a bare
/// `i32`, so zero conflated success with an unreported status. Kept only so
/// those files still decode without silently dropping the user's history.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LegacyBlockDataV1 {
    id: u64,
    prompt: String,
    cmd: String,
    cmd_markup: Option<String>,
    output: String,
    exit_code: i32,
    estimated_height: i32,
    line_count: usize,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<String>,
    cols: u16,
}

impl From<LegacyBlockDataV1> for BlockData {
    fn from(legacy: LegacyBlockDataV1) -> Self {
        let is_background = legacy.cmd.trim().is_empty();
        let trusted_completion = !is_background && legacy.exit_code != 0;
        Self {
            id: legacy.id,
            prompt: legacy.prompt,
            cmd: legacy.cmd,
            cmd_markup: legacy.cmd_markup,
            output: legacy.output,
            // Zero cannot distinguish success from an unreported status and
            // is therefore normalized to None; a nonzero legacy code is
            // unambiguous evidence of a reported completion.
            exit_code: trusted_completion.then_some(legacy.exit_code),
            lifecycle_schema: super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: if trusted_completion {
                super::CompletionProvenance::JournalRecovered
            } else {
                super::CompletionProvenance::Unknown
            }
            .into(),
            start_mark_seen: trusted_completion,
            estimated_height: legacy.estimated_height,
            line_count: legacy.line_count,
            start_time_ms: trusted_completion.then_some(legacy.start_time_ms).flatten(),
            end_time_ms: trusted_completion.then_some(legacy.end_time_ms).flatten(),
            duration_ms: trusted_completion.then_some(legacy.duration_ms).flatten(),
            cwd: legacy.cwd,
            cols: legacy.cols,
            // Legacy snapshots predate command-text provenance: fail closed.
            command_exact: false,
            command_truncated: false,
            output_notice: None,
            output_source: None,
            finished_document: None,
        }
    }
}

/// Current schema first, then the pre-round-8 layout. Order matters: a current
/// frame must never be squeezed through the legacy shape.
fn decode_rkyv_body(data: &[u8]) -> Option<BlockData> {
    rkyv::from_bytes::<BlockData, rkyv::rancor::Error>(data)
        .ok()
        .filter(|block| block.lifecycle_schema == super::blocks::BLOCK_LIFECYCLE_SCHEMA)
        .or_else(|| {
            rkyv::from_bytes::<LegacyBlockDataV3, rkyv::rancor::Error>(data)
                .ok()
                .filter(|block| block.lifecycle_schema == super::blocks::BLOCK_LIFECYCLE_SCHEMA_V3)
                .map(BlockData::from)
        })
        .or_else(|| {
            rkyv::from_bytes::<LegacyBlockDataV2, rkyv::rancor::Error>(data)
                .ok()
                .map(BlockData::from)
        })
        .or_else(|| {
            rkyv::from_bytes::<LegacyBlockDataV1, rkyv::rancor::Error>(data)
                .ok()
                .map(BlockData::from)
        })
        .map(normalize_block_lifecycle)
}

fn decode_rkyv_block(data: &[u8]) -> Option<BlockData> {
    let frame = FinishedHistoryFrame::read(data);
    if let Some(mut block) = decode_rkyv_body(frame.record) {
        block.finished_document = frame.document(&block.output).map(Arc::new);
        block.output_source = match block.finished_document.as_deref() {
            Some(document) => document.output_source(),
            None => frame.output_source(),
        };
        Some(block)
    } else if frame.record.len() != data.len() {
        decode_rkyv_body(data)
    } else {
        None
    }
}

fn attach_finished_document<'a>(block: &BlockData, body: &'a [u8]) -> Cow<'a, [u8]> {
    if let Some(document) = block.finished_document.as_deref() {
        let frame = document.attach(&block.output, body);
        if matches!(frame, Cow::Owned(_)) {
            return frame;
        }
    }
    block
        .output_source
        .as_ref()
        .map_or(Cow::Borrowed(body), |source| {
            FinishedHistoryFrame::attach_source(source, body)
        })
}

fn normalize_block_lifecycle(mut block: BlockData) -> BlockData {
    if block.is_background() {
        block.exit_code = None;
        block.completion_provenance = super::CompletionProvenance::Unknown.into();
        block.start_mark_seen = false;
    }
    if block.is_background() || !block.timing_is_authoritative() {
        block.start_time_ms = None;
        block.end_time_ms = None;
        block.duration_ms = None;
    }
    block
}

fn validate_block_fields(block: &BlockData) -> io::Result<()> {
    let valid = block.prompt.len() <= MAX_HISTORY_PROMPT_BYTES
        && block.cmd.len() <= MAX_HISTORY_COMMAND_BYTES
        && block
            .cmd_markup
            .as_ref()
            .is_none_or(|markup| markup.len() <= MAX_HISTORY_COMMAND_MARKUP_BYTES)
        && block
            .output_notice
            .as_ref()
            .is_none_or(|notice| notice.len() <= 128)
        && block.output.len() <= MAX_HISTORY_OUTPUT_BYTES
        && block
            .cwd
            .as_ref()
            .is_none_or(|cwd| cwd.len() <= MAX_HISTORY_CWD_BYTES);
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Block-history record exceeds a field-specific display/runtime limit",
        ))
    }
}

/// History frames predate an on-disk codec marker. Try the configured codec
/// first, then the alternate representation so toggling compression never makes
/// the previous session look corrupt.
fn decode_block_record(data: &[u8], prefer_compressed: bool) -> io::Result<(BlockData, usize)> {
    let decode_as = |compressed: bool| -> io::Result<(BlockData, usize)> {
        let decoded = if compressed {
            decode_zstd_bounded(data, MAX_DECODED_RECORD_BYTES)?
        } else {
            if data.len() as u64 > MAX_DECODED_RECORD_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "raw Block-history record exceeds the decoded record limit",
                ));
            }
            data.to_vec()
        };
        let decoded_len = decoded.len();
        let block = decode_rkyv_block(&decoded).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Block-history rkyv record",
            )
        })?;
        validate_block_fields(&block)?;
        Ok((block, decoded_len))
    };

    decode_as(prefer_compressed)
        .or_else(|_| decode_as(!prefer_compressed))
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Block-history frame is neither a valid raw nor bounded zstd record",
            )
        })
}

fn history_load_limit(lazy_load_threshold: usize, max_visible_blocks: usize) -> usize {
    lazy_load_threshold.min(max_visible_blocks)
}

/// Persisted IDs are process-local implementation details. Reusing them after a
/// restart collides with the global allocator (which starts from zero again), so
/// restore every record with a fresh runtime ID before exposing it to selection,
/// deletion, bookmarks, search, and export.
fn refresh_loaded_block_ids(blocks: &mut VecDeque<BlockData>) {
    for block in blocks {
        block.id = next_block_id();
    }
}

/// Config loading owns path validation and `~/` expansion. Keep this final
/// consumer boundary fail-closed so a future in-memory caller cannot silently
/// reintroduce cwd-relative Block history.
fn absolute_history_path(path: &str) -> io::Result<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Block history path must be normalized to an absolute path",
        ));
    }
    Ok(path)
}

/// Kept only to exercise the old filename filter in tests. Runtime saves must
/// not prune siblings by mtime: an open or restorable pane can legitimately go
/// longer than this without saving, and deleting its file makes its revisioned
/// next save fail closed after the data is already gone.
#[cfg(test)]
const STALE_SESSION_HISTORY_MAX_AGE: std::time::Duration =
    std::time::Duration::from_secs(30 * 24 * 3600);

/// Encode a session id injectively into filename-safe ASCII. Generated ids are
/// already safe and retain their old names; user-edited bytes use `~HH`
/// escapes. Pathological ids switch to a fixed SHA-256 name before they can
/// approach a filesystem's `NAME_MAX` limit. `~H` cannot be produced by the
/// escape grammar, so hashed names cannot collide with directly encoded ones.
fn sanitize_session_component(session_id: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(session_id.len().min(MAX_SESSION_COMPONENT_BYTES));
    for &byte in session_id.as_bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
        let added = if safe { 1 } else { 3 };
        if encoded.len() + added > MAX_SESSION_COMPONENT_BYTES {
            let digest =
                glib::compute_checksum_for_data(glib::ChecksumType::Sha256, session_id.as_bytes())
                    .expect("GLib must support SHA-256");
            return format!("~H{digest}");
        }
        if safe {
            encoded.push(byte as char);
        } else {
            encoded.push('~');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

/// Per-tab history file derived from the configured path: `<stem>-<sid>.<ext>`
/// in the same directory. The configured path itself was previously shared by
/// every tab, so concurrent tabs overwrote each other's history on close
/// (last close wins); keying the file by the tab's persistent session id gives
/// each restored tab its own history.
fn per_session_history_path(base: &Path, session_id: &str) -> PathBuf {
    history_path_with_component(base, &sanitize_session_component(session_id))
}

fn history_path_with_component(base: &Path, component: &str) -> PathBuf {
    let stem = base
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "blocks".to_string());
    let name = match base.extension() {
        Some(ext) => format!("{stem}-{component}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{component}"),
    };
    base.with_file_name(name)
}

// Reserve the former Unified namespace. A user-edited session id can be
// the literal "zones" or "zones-<session>" and would otherwise alias an
// unowned archive or another pane's Unified history. "~7A" cannot occur at
// the start of a normal encoded session id: ASCII 'Z' is written literally.
fn block_history_path(base: &Path, session_id: &str) -> PathBuf {
    if session_id == "zones" || session_id.starts_with("zones-") {
        let encoded = sanitize_session_component(session_id);
        return history_path_with_component(base, &format!("~7A{encoded}"));
    }
    per_session_history_path(base, session_id)
}

fn legacy_zone_path(base: &Path) -> PathBuf {
    history_path_with_component(base, "zones")
}

/// Remove sibling per-session history files that have not been touched within
/// `max_age`. Only names matching this base's `<stem>-*.<ext>` shape are
/// candidates; `keep` (the file just written) always survives.
#[cfg(test)]
fn prune_stale_session_histories(base: &Path, keep: &Path, max_age: std::time::Duration) {
    let Some(parent) = base.parent() else {
        return;
    };
    let Some(stem) = base.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
        return;
    };
    let prefix = format!("{stem}-");
    let extension = base
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned());
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let now = SystemTime::now();
    for (index, entry) in entries.enumerate() {
        if index >= MAX_SCANNED_HISTORY_DIRECTORY_ENTRIES {
            log::warn!(
                "stopped pruning Block-history directory {} after {} entries",
                parent.display(),
                MAX_SCANNED_HISTORY_DIRECTORY_ENTRIES
            );
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path == keep || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        if path
            .extension()
            .map(|ext| ext.to_string_lossy().into_owned())
            != extension
        {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= max_age);
        if stale {
            if let Err(error) = fs::remove_file(&path) {
                log::warn!("prune stale block history {}: {error}", path.display());
            }
        }
    }
}

fn temp_file_name(target: &Path) -> io::Result<OsString> {
    let file_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("history path has no file name: {}", target.display()),
        )
    })?;
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(format!(".tmp-{}-{sequence}", std::process::id()));
    Ok(name)
}

fn lock_file_name(target: &Path) -> io::Result<OsString> {
    let file_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("history path has no file name: {}", target.display()),
        )
    })?;
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(".lock");
    Ok(name)
}

fn parent_path(target: &Path) -> &Path {
    target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn relative_name_cstring(target: &Path, label: &str) -> io::Result<CString> {
    let name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} path has no file name: {}", target.display()),
        )
    })?;
    CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} file name contains NUL"),
        )
    })
}

fn os_name_cstring(name: &std::ffi::OsStr, label: &str) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} file name contains NUL"),
        )
    })
}

/// Create a private missing parent, then validate and retain its final inode.
/// A group/world-writable namespace cannot protect a persistent lock filename
/// or an atomic replacement from another uid replacing directory entries.
fn open_parent_directory(target: &Path) -> io::Result<File> {
    let parent = parent_path(target);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(parent)?;
    open_existing_parent_directory(target)
}

fn open_existing_parent_directory(target: &Path) -> io::Result<File> {
    let parent = parent_path(target);
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_CLOEXEC | nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(parent)?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Block history parent is not a directory: {}",
                parent.display()
            ),
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() }
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Block history parent must be owned by the current user and not group/world writable: {}",
                parent.display()
            ),
        ));
    }
    Ok(directory)
}

fn validate_regular_user_file(file: &File, path: &Path, label: &str) -> io::Result<fs::Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not a regular file: {}", path.display()),
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{label} is not owned by the current user: {}",
                path.display()
            ),
        ));
    }
    if metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{label} has multiple hard links: {}", path.display()),
        ));
    }
    Ok(metadata)
}

fn open_history_file(path: &Path) -> io::Result<Option<(File, fs::Metadata)>> {
    let directory = open_parent_directory(path)?;
    open_history_file_in_directory(&directory, path)
}

fn open_history_file_in_directory(
    directory: &File,
    path: &Path,
) -> io::Result<Option<(File, fs::Metadata)>> {
    let name = relative_name_cstring(path, "Block history")?;
    // SAFETY: `name` and the retained directory descriptor remain live for
    // the call; ownership of a successful descriptor is transferred once.
    let descriptor = unsafe {
        nix::libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            nix::libc::O_RDONLY
                | nix::libc::O_CLOEXEC
                | nix::libc::O_NOFOLLOW
                | nix::libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: `descriptor` is newly returned and uniquely owned.
    let file = unsafe { File::from_raw_fd(descriptor) };
    let metadata = validate_regular_user_file(&file, path, "Block history")?;
    if metadata.len() > MAX_HISTORY_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "Block history is {} bytes, exceeding the {} byte limit: {}",
                metadata.len(),
                MAX_HISTORY_FILE_BYTES,
                path.display()
            ),
        ));
    }
    Ok(Some((file, metadata)))
}

fn try_lock_exclusive(file: &File) -> io::Result<bool> {
    // SAFETY: file owns a live descriptor and flock retains no pointer.
    let result =
        unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error
        .raw_os_error()
        .is_some_and(|code| code == nix::libc::EAGAIN || code == nix::libc::EWOULDBLOCK)
    {
        Ok(false)
    } else {
        Err(error)
    }
}

fn lock_with_timeout(file: &File, deadline: Instant) -> io::Result<()> {
    loop {
        match try_lock_exclusive(file)? {
            true => return Ok(()),
            false if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            false => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for the Block-history lock",
                ));
            }
        }
    }
}

fn unlock(file: &File) {
    // SAFETY: file owns a live descriptor for this call.
    if unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_UN) } != 0 {
        log::warn!(
            "failed to unlock Block-history file: {}",
            io::Error::last_os_error()
        );
    }
}

struct HistoryFileLock {
    directory: File,
    file: File,
}

impl HistoryFileLock {
    fn acquire(target: &Path) -> io::Result<Self> {
        Self::acquire_with_timeout(target, HISTORY_LOCK_TIMEOUT)
    }

    fn acquire_with_timeout(target: &Path, timeout: Duration) -> io::Result<Self> {
        let directory = open_parent_directory(target)?;
        let deadline = Instant::now() + timeout;
        // Lock the directory as well as the persistent lock inode. This keeps
        // cooperating writers serialized even if a stale process replaces the
        // lock filename between opens.
        lock_with_timeout(&directory, deadline)?;

        let lock_name = lock_file_name(target)?;
        let path = parent_path(target).join(&lock_name);
        let lock_name = os_name_cstring(&lock_name, "Block-history lock")?;
        // SAFETY: the name is relative to the retained validated directory;
        // ownership of a successful descriptor is transferred exactly once.
        let descriptor = unsafe {
            nix::libc::openat(
                directory.as_raw_fd(),
                lock_name.as_ptr(),
                nix::libc::O_CREAT
                    | nix::libc::O_RDWR
                    | nix::libc::O_CLOEXEC
                    | nix::libc::O_NOFOLLOW
                    | nix::libc::O_NONBLOCK,
                0o600,
            )
        };
        if descriptor < 0 {
            let error = io::Error::last_os_error();
            unlock(&directory);
            return Err(error);
        }
        // SAFETY: `descriptor` is newly returned and uniquely owned.
        let file = unsafe { File::from_raw_fd(descriptor) };
        if let Err(error) = validate_regular_user_file(&file, &path, "Block-history lock") {
            unlock(&directory);
            return Err(error);
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        if let Err(error) = lock_with_timeout(&file, deadline) {
            unlock(&directory);
            return Err(error);
        }
        Ok(Self { directory, file })
    }
}

impl Drop for HistoryFileLock {
    fn drop(&mut self) {
        unlock(&self.file);
        unlock(&self.directory);
    }
}

/// Write a replacement beside `target`, sync it, then atomically rename it over
/// the old file. Keeping the temporary file in the same directory guarantees
/// that the rename cannot cross filesystems. A failed encoder leaves the old
/// history intact and removes its incomplete temporary file.
pub(super) fn atomic_write(
    target: &Path,
    write_contents: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let parent_directory = open_parent_directory(target)?;
    atomic_write_in_directory(&parent_directory, target, write_contents)
}

fn atomic_write_in_directory(
    parent_directory: &File,
    target: &Path,
    write_contents: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let target_name = relative_name_cstring(target, "Block history")?;

    // Create, publish, and clean up relative to the same retained directory
    // inode. Swapping the parent pathname after validation cannot redirect a
    // write or make a temporary file escape into another namespace.
    let mut created = None;
    for _ in 0..128 {
        let temp_name = temp_file_name(target)?;
        let temp_name_c = os_name_cstring(&temp_name, "temporary Block history")?;
        // SAFETY: all names and the directory descriptor are live for the
        // call; a successful descriptor is returned to the caller.
        let descriptor = unsafe {
            nix::libc::openat(
                parent_directory.as_raw_fd(),
                temp_name_c.as_ptr(),
                nix::libc::O_WRONLY
                    | nix::libc::O_CREAT
                    | nix::libc::O_EXCL
                    | nix::libc::O_CLOEXEC
                    | nix::libc::O_NOFOLLOW,
                0o600,
            )
        };
        if descriptor >= 0 {
            created = Some((temp_name_c, descriptor));
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let (temp_name_c, descriptor) = created.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a temporary Block-history file",
        )
    })?;
    // SAFETY: `descriptor` is newly returned and uniquely owned.
    let mut temp = unsafe { File::from_raw_fd(descriptor) };
    let written = write_contents(&mut temp)
        .and_then(|()| temp.flush())
        .and_then(|()| temp.sync_all());
    drop(temp);
    if let Err(error) = written {
        // SAFETY: the name is relative to the retained directory and unlinkat
        // retains no pointers.
        unsafe {
            nix::libc::unlinkat(parent_directory.as_raw_fd(), temp_name_c.as_ptr(), 0);
        }
        return Err(error);
    }
    // SAFETY: source and destination are relative to the same retained
    // directory inode and renameat retains no pointers.
    if unsafe {
        nix::libc::renameat(
            parent_directory.as_raw_fd(),
            temp_name_c.as_ptr(),
            parent_directory.as_raw_fd(),
            target_name.as_ptr(),
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        // SAFETY: see the cleanup above.
        unsafe {
            nix::libc::unlinkat(parent_directory.as_raw_fd(), temp_name_c.as_ptr(), 0);
        }
        return Err(error);
    }

    // Persist the directory entry as well as the file contents. Directory
    // syncing is supported on the Unix platforms forge targets.
    parent_directory.sync_all()
}

/// Create a private read/write spool in the retained history directory and
/// unlink its name immediately. The descriptor remains usable for seek/copy,
/// while every failure path (including panic/process exit) lets the filesystem
/// reclaim the staging bytes without a pathname cleanup race.
fn create_unlinked_spool(parent_directory: &File, target: &Path) -> io::Result<File> {
    for _ in 0..128 {
        let temp_name = temp_file_name(target)?;
        let temp_name_c = os_name_cstring(&temp_name, "Block-history spool")?;
        // SAFETY: the name is relative to the retained directory; a successful
        // descriptor is uniquely transferred into File below.
        let descriptor = unsafe {
            nix::libc::openat(
                parent_directory.as_raw_fd(),
                temp_name_c.as_ptr(),
                nix::libc::O_RDWR
                    | nix::libc::O_CREAT
                    | nix::libc::O_EXCL
                    | nix::libc::O_CLOEXEC
                    | nix::libc::O_NOFOLLOW,
                0o600,
            )
        };
        if descriptor < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(error);
        }
        // SAFETY: descriptor is newly returned and uniquely owned.
        let file = unsafe { File::from_raw_fd(descriptor) };
        // SAFETY: the same retained directory and live C string are used; the
        // open descriptor remains valid after unlink.
        if unsafe { nix::libc::unlinkat(parent_directory.as_raw_fd(), temp_name_c.as_ptr(), 0) }
            != 0
        {
            let error = io::Error::last_os_error();
            drop(file);
            // Best-effort cleanup if the first unlink failed transiently.
            unsafe {
                nix::libc::unlinkat(parent_directory.as_raw_fd(), temp_name_c.as_ptr(), 0);
            }
            return Err(error);
        }
        return Ok(file);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a temporary Block-history spool",
    ))
}

fn push_bounded_back<T>(items: &mut VecDeque<T>, item: T, limit: usize) {
    if limit == 0 {
        return;
    }
    if items.len() == limit {
        items.pop_front();
    }
    items.push_back(item);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UndecodablePolicy {
    Skip,
    Reject,
}

struct LoadedRecords {
    blocks: VecDeque<BlockData>,
    total_loaded: usize,
    revision: HistoryRevision,
    retained_estimated_bytes: usize,
    retained_records_dropped: usize,
    skipped_undecodable: usize,
}

/// Keep a chronological suffix within both the configured count and the
/// exact retained-result permit. The just-decoded record is the only memory
/// outside `retained_estimated_bytes`; the separate decoder reservation covers
/// that record and its encoded frame until this function either admits or
/// drops it.
fn push_loaded_record_bounded(
    blocks: &mut VecDeque<BlockData>,
    retained_costs: &mut VecDeque<usize>,
    block: BlockData,
    count_limit: usize,
    byte_limit: usize,
    retained_estimated_bytes: &mut usize,
) -> usize {
    debug_assert_eq!(blocks.len(), retained_costs.len());
    if count_limit == 0 {
        return 1;
    }

    let mut dropped = 0usize;
    while blocks.len() >= count_limit {
        blocks.pop_front();
        let removed = retained_costs
            .pop_front()
            .expect("history retention costs stay aligned with records");
        *retained_estimated_bytes = retained_estimated_bytes
            .checked_sub(removed)
            .expect("history retained-byte accounting underflow");
        dropped = dropped.saturating_add(1);
    }

    let cost = estimated_loaded_block_owned_bytes(&block);
    if cost > byte_limit {
        // With the full product budget every valid record fits and the normal
        // newest-wins rule applies. Under global pressure a smaller permit may
        // not fit even one record; keep no non-contiguous older prefix and
        // revoke deletion authority at the caller.
        dropped = dropped.saturating_add(blocks.len()).saturating_add(1);
        blocks.clear();
        retained_costs.clear();
        *retained_estimated_bytes = 0;
        return dropped;
    }

    while !blocks.is_empty() && *retained_estimated_bytes > byte_limit - cost {
        blocks.pop_front();
        let removed = retained_costs
            .pop_front()
            .expect("history retention costs stay aligned with records");
        *retained_estimated_bytes = retained_estimated_bytes
            .checked_sub(removed)
            .expect("history retained-byte accounting underflow");
        dropped = dropped.saturating_add(1);
    }

    *retained_estimated_bytes = retained_estimated_bytes
        .checked_add(cost)
        .expect("admission check guarantees history retained-byte sum fits");
    blocks.push_back(block);
    retained_costs.push_back(cost);
    debug_assert!(*retained_estimated_bytes <= byte_limit);
    dropped
}

fn read_frame_header(file: &mut File, frame_index: usize) -> io::Result<Option<[u8; 4]>> {
    let mut header = [0u8; 4];
    let mut read = 0usize;
    while read < header.len() {
        match file.read(&mut header[read..]) {
            Ok(0) if read == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("partial Block-history frame header #{frame_index}: {read}/4 bytes"),
                ));
            }
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Some(header))
}

fn read_frame_payload(file: &mut File, payload: &mut [u8], frame_index: usize) -> io::Result<()> {
    let mut read = 0usize;
    while read < payload.len() {
        match file.read(&mut payload[read..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "partial Block-history frame payload #{frame_index}: {read}/{} bytes",
                        payload.len()
                    ),
                ));
            }
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn read_history_records(
    path: &Path,
    prefer_compressed: bool,
    keep_limit: usize,
    undecodable_policy: UndecodablePolicy,
) -> io::Result<LoadedRecords> {
    let directory = open_parent_directory(path)?;
    read_history_records_in_directory(
        &directory,
        path,
        prefer_compressed,
        keep_limit,
        undecodable_policy,
        None,
    )
}

fn read_history_records_in_directory(
    directory: &File,
    path: &Path,
    prefer_compressed: bool,
    keep_limit: usize,
    undecodable_policy: UndecodablePolicy,
    retained_budget: Option<usize>,
) -> io::Result<LoadedRecords> {
    let mut blocks = VecDeque::new();
    let mut retained_costs = VecDeque::new();
    let mut retained_estimated_bytes = 0usize;
    let mut retained_records_dropped = 0usize;
    let scanned = scan_history_records_in_directory(
        directory,
        path,
        prefer_compressed,
        undecodable_policy,
        |block| {
            if let Some(retained_budget) = retained_budget {
                retained_records_dropped =
                    retained_records_dropped.saturating_add(push_loaded_record_bounded(
                        &mut blocks,
                        &mut retained_costs,
                        block,
                        keep_limit,
                        retained_budget,
                        &mut retained_estimated_bytes,
                    ));
            } else {
                push_bounded_back(&mut blocks, block, keep_limit);
            }
            Ok(())
        },
    )?;
    Ok(LoadedRecords {
        blocks,
        total_loaded: scanned.total_loaded,
        revision: scanned.revision,
        retained_estimated_bytes,
        retained_records_dropped,
        skipped_undecodable: scanned.skipped_undecodable,
    })
}

#[derive(Clone, Copy)]
struct ScannedHistory {
    total_loaded: usize,
    revision: HistoryRevision,
    skipped_undecodable: usize,
}

/// Strictly bound and decode each frame, handing off at most one owned record
/// at a time. Save paths use this callback form so validation never implies
/// retaining the complete 256 MiB decoded file.
fn scan_history_records_in_directory(
    directory: &File,
    path: &Path,
    prefer_compressed: bool,
    undecodable_policy: UndecodablePolicy,
    mut on_block: impl FnMut(BlockData) -> io::Result<()>,
) -> io::Result<ScannedHistory> {
    let Some((mut file, metadata)) = open_history_file_in_directory(directory, path)? else {
        return Ok(ScannedHistory {
            total_loaded: 0,
            revision: HistoryRevision::Missing,
            skipped_undecodable: 0,
        });
    };
    let revision = HistoryRevision::from_metadata(&metadata);
    let mut total_loaded = 0usize;
    let mut total_file_bytes = 0u64;
    let mut total_decoded_bytes = 0u64;
    let mut undecodable = 0usize;
    let mut frame_index = 0usize;
    let decode_started = Instant::now();

    while let Some(header) = read_frame_header(&mut file, frame_index)? {
        if frame_index >= MAX_HISTORY_FRAMES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Block history exceeds its record-count limit",
            ));
        }
        if decode_started.elapsed() >= MAX_HISTORY_DECODE_DURATION {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Block history exceeded its decode time budget",
            ));
        }
        total_file_bytes = total_file_bytes.checked_add(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::FileTooLarge, "Block-history size overflow")
        })?;
        let len = u32::from_le_bytes(header) as usize;
        if len > MAX_ENCODED_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("oversized Block-history frame #{frame_index}: {len} bytes"),
            ));
        }
        total_file_bytes = total_file_bytes.checked_add(len as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::FileTooLarge, "Block-history size overflow")
        })?;
        if total_file_bytes > MAX_HISTORY_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Block history grew beyond its encoded byte limit while reading",
            ));
        }

        let mut data = vec![0u8; len];
        read_frame_payload(&mut file, &mut data, frame_index)?;
        let decoded = decode_block_record(&data, prefer_compressed);
        drop(data);
        match decoded {
            Ok((block, decoded_len)) => {
                total_decoded_bytes = total_decoded_bytes
                    .checked_add(decoded_len as u64)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::FileTooLarge,
                            "decoded Block-history size overflow",
                        )
                    })?;
                if total_decoded_bytes > MAX_HISTORY_DECODED_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "decoded Block history exceeds its aggregate byte limit",
                    ));
                }
                total_loaded = total_loaded.saturating_add(1);
                on_block(block)?;
            }
            Err(error) if undecodable_policy == UndecodablePolicy::Skip => {
                undecodable = undecodable.saturating_add(1);
                log::warn!(
                    "load_history: skipping undecodable frame #{frame_index} ({len} bytes): {error}"
                );
            }
            Err(error) => return Err(error),
        }
        frame_index = frame_index.saturating_add(1);
    }
    if undecodable > 0 {
        log::warn!(
            "Skipped {undecodable} Block-history record(s); strict save validation will preserve the original file"
        );
    }
    Ok(ScannedHistory {
        total_loaded,
        revision,
        skipped_undecodable: undecodable,
    })
}

#[cfg(test)]
fn read_history_snapshot(
    path: &Path,
    prefer_compressed: bool,
    load_limit: usize,
) -> io::Result<Arc<LoadedHistory>> {
    read_history_snapshot_with_retained_budget(
        path,
        prefer_compressed,
        load_limit,
        MAX_COMPLETED_BLOCK_RETAINED_BYTES,
    )
    .map(Arc::new)
}

fn read_history_snapshot_with_retained_budget(
    path: &Path,
    prefer_compressed: bool,
    load_limit: usize,
    retained_budget: usize,
) -> io::Result<LoadedHistory> {
    let mut loaded = match open_existing_parent_directory(path) {
        Ok(directory) => read_history_records_in_directory(
            &directory,
            path,
            prefer_compressed,
            load_limit,
            UndecodablePolicy::Skip,
            Some(retained_budget),
        )?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => LoadedRecords {
            blocks: VecDeque::new(),
            total_loaded: 0,
            revision: HistoryRevision::Missing,
            retained_estimated_bytes: 0,
            retained_records_dropped: 0,
            skipped_undecodable: 0,
        },
        Err(error) => return Err(error),
    };
    let target_revision = (loaded.retained_records_dropped == 0 && loaded.skipped_undecodable == 0)
        .then_some(loaded.revision);
    if loaded.retained_records_dropped > 0 {
        log::warn!(
            "Block history load omitted {} record(s) to fit its count/{}-byte retained-result limits; normal saves require a complete reload",
            loaded.retained_records_dropped,
            retained_budget,
        );
    }
    refresh_loaded_block_ids(&mut loaded.blocks);
    Ok(LoadedHistory {
        blocks: Arc::new(loaded.blocks.into_iter().collect()),
        total_loaded: loaded.total_loaded,
        target_revision,
        retained_estimated_bytes: loaded.retained_estimated_bytes,
        _reservation: None,
    })
}

/// Reserve decoder working memory first, then take only the currently
/// available result budget. No permit waits: a queued weighted save may own
/// the missing capacity and is itself waiting for this single worker.
fn read_history_snapshot_reserved(
    path: &Path,
    prefer_compressed: bool,
    load_limit: usize,
) -> io::Result<Arc<LoadedHistory>> {
    let _transient =
        persistence::try_reserve_estimated_bytes(HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES)?;
    let mut reservation =
        persistence::reserve_estimated_bytes_up_to(MAX_COMPLETED_BLOCK_RETAINED_BYTES)?;
    let retained_budget = reservation.estimated_bytes();
    let mut loaded = read_history_snapshot_with_retained_budget(
        path,
        prefer_compressed,
        load_limit,
        retained_budget,
    )?;
    debug_assert!(loaded.retained_estimated_bytes <= retained_budget);
    reservation.shrink_to(loaded.retained_estimated_bytes);
    if loaded.retained_estimated_bytes > 0 {
        loaded._reservation = Some(reservation);
    }
    Ok(Arc::new(loaded))
}

/// Return only the newest loaded blocks that still fit before commands which
/// completed while the background read was in flight. Borrow the result
/// until the byte limit has also been applied, before cloning any outputs.
fn loaded_prefix_for_live(
    loaded: &[BlockData],
    live_len: usize,
    max_blocks: usize,
) -> &[BlockData] {
    let available = max_blocks.saturating_sub(live_len);
    let start = loaded.len().saturating_sub(available);
    &loaded[start..]
}

// Snapshot admission counts bytes to clone. The load and save queues
// own the allocations, including any spare String capacity.
fn history_content_bytes(block: &BlockData, measure: impl Fn(&String) -> usize) -> usize {
    [
        Some(&block.prompt),
        Some(&block.cmd),
        block.cmd_markup.as_ref(),
        Some(&block.output),
        block.output_notice.as_ref(),
        block.cwd.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(measure)
    .fold(block.finished_document_bytes(), usize::saturating_add)
}

fn estimated_block_payload_bytes(block: &BlockData) -> u64 {
    (std::mem::size_of::<BlockData>() as u64)
        .saturating_add(history_content_bytes(block, String::len) as u64)
}

/// Heap actually retained by a decoded background-load result. Widget/VTE
/// reconstruction is a later UI concern with its own per-pane retention plan;
/// charging that future cost here would reject a valid 4–8 MiB newest record
/// before the UI can apply the product's explicit newest-block exception.
///
/// A growing `VecDeque` can retain nearly two inline slots per record. During
/// its conversion to `Vec`, that allocation can briefly coexist with one new
/// inline slot while String allocations move, so charge three BlockData slots
/// (plus the parallel cost ledger) and the exact owned String capacities.
fn estimated_loaded_block_owned_bytes(block: &BlockData) -> usize {
    std::mem::size_of::<BlockData>()
        .saturating_mul(3)
        .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
        .saturating_add(history_content_bytes(block, String::capacity))
}

/// Estimate the allocations moved into the persistence closure. Use String
/// capacities rather than lengths and include spare Vec capacity so admission
/// never undercounts memory that the snapshot already owns. Saturating every
/// term turns an unrepresentable estimate into `usize::MAX`, which the weighted
/// queue rejects instead of wrapping it into a small value.
fn estimated_snapshot_retained_bytes(blocks: &[BlockData], capacity: usize) -> usize {
    let inline = capacity.saturating_mul(std::mem::size_of::<BlockData>());
    blocks.iter().fold(
        std::mem::size_of::<Vec<BlockData>>().saturating_add(inline),
        |total, block| total.saturating_add(history_content_bytes(block, String::capacity)),
    )
}

fn estimated_history_save_working_bytes(candidate_records: usize) -> usize {
    HISTORY_SAVE_RECORD_TRANSIENT_ESTIMATED_BYTES
        .saturating_add(1024 * 1024)
        .saturating_add(candidate_records.saturating_mul(HISTORY_SAVE_METADATA_BYTES_PER_RECORD))
}

/// Clone only the newest live records that can possibly fit the persistent
/// record-count and decoded-byte budgets. This bounds memory before the GTK
/// thread hands ownership to the background worker; encode-time limits alone
/// would still allow an enormous configured deque to be cloned first.
fn snapshot_live_blocks_bounded(
    blocks: &VecDeque<BlockData>,
    max_blocks: usize,
    max_record_bytes: u64,
    max_total_bytes: u64,
) -> Vec<BlockData> {
    let mut newest_first = Vec::new();
    let mut total_bytes = 0u64;
    for block in blocks.iter().rev().take(max_blocks.min(MAX_HISTORY_FRAMES)) {
        let bytes = estimated_block_payload_bytes(block);
        if bytes > max_record_bytes {
            log::warn!(
                "save_history: skipping a live block whose estimated payload is {bytes} bytes"
            );
            continue;
        }
        let Some(next_total) = total_bytes.checked_add(bytes) else {
            break;
        };
        if next_total > max_total_bytes {
            break;
        }
        total_bytes = next_total;
        newest_first.push(block.clone());
    }
    newest_first.reverse();
    // `into_boxed_slice` discards growth slack before the closure is admitted,
    // making the queue's Vec-inline estimate exact rather than aspirational.
    newest_first.into_boxed_slice().into_vec()
}

// Keep short sessions in the save worker's existing scratch allowance.
// A larger snapshot spills once to an unlinked file in the locked directory.
const HISTORY_SPOOL_BUFFER_BYTES: usize = 64 * 1024;

enum SpoolStorage {
    Memory(Vec<u8>),
    Disk(io::BufWriter<File>),
}

struct SpoolRecord {
    encoded_len: u32,
    decoded_len: u32,
}

struct HistorySpool {
    storage: SpoolStorage,
    records: Vec<SpoolRecord>,
    bytes: u64,
}

impl HistorySpool {
    fn new() -> Self {
        Self {
            storage: SpoolStorage::Memory(Vec::with_capacity(HISTORY_SPOOL_BUFFER_BYTES)),
            records: Vec::new(),
            bytes: 0,
        }
    }

    fn push_block(
        &mut self,
        directory: &File,
        path: &Path,
        block: &BlockData,
        compress: bool,
    ) -> io::Result<()> {
        // A record the reader rejects would also block the next strict save.
        validate_block_fields(block)?;
        let body = rkyv::to_bytes::<rkyv::rancor::Error>(block)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let serialized = attach_finished_document(block, &body);
        let decoded_len = serialized.len();
        if decoded_len > MAX_DECODED_RECORD_BYTES as usize {
            log::warn!(
                "save_history: skipping a {decoded_len} byte block (decoded record limit {MAX_DECODED_RECORD_BYTES})"
            );
            return Ok(());
        }
        let encoded = if compress {
            Cow::Owned(zstd::encode_all(serialized.as_ref(), 3)?)
        } else {
            serialized
        };
        if encoded.len() > MAX_ENCODED_RECORD_BYTES || encoded.len() > u32::MAX as usize {
            log::warn!(
                "save_history: skipping a {} byte block (encoded record limit {})",
                encoded.len(),
                MAX_ENCODED_RECORD_BYTES,
            );
            return Ok(());
        }

        // Stage complete wire frames in chronological order. The newest
        // records that fit both budgets then form one contiguous byte range.
        let encoded_len = encoded.len() as u32;
        let frame_bytes = 4 + u64::from(encoded_len);
        if let SpoolStorage::Memory(buffer) = &self.storage {
            if self.bytes + frame_bytes > HISTORY_SPOOL_BUFFER_BYTES as u64 {
                let file = create_unlinked_spool(directory, path)?;
                let mut spool = io::BufWriter::with_capacity(HISTORY_SPOOL_BUFFER_BYTES, file);
                spool.write_all(buffer)?;
                self.storage = SpoolStorage::Disk(spool);
            }
        }
        let writer: &mut dyn Write = match &mut self.storage {
            SpoolStorage::Memory(buffer) => buffer,
            SpoolStorage::Disk(file) => file,
        };
        writer.write_all(&encoded_len.to_le_bytes())?;
        writer.write_all(&encoded)?;
        self.bytes += frame_bytes;
        self.records.push(SpoolRecord {
            encoded_len,
            decoded_len: decoded_len as u32,
        });
        Ok(())
    }

    fn write_suffix(self, target: &mut File, max_encoded: u64, max_decoded: u64) -> io::Result<()> {
        // At most MAX_HISTORY_FRAMES pairs of u32 lengths are accumulated.
        let mut start = self.bytes;
        let mut decoded = 0u64;
        for record in self.records.iter().rev() {
            let next = start - (4 + u64::from(record.encoded_len));
            decoded += u64::from(record.decoded_len);
            if self.bytes - next > max_encoded || decoded > max_decoded {
                log::warn!(
                    "save_history: keeping newer blocks within encoded and decoded byte limits"
                );
                break;
            }
            start = next;
        }

        match self.storage {
            SpoolStorage::Memory(buffer) => target.write_all(&buffer[start as usize..]),
            SpoolStorage::Disk(writer) => {
                // Flush before seeking and propagate any deferred write error.
                let mut file = writer.into_inner().map_err(|error| error.into_error())?;
                file.seek(SeekFrom::Start(start))?;
                if io::copy(&mut file, target)? != self.bytes - start {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Block-history spool length changed before publication",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Encode a newest-first budget, then restore chronological order for disk.
/// A single pathological block is skipped, while reaching the aggregate
/// budget stops before any older record can displace a newer complete one.
#[cfg(test)]
fn encode_history_frames_bounded(
    blocks: &[BlockData],
    compress: bool,
    max_encoded_record_bytes: usize,
    max_decoded_record_bytes: usize,
    max_history_bytes: usize,
) -> io::Result<Vec<Vec<u8>>> {
    let mut newest_first = Vec::new();
    let mut encoded_bytes = 0usize;
    let mut decoded_bytes = 0u64;

    for block in blocks.iter().rev() {
        let body = rkyv::to_bytes::<rkyv::rancor::Error>(block)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let serialized = attach_finished_document(block, &body);
        if serialized.len() > max_decoded_record_bytes {
            log::warn!(
                "save_history: skipping a {} byte block (decoded record limit {})",
                serialized.len(),
                max_decoded_record_bytes
            );
            continue;
        }

        let record = if compress {
            zstd::encode_all(serialized.as_ref(), 3)
                .map_err(|error| io::Error::other(error.to_string()))?
        } else {
            serialized.as_ref().to_vec()
        };
        if record.len() > max_encoded_record_bytes || record.len() > u32::MAX as usize {
            log::warn!(
                "save_history: skipping a {} byte block (encoded record limit {})",
                record.len(),
                max_encoded_record_bytes
            );
            continue;
        }

        let frame_bytes = 4usize.checked_add(record.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Block history frame size overflow",
            )
        })?;
        let Some(next_total) = encoded_bytes.checked_add(frame_bytes) else {
            break;
        };
        let Some(next_decoded) = decoded_bytes.checked_add(serialized.len() as u64) else {
            break;
        };
        if next_total > max_history_bytes || next_decoded > MAX_HISTORY_DECODED_BYTES {
            log::warn!("save_history: keeping newer blocks within encoded and decoded byte limits");
            break;
        }
        encoded_bytes = next_total;
        decoded_bytes = next_decoded;
        newest_first.push(record);
    }

    newest_first.reverse();
    Ok(newest_first)
}

#[derive(Clone, Copy, Debug)]
enum HistoryWriteIntent {
    Revision(Option<HistoryRevision>),
    ExplicitReplace,
}

#[cfg(test)]
fn write_history_snapshot(
    path: &Path,
    blocks: &[BlockData],
    compress: bool,
    expected_revision: Option<HistoryRevision>,
) -> io::Result<HistoryRevision> {
    write_history_snapshot_with_intent_parts(
        path,
        &[],
        blocks,
        compress,
        HistoryWriteIntent::Revision(expected_revision),
    )
}

fn current_history_revision_in_directory(
    directory: &File,
    path: &Path,
) -> io::Result<HistoryRevision> {
    Ok(open_history_file_in_directory(directory, path)?
        .map(|(_, metadata)| HistoryRevision::from_metadata(&metadata))
        .unwrap_or(HistoryRevision::Missing))
}

fn ensure_scanned_revision(
    path: &Path,
    scanned: ScannedHistory,
    expected: HistoryRevision,
) -> io::Result<()> {
    if scanned.revision == expected {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "Block history changed during its locked save scan: {}",
                path.display()
            ),
        ))
    }
}

fn validate_history_source(
    directory: &File,
    path: &Path,
    prefer_compressed: bool,
    expected_revision: HistoryRevision,
) -> io::Result<()> {
    let scanned = scan_history_records_in_directory(
        directory,
        path,
        prefer_compressed,
        UndecodablePolicy::Reject,
        |_| Ok(()),
    )?;
    ensure_scanned_revision(path, scanned, expected_revision)
}

fn write_history_snapshot_with_intent_parts(
    path: &Path,
    prefix: &[BlockData],
    blocks: &[BlockData],
    compress: bool,
    intent: HistoryWriteIntent,
) -> io::Result<HistoryRevision> {
    let lock = HistoryFileLock::acquire(path)?;
    let target_revision = current_history_revision_in_directory(&lock.directory, path)?;
    if let HistoryWriteIntent::Revision(expected) = intent {
        if expected.unwrap_or(HistoryRevision::Missing) != target_revision {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Block history changed since this pane loaded it; reload before saving",
            ));
        }
    }
    validate_history_source(&lock.directory, path, compress, target_revision)?;

    let mut spool = HistorySpool::new();
    let skip = prefix
        .len()
        .saturating_add(blocks.len())
        .saturating_sub(MAX_HISTORY_FRAMES);
    // Identical records can represent distinct terminal events.
    for block in prefix.iter().chain(blocks).skip(skip) {
        spool.push_block(&lock.directory, path, block, compress)?;
    }
    atomic_write_in_directory(&lock.directory, path, |file| {
        spool.write_suffix(file, MAX_HISTORY_FILE_BYTES, MAX_HISTORY_DECODED_BYTES)
    })?;
    let (_, metadata) =
        open_history_file_in_directory(&lock.directory, path)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Block history disappeared after save: {}", path.display()),
            )
        })?;
    Ok(HistoryRevision::from_metadata(&metadata))
}

const ZONE_HISTORY_NOTICE_NAME: &str = "zone-history-recovery-notice";

fn zone_history_notice(message: &str, details: &str) -> gtk4::Box {
    let notice = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    notice.set_widget_name(ZONE_HISTORY_NOTICE_NAME);
    notice.add_css_class("block-finished");
    notice.add_css_class("block-assistant");
    notice.set_hexpand(true);
    notice.set_tooltip_text(Some(details));
    let label = gtk4::Label::new(Some(message));
    label.set_wrap(true);
    label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    label.set_max_width_chars(72);
    label.set_xalign(0.0);
    label.set_margin_start(12);
    label.set_margin_end(12);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    notice.append(&label);
    notice
}

/// Keep synchronous Unified failures observable after the pane is destroyed.
/// The window drains this process-global queue into its sticky history bar.
/// Queue only the diagnostic, never the stale snapshot or another save attempt.
fn report_zone_history_save_result(path: &Path, result: io::Result<()>) -> io::Result<()> {
    if let Err(error) = &result {
        let kind = error.kind();
        let message = error.to_string();
        let estimated_bytes = message.capacity();
        if let Err(report_error) = persistence::enqueue_weighted_with_reporting(
            PersistenceKey::for_path("unified-history-diagnostic", path),
            BLOCK_HISTORY_PERSIST_OPERATION,
            estimated_bytes,
            true, // A later pane's close must not inherit an old failure's deduplication.
            move || Err(io::Error::new(kind, message)),
        ) {
            // Admission failures are themselves parked by the worker; retain
            // the original save error for callers and shutdown logging too.
            log::warn!("could not report Unified history save failure: {report_error}");
        }
    }
    result
}

#[allow(dead_code)]
impl TermView {
    /// Mark a fallibly prepared pane as rolled back. Exit callbacks and Drop
    /// may still run while GTK releases the temporary tree, but neither may
    /// turn that rollback into a durable history write.
    pub(crate) fn suppress_history_persistence(&self) {
        self.persist_history_on_drop.set(false);
    }

    fn live_history_checkpoint_enabled(&self) -> bool {
        self.persist_history_on_drop.get()
            && self.render_backend.persists_block_history()
            && self.session_id.is_some()
            && self.config.borrow().block_history_path.is_some()
    }

    pub(crate) fn arm_completed_history_checkpoint(self: &Rc<Self>) {
        let pane = Rc::downgrade(self);
        self.block_finished_callbacks
            .borrow_mut()
            .push(BlockFinishedCallback::Checkpoint(Box::new(move || {
                let Some(view) = pane
                    .upgrade()
                    .filter(|view| view.live_history_checkpoint_enabled())
                else {
                    return;
                };
                let pane = pane.clone();
                view.history_checkpoint.schedule(move || {
                    if let Some(view) = pane
                        .upgrade()
                        .filter(|view| view.live_history_checkpoint_enabled())
                    {
                        if let Err(error) = view.save_history() {
                            log::warn!("checkpoint completed Block history: {error}");
                        }
                    }
                });
            })));
    }

    /// Where this pane's bounded zone document lives: a sibling of the Block
    /// history file, distinct by stem so a pane that changes mode between
    /// runs can never decode one as the other.
    fn zone_history_path(&self) -> Option<PathBuf> {
        let configured = self.config.borrow().block_history_path.as_ref().cloned()?;
        let base = absolute_history_path(&configured).ok()?;
        let sid = self.session_id.as_deref()?;
        Some(per_session_history_path(&legacy_zone_path(&base), sid))
    }

    /// Persist the backend's bounded zone document. Encoding is small and
    /// bounded by construction, so it stays on this thread rather than
    /// contending for the Block persistence worker.
    fn save_zone_history(&self) -> std::io::Result<()> {
        let Some(zones) = self.render_backend.zone_replay_snapshot(
            zone_history::MAX_RESTORED_ZONES,
            zone_history::MAX_RESTORED_SNAPSHOT_BYTES,
        ) else {
            return Ok(());
        };
        let Some(path) = self.zone_history_path() else {
            return Ok(());
        };
        // This path also runs from Drop. Keep shutdown file I/O separate from
        // notice rendering; a failed restore already left a persistent notice.
        let result = self
            .history_load
            .zone_persistence
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .save(&path, zones);
        report_zone_history_save_result(&path, result)
    }

    /// Replay this pane's persisted zones onto the surface before any PTY
    /// byte reaches it. A failed read keeps the pane usable, but revokes this
    /// path's save authority and leaves a persistent recovery notice so an
    /// empty close or later live output cannot erase the unread document.
    fn restore_zone_history(&self) {
        let Some(path) = self.zone_history_path() else {
            return;
        };
        let (result, refusal) = {
            let mut state = self
                .history_load
                .zone_persistence
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let result = state.restore(&path);
            (result, state.save_refusal(&path))
        };
        let zones = match result {
            Ok(zones) => zones,
            Err(error) => {
                log::warn!("zone history not restored from {}: {error}", path.display());
                let message = refusal.expect("a failed restore never grants save authority");
                self.show_zone_history_notice(&path, &message, &error);
                return;
            }
        };
        if let Some(message) = refusal {
            self.show_zone_history_notice(
                &path,
                &message,
                &io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "history exceeded restore limits",
                ),
            );
        } else {
            self.clear_zone_history_notice();
        }
        if zones.is_empty() {
            return;
        }
        let restored = self.render_backend.replay_zone_snapshot(zones);
        log::debug!("restored {restored} zones from {}", path.display());
    }

    fn clear_zone_history_notice(&self) {
        let mut child = self.notice_dock.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.widget_name() == ZONE_HISTORY_NOTICE_NAME {
                self.remove_inline_notice(&widget);
            }
        }
    }

    fn show_zone_history_notice(&self, path: &Path, message: &str, error: &io::Error) {
        self.clear_zone_history_notice();
        let details = jterm_core::review_input::safe_inline_display(
            &format!("{}: {error}", path.display()),
            2 * 1024,
        );
        let notice = zone_history_notice(message, &details);
        self.insert_inline_notice(notice.upcast_ref());
    }

    /// Re-attempt whatever this pane's Block history is stuck on.
    ///
    /// A save that refused because the *load* failed cannot be fixed by saving
    /// again — that refusal is the whole point, so an unreadable file never
    /// becomes an excuse to overwrite whatever is actually on disk. Those panes
    /// restart the load, then — once Loaded (or an early sync restore finishes)
    /// — enqueue a labeled `"Save Block history"` so Retry matches the tooltip
    /// ("Reload and save…") and anvil's ReloadFirst→revalidate→save chain.
    /// Synchronous load-queue refusals clear the pending-save latch and return
    /// `Err` so the sticky bar can re-show immediately. Every other failure (a
    /// full disk, a permission change, a lock timeout) is a save that can
    /// simply be tried again.
    pub(crate) fn retry_history_persistence(self: &Rc<Self>) -> std::io::Result<()> {
        match history_retry_action(&self.history_load.outcome()) {
            HistoryRetryAction::ReloadFirst => {
                self.retry_save_after_history_load.set(true);
                self.start_history_load();
                match self.history_load.outcome() {
                    HistoryLoadOutcome::Failed { kind, message } => {
                        self.retry_save_after_history_load.set(false);
                        Err(io::Error::new(kind, message.to_string()))
                    }
                    _ => Ok(()),
                }
            }
            HistoryRetryAction::SaveAgain => self.save_history_with_failure_report(true),
        }
    }

    /// Snapshot block history on the GTK thread and queue all encoding and
    /// durable file I/O on the shared persistence worker.
    pub fn save_history(&self) -> std::io::Result<()> {
        self.save_history_with_failure_report(false)
    }

    fn save_history_with_failure_report(&self, report_failure: bool) -> std::io::Result<()> {
        if !self.persist_history_on_drop.get() {
            return Ok(());
        }
        // A backend that does not own the Block card document persists its
        // own bounded zone document instead, on a sibling path, so neither
        // representation can overwrite the other.
        if !self.render_backend.persists_block_history() {
            return self.save_zone_history();
        }
        let (path_opt, compress, max_blocks) = {
            let config = self.config.borrow();
            (
                config.block_history_path.as_ref().cloned(),
                config.block_history_compress,
                config.max_visible_blocks as usize,
            )
        };
        let (Some(configured), Some(sid)) = (path_opt, self.session_id.as_deref()) else {
            return Ok(());
        };
        let path = block_history_path(&absolute_history_path(&configured)?, sid);
        let records = self.render_backend.records();
        let Some(block_data) = records.block_data() else {
            return Ok(());
        };
        let blocks = snapshot_live_blocks_bounded(
            block_data,
            max_blocks,
            MAX_DECODED_RECORD_BYTES,
            MAX_HISTORY_DECODED_BYTES.saturating_sub(std::mem::size_of::<Vec<BlockData>>() as u64),
        );
        let explicit_replace_epoch = self.history_load.pending_explicit_replace_epoch();
        let pre_apply_save_lease = explicit_replace_epoch
            .is_none()
            .then(|| self.history_load.acquire_pre_apply_save_lease())
            .flatten();
        let estimated_bytes = estimated_snapshot_retained_bytes(&blocks, blocks.capacity());
        let history_load = Arc::clone(&self.history_load);
        let key = PersistenceKey::for_path("block-history", &path);
        persistence::enqueue_weighted_with_reporting(
            key,
            BLOCK_HISTORY_PERSIST_OPERATION,
            estimated_bytes,
            report_failure,
            self.history_checkpoint.track_write(move || {
                let _pre_apply_save_lease = pre_apply_save_lease;
                let loaded_for_save = if _pre_apply_save_lease.is_some() {
                    if history_load.discarded.load(Ordering::Acquire) {
                        // Clear/teardown queued a replacement snapshot after
                        // discarding this load. Never let the earlier UI snapshot
                        // resurrect history that the user just removed.
                        return Ok(());
                    }
                    match history_load.outcome() {
                        HistoryLoadOutcome::Loaded(loaded) => Some(loaded),
                        HistoryLoadOutcome::Failed { kind, message } => {
                            return Err(io::Error::new(
                                kind,
                                format!(
                                "refusing to overwrite Block history that failed to load: {message}"
                            ),
                            ));
                        }
                        HistoryLoadOutcome::Pending => {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "Block history save reached the worker before its earlier load",
                            ));
                        }
                        HistoryLoadOutcome::Idle => {
                            return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "pre-apply Block history outcome was consumed before its save lease",
                        ));
                        }
                    }
                } else {
                    None
                };
                let loaded_prefix = loaded_for_save.as_ref().map_or(&[][..], |loaded| {
                    let available = max_blocks.saturating_sub(blocks.len());
                    let start = loaded.blocks.len().saturating_sub(available);
                    &loaded.blocks[start..]
                });
                debug_assert!(
                    estimated_history_save_working_bytes(MAX_HISTORY_SAVE_CANDIDATE_RECORDS)
                        <= HISTORY_SAVE_WORKING_ESTIMATED_BYTES
                );
                let _working_reservation =
                    persistence::try_reserve_estimated_bytes(HISTORY_SAVE_WORKING_ESTIMATED_BYTES)?;
                let intent = explicit_replace_epoch.map_or_else(
                    || HistoryWriteIntent::Revision(history_load.revision()),
                    |_| HistoryWriteIntent::ExplicitReplace,
                );
                let revision = write_history_snapshot_with_intent_parts(
                    &path,
                    loaded_prefix,
                    &blocks,
                    compress,
                    intent,
                )?;
                if let Some(epoch) = explicit_replace_epoch {
                    history_load.mark_explicit_replace_persisted(epoch);
                }
                history_load.set_revision(Some(revision));
                Ok(())
            }),
        )
    }

    /// Load and decode Block history on the shared disk worker, then construct
    /// GTK widgets in a short main-thread callback. Commands that finish while
    /// the read is pending remain newer than every restored block.
    ///
    /// When [`Self::retry_save_after_history_load`] is latched (sticky Retry
    /// ReloadFirst), a successful restore enqueues a labeled save; Failed /
    /// discarded paths clear the latch without saving.
    pub(crate) fn start_history_load(self: &Rc<Self>) {
        // A backend without the Block card document restores its own bounded
        // zone document instead. That replay is synchronous on purpose: it
        // must reach the surface before the shell's first prompt, or restored
        // rows would land under output they precede.
        if !self.render_backend.persists_block_history() {
            self.restore_zone_history();
            self.resolve_block_onboarding_after_history();
            self.finish_reload_first_labeled_save();
            return;
        }
        let (path_opt, compress, load_limit) = {
            let config = self.config.borrow();
            (
                config.block_history_path.as_ref().cloned(),
                config.block_history_compress,
                history_load_limit(
                    config.lazy_load_threshold as usize,
                    config.max_visible_blocks as usize,
                ),
            )
        };
        let (Some(path), Some(sid)) = (path_opt, self.session_id.as_deref()) else {
            self.resolve_block_onboarding_after_history();
            self.finish_reload_first_labeled_save();
            return;
        };
        let base = match absolute_history_path(&path) {
            Ok(path) => path,
            Err(error) => {
                log::warn!("refusing invalid Block history path: {error}");
                self.resolve_block_onboarding_after_history();
                self.retry_save_after_history_load.set(false);
                return;
            }
        };

        if let Some(task) = self.history_apply_task.borrow_mut().take() {
            task.abort();
        }
        self.history_load.begin();
        // Only the notification crosses this channel. A close or checkpoint
        // can still lease the shared result before GTK applies it.
        let (notify, ready) = futures_channel::oneshot::channel();
        let target = block_history_path(&base, sid);
        let load_for_job = Arc::clone(&self.history_load);
        let key = PersistenceKey::unique_for_path("block-history-load", &target);
        if let Err(error) = persistence::enqueue(key, "Load Block history", move || {
            let result = read_history_snapshot_reserved(&target, compress, load_limit);
            load_for_job.complete(&result);
            let _ = notify.send(());
            if load_for_job.discarded.load(Ordering::Acquire) {
                Ok(())
            } else {
                result.map(|_| ())
            }
        }) {
            let result = Err(io::Error::new(error.kind(), error.to_string()));
            self.history_load.complete(&result);
            log::warn!("could not queue Block history load: {error}");
            // Leave retry_save_after_history_load set so
            // retry_history_persistence can observe Failed and return Err;
            // it clears the latch before surfacing to the sticky bar.
        }

        let weak_view = Rc::downgrade(self);
        let task = glib::MainContext::default().spawn_local(async move {
            // The worker publishes its outcome before signaling. Queue
            // refusal drops the sender and records Failed synchronously.
            let interrupted = ready.await.is_err();
            let Some(view) = weak_view.upgrade() else {
                return;
            };
            view.history_apply_task.borrow_mut().take();
            let load = &view.history_load;
            if load.discarded.load(Ordering::Acquire) {
                view.retry_save_after_history_load.set(false);
                view.resolve_block_onboarding_after_history();
                return;
            }
            // A panicking/dropped job also closes the channel. Preserve the
            // last good file and allow Retry to restart the read.
            if interrupted && matches!(load.outcome(), HistoryLoadOutcome::Pending) {
                load.complete(&Err(io::Error::other("Block history read interrupted")));
            }
            match load.outcome() {
                HistoryLoadOutcome::Loaded(loaded) => {
                    view.apply_loaded_history(&loaded);
                    view.resolve_block_onboarding_after_history();
                    load.mark_applied_and_consume();
                    view.finish_reload_first_labeled_save();
                }
                HistoryLoadOutcome::Failed { message, .. } => {
                    log::warn!("load Block history: {message}");
                    // Report an explicit retry through the ordinary save key.
                    // Its pre-apply lease refuses the failed load; a later Clear
                    // can cancel/replace it and successful saves clear its event.
                    if view.retry_save_after_history_load.take() {
                        if let Err(error) = view.save_history_with_failure_report(true) {
                            log::warn!("report Block history retry failure: {error}");
                        }
                    }
                    view.resolve_block_onboarding_after_history();
                    load.mark_applied_and_consume();
                }
                HistoryLoadOutcome::Idle | HistoryLoadOutcome::Pending => {
                    view.retry_save_after_history_load.set(false);
                    view.resolve_block_onboarding_after_history();
                }
            }
        });
        *self.history_apply_task.borrow_mut() = Some(task);
    }

    /// Complete a sticky ReloadFirst by enqueueing labeled save once the load
    /// path has made the on-disk revision honest again.
    fn finish_reload_first_labeled_save(self: &Rc<Self>) {
        if !self.retry_save_after_history_load.take() {
            return;
        }
        if let Err(error) = self.save_history_with_failure_report(true) {
            log::warn!("save Block history after ReloadFirst: {error}");
        }
    }

    /// Close the construction-time empty-state gate from every history-load
    /// terminal path. A live completion may have won while I/O was pending, so
    /// inspect the applied document rather than trusting the load outcome.
    fn resolve_block_onboarding_after_history(&self) {
        self.block_onboarding
            .history_resolved(!self.finished_blocks.borrow().is_empty());
    }

    fn apply_loaded_history(&self, loaded: &LoadedHistory) {
        let max_blocks = self.config.borrow().max_visible_blocks as usize;
        let live_len = self.block_data.borrow().len();
        let candidates = loaded_prefix_for_live(&loaded.blocks, live_len, max_blocks);
        if candidates.is_empty() {
            return;
        }
        self.clear_find();

        let retention_plan = {
            let finished = self.finished_blocks.borrow();
            super::plan_completed_block_retention_with_restored(candidates, &finished, max_blocks)
        };
        super::log_completed_block_retention("restoring persisted block history", retention_plan);
        let restored_evictions = retention_plan.evict_prefix.min(candidates.len());
        let mut restored = candidates[restored_evictions..].to_vec();
        let live_evictions = retention_plan
            .evict_prefix
            .saturating_sub(restored_evictions);
        super::evict_finished_block_prefix(
            live_evictions,
            &self.finished_blocks,
            &self.block_data,
            &self.block_list,
            &self.widget_pool,
            super::BlockRemovalRefs {
                selection: super::BlockSelectionRefs {
                    ids: &self.selected_block_ids,
                    active: &self.selected_block_id,
                    anchor: &self.selection_anchor_id,
                },
                bookmarks: &self.bookmarks,
                visible_indices: &self.visible_indices,
                failure_marker_redraw: self.failure_marker_redraw.as_ref(),
            },
            &self.scroll_debouncer,
        );

        let skipped = loaded.total_loaded.saturating_sub(restored.len());
        if skipped > 0 {
            log::info!(
                "Block history restore kept {} records and skipped {} older records",
                restored.len(),
                skipped
            );
        }

        // The live document may already have an undoable deletion. The
        // loaded prefix belongs before it, even if its IDs were minted later.
        self.anchor_deleted_prefix(restored.last().map(|block| block.id));
        let fallback_cols = self.active.borrow().grid_cols() as i64;
        let sibling = self
            .finished_blocks
            .borrow()
            .first()
            .map(|block| block.widget().clone().upcast::<gtk4::Widget>())
            // Inline notices (including the native organism) may already be
            // pinned above the live prompt while asynchronous history loads.
            // Insert restored blocks before the first child so those notices
            // remain adjacent to the prompt instead of drifting above history.
            .or_else(|| self.block_list.first_child())
            .unwrap_or_else(|| {
                self.active
                    .borrow()
                    .widget()
                    .clone()
                    .upcast::<gtk4::Widget>()
            });
        let mut restored_widgets = Vec::with_capacity(restored.len());
        {
            let config = self.config.borrow();
            for block in &mut restored {
                log::debug!(
                    "Loaded historical block id={} prompt_len={} command_len={} output_len={} exit_code={:?}",
                    block.id,
                    block.prompt.len(),
                    block.cmd.len(),
                    block.output.len(),
                    block.exit_code
                );
                let finished = self.rebuild_retained_card(block, &config, fallback_cols);
                finished
                    .widget()
                    .insert_before(&self.block_list, Some(&sibling));
                restored_widgets.push(finished);
            }
        }

        let restored_len = restored.len();
        {
            let mut blocks = self.block_data.borrow_mut();
            for block in restored.into_iter().rev() {
                blocks.push_front(block);
            }
        }
        self.finished_blocks
            .borrow_mut()
            .splice(0..0, restored_widgets);
        if restored_len > 0 {
            let shifted = self
                .visible_indices
                .borrow()
                .iter()
                .map(|index| index.saturating_add(restored_len))
                .collect();
            *self.visible_indices.borrow_mut() = shifted;
        }
        self.refresh_rebuilt_blocks();
        if !self.user_scrolled_up.get() {
            self.reveal_live_input();
        }
    }
}

#[cfg(all(test, target_os = "linux", forge_shared_terminal))]
#[path = "../../tests/common/history_benchmark.rs"]
mod benchmark;

#[cfg(test)]
mod tests {
    use super::{
        absolute_history_path, atomic_write, block_history_path, decode_block_record,
        decode_zstd_bounded, encode_history_frames_bounded, estimated_history_save_working_bytes,
        estimated_loaded_block_owned_bytes, history_load_limit, history_retry_action,
        legacy_zone_path, loaded_prefix_for_live, lock_file_name, per_session_history_path,
        prune_stale_session_histories, push_bounded_back, push_loaded_record_bounded,
        read_history_records, read_history_snapshot, read_history_snapshot_reserved,
        read_history_snapshot_with_retained_budget, refresh_loaded_block_ids,
        snapshot_live_blocks_bounded, write_history_snapshot,
        write_history_snapshot_with_intent_parts, BlockData, HistoryFileLock, HistoryLoadOutcome,
        HistoryLoadShared, HistoryRetryAction, HistoryRevision, HistoryWriteIntent, LoadedHistory,
        UndecodablePolicy, HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES,
        HISTORY_SAVE_WORKING_ESTIMATED_BYTES, MAX_ENCODED_RECORD_BYTES, MAX_HISTORY_COMMAND_BYTES,
        MAX_HISTORY_FILE_BYTES, MAX_HISTORY_SAVE_CANDIDATE_RECORDS,
    };
    use std::collections::VecDeque;
    use std::ffi::CString;
    use std::fs;
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub(super) struct TestDir(PathBuf);

    impl TestDir {
        pub(super) fn new(name: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "forge-history-{name}-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }

        pub(super) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(super) fn sample_block(id: u64, command: &str) -> BlockData {
        BlockData {
            id,
            prompt: "prompt".to_string(),
            cmd: command.to_string(),
            cmd_markup: None,
            output: "output".to_string(),
            exit_code: Some(0),
            lifecycle_schema: super::super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 32,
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

    pub(super) fn wait_for_disk_queue() {
        let (sent, received) = std::sync::mpsc::channel();
        crate::persistence::enqueue(
            crate::persistence::PersistenceKey::unique_for_path(
                "fixture-barrier",
                Path::new("inert"),
            ),
            "fixture barrier",
            move || {
                sent.send(()).unwrap();
                Ok(())
            },
        )
        .unwrap();
        received.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    fn wait_for_history_worker(view: &Rc<super::TermView>) {
        wait_for_disk_queue();
        let context = gtk4::glib::MainContext::default();
        for _ in 0..20 {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!matches!(
            view.history_load.outcome(),
            HistoryLoadOutcome::Pending
        ));
    }

    fn hold_history_worker(path: &Path) -> std::sync::mpsc::Sender<()> {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        crate::persistence::enqueue(
            crate::persistence::PersistenceKey::unique_for_path("retry-fixture-blocker", path),
            "fixture blocker",
            move || {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            },
        )
        .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        release_tx
    }

    #[cfg(all(target_os = "linux", forge_shared_terminal))]
    pub(super) fn finish_test_block(view: &super::TermView, block: &BlockData) -> u64 {
        use super::super::{
            BoundedByteRing, CapturedFinalizeOutput, CommandTextSource, CompletedCommandRecord,
            CompletionProvenance, LazyBlockRenderPayload,
        };
        let record = CompletedCommandRecord {
            id: super::next_block_id(),
            cmd: block.cmd.clone(),
            exit_code: block.exit_code,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: block.duration_ms,
            cwd: None,
            is_background: false,
            completion_provenance: CompletionProvenance::ShellReported,
            command_source: CommandTextSource::ShellReported,
            start_mark_seen: true,
        };
        let mut bytes = BoundedByteRing::new(block.output.len().max(1));
        bytes.append(block.output.as_bytes());
        let payload = LazyBlockRenderPayload::new(
            block.prompt.clone(),
            CapturedFinalizeOutput::Foreground(Rc::new(std::cell::RefCell::new(bytes))),
            crate::pty::INITIAL_WINSIZE,
        );
        view.render_backend.finalize_block(&record, &payload);
        record.id
    }

    #[cfg(all(target_os = "linux", forge_shared_terminal))]
    fn exercise_delayed_load<T>(
        blocks: &[BlockData],
        pending: impl FnOnce(&super::TermView) -> T,
        restored: impl FnOnce(&super::TermView, T),
    ) -> Arc<LoadedHistory> {
        use crate::config::{Config, TerminalMode};
        let directory = TestDir::new("filtered-load");
        let base = directory.path().join("history.bin");
        let path = block_history_path(&base, "filtered-load");
        let mut config = Config::safe_defaults();
        config.block_history_path = Some(base.to_string_lossy().into_owned());
        write_history_snapshot(&path, blocks, config.block_history_compress, None).unwrap();
        let view = Rc::new(
            super::TermView::new_with_spawner(
                &config,
                &TerminalMode::Block,
                &["cat".into()],
                None,
                Some("filtered-load"),
                &[],
                crate::pty::OwnedPty::spawn_shared,
            )
            .unwrap(),
        );
        let window = mount_native_history_view(&view);
        let release = hold_history_worker(&path);
        view.start_history_load();

        // Drive the task once with a blocked worker. It must suspend
        // without applying an empty result, then wake on completion.
        let context = gtk4::glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        assert!(view.history_apply_task.borrow().is_some());
        let state = pending(&view);
        release.send(()).unwrap();
        wait_for_disk_queue();
        // No timer or sleep is needed after the worker barrier.
        while context.pending() {
            context.iteration(false);
        }
        assert!(view.history_apply_task.borrow().is_none());
        restored(&view, state);
        close_native_history_view(window, view);
        wait_for_disk_queue();
        assert!(crate::persistence::drain_failures().is_empty());
        read_history_snapshot(&path, config.block_history_compress, 10).unwrap()
    }

    #[cfg(all(target_os = "linux", forge_shared_terminal))]
    #[test]
    #[ignore = "requires an isolated GTK display and a shared PTY"]
    fn pending_restore_respects_the_current_filter_and_card_heights() {
        use super::super::{BlockFilterKind, SLOW_BLOCK_THRESHOLD_MS};
        use gtk4::prelude::WidgetExt;

        jterm_core::child_env::capture_inherited_environment().unwrap();
        gtk4::init().unwrap();
        let mut failure = sample_block(1, "failed");
        failure.exit_code = Some(1);
        failure.duration_ms = Some(SLOW_BLOCK_THRESHOLD_MS - 1);
        let mut slow = sample_block(2, "slow");
        slow.duration_ms = Some(SLOW_BLOCK_THRESHOLD_MS);
        let mut interrupted = sample_block(3, "interrupted");
        interrupted.exit_code = Some(130);
        let blocks = [failure, slow, interrupted];
        for (kind, visible) in [
            (BlockFilterKind::Failed, Some(0)),
            (BlockFilterKind::Slow, Some(1)),
            (BlockFilterKind::Bookmarked, None),
        ] {
            let fullscreen = kind == BlockFilterKind::Failed;
            let saved = exercise_delayed_load(
                &blocks,
                |view| {
                    assert!(view.apply_block_filter(kind).is_none());
                    if fullscreen {
                        view.render_backend.enter_fullscreen();
                    }
                },
                |view, ()| {
                    assert_eq!(view.finished_blocks.borrow().len(), blocks.len());
                    if fullscreen {
                        assert!(view
                            .finished_blocks
                            .borrow()
                            .iter()
                            .all(|card| !card.widget().get_visible()));
                        view.render_backend.exit_fullscreen();
                    }
                    for (index, card) in view.finished_blocks.borrow().iter().enumerate() {
                        let kept = Some(index) == visible;
                        assert_eq!(!card.is_filtered_out(), kept, "{kind:?} row {index}");
                        assert_eq!(card.widget().get_visible(), kept);
                        let height = view.block_data.borrow()[index].estimated_height;
                        if kept {
                            assert!(height > 0);
                        } else {
                            assert_eq!(height, 0);
                        }
                    }
                    view.clear_block_filter();
                    assert!(view
                        .finished_blocks
                        .borrow()
                        .iter()
                        .all(|card| !card.is_filtered_out()));
                    assert!(view
                        .block_data
                        .borrow()
                        .iter()
                        .all(|data| data.estimated_height > 0));
                },
            );
            assert_eq!(saved.blocks.len(), blocks.len());
        }
    }

    #[cfg(all(target_os = "linux", forge_shared_terminal))]
    #[test]
    #[ignore = "requires an isolated GTK display and a shared PTY"]
    fn undo_delete_preserves_document_order_across_a_delayed_load() {
        use super::super::{
            delete_finished_blocks, BlockRemovalRefs, BlockSelectionRefs, UndoClearResult,
        };
        use gtk4::prelude::*;

        fn delete(view: &super::TermView, ids: &[u64]) {
            delete_finished_blocks(
                ids,
                &view.removed_blocks,
                &view.finished_blocks,
                &view.block_data,
                &view.block_list,
                &view.find_state,
                view.legacy_terminal(),
                BlockRemovalRefs {
                    selection: BlockSelectionRefs {
                        ids: &view.selected_block_ids,
                        active: &view.selected_block_id,
                        anchor: &view.selection_anchor_id,
                    },
                    bookmarks: &view.bookmarks,
                    visible_indices: &view.visible_indices,
                    failure_marker_redraw: view.failure_marker_redraw.as_ref(),
                },
            );
        }

        fn assert_order(view: &super::TermView, expected: &[&str]) {
            let cards = view.finished_blocks.borrow();
            let data = view.block_data.borrow();
            assert_eq!(cards.len(), expected.len());
            assert_eq!(data.len(), expected.len());
            for ((card, block), &cmd) in cards.iter().zip(data.iter()).zip(expected) {
                assert_eq!(card.id, block.id);
                assert_eq!(card.cmd_text, cmd);
                assert_eq!(block.cmd, cmd);
            }
        }

        fn assert_saved(saved: &LoadedHistory, expected: &[&str]) {
            assert!(saved
                .blocks
                .iter()
                .map(|data| data.cmd.as_str())
                .eq(expected.iter().copied()));
        }

        jterm_core::child_env::capture_inherited_environment().unwrap();
        gtk4::init().unwrap();
        let history = [sample_block(1, "older"), sample_block(2, "recent")];
        let expected = ["older", "recent", "live", "later"];
        for delete_early in [true, false] {
            let saved = exercise_delayed_load(
                &history,
                |view| {
                    let live = finish_test_block(view, &sample_block(0, "live"));
                    if delete_early {
                        delete(view, &[live]);
                    }
                    live
                },
                |view, live| {
                    assert!(view.block_data.borrow()[0].id > live);
                    if !delete_early {
                        delete(view, &[live]);
                    }
                    finish_test_block(view, &sample_block(0, "later"));
                    assert_eq!(view.undo_clear_blocks(), 1);
                    assert_order(view, &expected);
                },
            );
            assert_saved(&saved, &expected);
        }

        // The oldest deletion falls outside the four-card suffix. Only
        // the second deleted card returns, between its surviving neighbors.
        let kept = ["middle", "recent", "live", "later"];
        let saved = exercise_delayed_load(
            &[
                sample_block(1, "older"),
                sample_block(2, "middle"),
                sample_block(3, "recent"),
            ],
            |view| finish_test_block(view, &sample_block(0, "live")),
            |view, live| {
                view.config.borrow_mut().max_visible_blocks = 4;
                let [oldest, recent] = {
                    let data = view.block_data.borrow();
                    [data[0].id, data[2].id]
                };
                assert!(recent > live);
                delete(view, &[recent, oldest]);
                assert_order(view, &["middle", "live"]);
                finish_test_block(view, &sample_block(0, "later"));
                let children = view.block_list.observe_children();
                let additions = Rc::new(std::cell::Cell::new(0u32));
                let observed = additions.clone();
                let handler = children.connect_items_changed(move |_, _, _, added| {
                    observed.set(observed.get() + added);
                });
                assert_eq!(
                    view.undo_clear_blocks_result(),
                    UndoClearResult::Restored(1)
                );
                children.disconnect(handler);
                assert_eq!(additions.get(), 1, "never insert the retired card");
                assert_order(view, &kept);
            },
        );
        assert_saved(&saved, &kept);

        // If no deleted card fits, leave the current document and Undo
        // intact so increasing the limit can restore the same card.
        let saved = exercise_delayed_load(
            &history,
            |view| finish_test_block(view, &sample_block(0, "live")),
            |view, _| {
                view.config.borrow_mut().max_visible_blocks = 3;
                let oldest = view.block_data.borrow()[0].id;
                delete(view, &[oldest]);
                finish_test_block(view, &sample_block(0, "later"));
                let mounted = || {
                    view.finished_blocks
                        .borrow()
                        .iter()
                        .map(|card| (card.id, card.widget().clone()))
                        .collect::<Vec<_>>()
                };
                let before = mounted();
                assert_eq!(view.undo_clear_blocks_result(), UndoClearResult::AtCapacity);
                assert_eq!(mounted(), before);
                assert_order(view, &expected[1..]);
                view.config.borrow_mut().max_visible_blocks = 4;
                assert_eq!(
                    view.undo_clear_blocks_result(),
                    UndoClearResult::Restored(1)
                );
                assert_eq!(view.block_data.borrow()[0].id, oldest);
                assert_order(view, &expected);
            },
        );
        assert_saved(&saved, &expected);
    }

    fn retry_failure_from_inert_block_pane(reload_first: bool, clear_retry: bool) {
        use crate::ui::history_notice::{persistence_failure_surface, PersistenceFailureSurface};
        gtk4::init().expect("GTK display");
        let directory = TestDir::new("retry-failure");
        let base = directory.0.join("history.bin");
        let path = block_history_path(&base, "retry-fixture");
        let original = b"inert damaged saved history";
        let preserved_path = if reload_first {
            fs::create_dir(&path).unwrap();
            path.join("preserved-fixture")
        } else {
            path.clone()
        };
        if reload_first {
            write_native_zone_fixture(&preserved_path, original);
        }
        let mut config = crate::config::Config::safe_defaults();
        config.block_history_path = Some(base.to_string_lossy().into_owned());
        let view = Rc::new(
            super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Block,
                &["inert-fixture-never-executed".to_string()],
                None,
                Some("retry-fixture"),
                &[],
                |_argv, _cwd, _env, _token| {
                    crate::pty::OwnedPty::for_live_display_tests(crate::pty::PtyForeground::Other)
                },
            )
            .unwrap(),
        );
        let window = mount_native_history_view(&view);
        view.start_history_load();
        wait_for_history_worker(&view);
        assert_eq!(
            matches!(
                view.history_load.outcome(),
                HistoryLoadOutcome::Failed { .. }
            ),
            reload_first
        );
        crate::persistence::drain_failures();
        if !reload_first {
            write_native_zone_fixture(&path, original);
        }
        view.save_history().unwrap();
        wait_for_history_worker(&view);
        let first = crate::persistence::drain_failures();
        assert!(first
            .iter()
            .any(|failure| persistence_failure_surface(&failure.operation)
                == PersistenceFailureSurface::BlockHistoryBar));
        // Keep the disk worker occupied so this exercises the asynchronous
        // retry failure, rather than a synchronous already-finished refusal.
        let release_tx = hold_history_worker(&path);
        view.retry_history_persistence().unwrap();
        release_tx.send(()).unwrap();
        wait_for_history_worker(&view);
        wait_for_history_worker(&view);
        let repeated = crate::persistence::drain_failures();
        assert!(
            repeated
                .iter()
                .any(|failure| persistence_failure_surface(&failure.operation)
                    == PersistenceFailureSurface::BlockHistoryBar),
            "explicit retry must deliver a sticky failure again: {repeated:?}"
        );
        assert_eq!(fs::read(&preserved_path).unwrap(), original);
        if reload_first {
            let original_directory = directory.0.join("saved-original");
            fs::rename(&path, &original_directory).unwrap();
            write_history_snapshot(
                &path,
                &[sample_block(1, "recovered after repair")],
                config.block_history_compress,
                Some(HistoryRevision::Missing),
            )
            .unwrap();
            let release_tx = hold_history_worker(&path);
            view.retry_history_persistence().unwrap();
            if clear_retry {
                assert!(view.history_apply_task.borrow().is_some());
                view.clear_blocks();
                assert!(view.history_apply_task.borrow().is_none());
                assert!(!view.retry_save_after_history_load.get());
            }
            release_tx.send(()).unwrap();
            wait_for_history_worker(&view);
            // Successful GTK replay queues the promised save after the first
            // worker barrier, so also wait for that actual disk write.
            wait_for_history_worker(&view);
            assert!(crate::persistence::drain_failures().is_empty());
            assert!(matches!(
                view.history_load.outcome(),
                HistoryLoadOutcome::Idle
            ));
            let restored =
                read_history_snapshot(&path, config.block_history_compress, 100).unwrap();
            if clear_retry {
                assert!(view.finished_blocks.borrow().is_empty());
                assert!(restored.blocks.is_empty());
            } else {
                assert!(view
                    .finished_blocks
                    .borrow()
                    .iter()
                    .any(|block| block.cmd_text == "recovered after repair"));
                assert!(restored
                    .blocks
                    .iter()
                    .any(|block| block.cmd == "recovered after repair"));
            }
            assert_eq!(
                fs::read(original_directory.join("preserved-fixture")).unwrap(),
                original
            );
        }
        close_native_history_view(window, view);
        // The barrier starts only after Drop's queued save has finished.
        let release_tx = hold_history_worker(&path);
        release_tx.send(()).unwrap();
        assert!(crate::persistence::drain_failures().is_empty());
        let preserved_after_drop = if reload_first {
            directory.0.join("saved-original/preserved-fixture")
        } else {
            preserved_path
        };
        assert_eq!(fs::read(preserved_after_drop).unwrap(), original);
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn retry_save_again_reports_repeated_failure_from_real_pane() {
        retry_failure_from_inert_block_pane(false, false);
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn retry_reload_first_reports_repeated_failure_from_real_pane() {
        retry_failure_from_inert_block_pane(true, false);
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn explicit_clear_cancels_a_pending_history_retry_without_stale_failure() {
        retry_failure_from_inert_block_pane(true, true);
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn failed_zone_history_notice_wraps_and_explains_recovery() {
        use gtk4::prelude::*;
        gtk4::init().expect("GTK display");
        let message = "Unified history is not being saved because its format is not supported \
                       by this version. Existing files are kept. Repair or move the history \
                       file, then reopen this pane.";
        let notice =
            super::zone_history_notice(message, "/tmp/session-zones.json: unsupported version");
        let window = gtk4::Window::builder()
            .default_width(360)
            .default_height(180)
            .child(&notice)
            .build();
        window.present();
        let context = gtk4::glib::MainContext::default();
        for _ in 0..40 {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let label = notice
            .first_child()
            .unwrap()
            .downcast::<gtk4::Label>()
            .unwrap();
        assert_eq!(label.text(), message);
        assert!(label.wraps());
        assert!(
            !label.is_focusable(),
            "a recovery notice must not become a new focus target"
        );
        assert!(label.layout().line_count() > 1);
        assert!(notice.width() > 0 && notice.width() <= window.width());
        assert_eq!(notice.widget_name(), super::ZONE_HISTORY_NOTICE_NAME);
        assert!(notice
            .tooltip_text()
            .unwrap()
            .contains("session-zones.json"));
        if let Some(path) = std::env::var_os("FORGE_HISTORY_NOTICE_SCREENSHOT") {
            let paintable = gtk4::WidgetPaintable::new(Some(&window));
            let snapshot = gtk4::Snapshot::new();
            paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
            let node = snapshot.to_node().expect("notice render node");
            let renderer = gtk4::gsk::Renderer::for_surface(&window.surface().unwrap())
                .expect("notice renderer");
            renderer
                .render_texture(&node, None)
                .save_to_png(path)
                .unwrap();
            renderer.unrealize();
        }
        window.close();
    }

    fn inert_unified_history_view(directory: &Path, max_blocks: u32) -> Rc<super::TermView> {
        let mut config = crate::config::Config::safe_defaults();
        config.block_history_path =
            Some(directory.join("history.bin").to_string_lossy().into_owned());
        config.max_visible_blocks = max_blocks;
        Rc::new(
            super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Unified,
                &["inert-fixture-never-executed".to_string()],
                None,
                Some("history-fixture"),
                &[],
                |_argv, _cwd, _env, _token| {
                    crate::pty::OwnedPty::for_live_display_tests(crate::pty::PtyForeground::Other)
                },
            )
            .expect("real Unified pane over an inert PTY"),
        )
    }

    pub(super) fn write_native_zone_fixture(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    pub(super) fn mount_native_history_view(view: &Rc<super::TermView>) -> gtk4::Window {
        mount_history_window(view, 480, 240)
    }

    pub(super) fn mount_history_window(
        view: &Rc<super::TermView>,
        width: i32,
        height: i32,
    ) -> gtk4::Window {
        use gtk4::prelude::*;
        let window = gtk4::Window::builder()
            .default_width(width)
            .default_height(height)
            .child(&view.widget())
            .build();
        window.present();
        let context = gtk4::glib::MainContext::default();
        for _ in 0..10 {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        window
    }

    pub(super) fn close_native_history_view(window: gtk4::Window, view: Rc<super::TermView>) {
        use gtk4::prelude::*;
        window.set_child(None::<&gtk4::Widget>);
        window.close();
        let weak = Rc::downgrade(&view);
        drop(view);
        assert!(weak.upgrade().is_none(), "TermView::drop must actually run");
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn unified_pane_lifecycle_preserves_failed_and_incomplete_restore_bytes() {
        use gtk4::prelude::*;
        gtk4::init().expect("GTK display");
        let limited = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "zones": [{"cmd": "x".repeat(super::zone_history::MAX_RESTORED_SNAPSHOT_BYTES + 1)}]
        }))
        .unwrap();
        for original in [
            br#"{"version":2,"future_payload":true}"#.to_vec(),
            br#"{"version":1,"zones":["#.to_vec(),
            limited,
        ] {
            for later_save in [false, true] {
                let directory = TestDir::new("native-unified-preserve");
                let view = inert_unified_history_view(directory.path(), 200);
                let path = view.zone_history_path().unwrap();
                write_native_zone_fixture(&path, &original);
                let window = mount_native_history_view(&view);
                view.start_history_load();
                assert!(view.notice_dock.is_visible());
                assert_eq!(
                    view.notice_dock.first_child().unwrap().widget_name(),
                    super::ZONE_HISTORY_NOTICE_NAME
                );
                assert!(view.save_history().is_err());
                assert_eq!(fs::read(&path).unwrap(), original);
                let expected = if later_save {
                    // Insert inert record data through the real Unified backend;
                    // no command or shell is executed by this persistence test.
                    let zone = serde_json::from_str(
                        r#"{"cmd":"later live record","output":"kept in memory"}"#,
                    )
                    .unwrap();
                    assert_eq!(view.render_backend.replay_zone_snapshot(vec![zone]), 1);
                    assert!(view.save_history().is_err());
                    assert_eq!(fs::read(&path).unwrap(), original);
                    let repaired =
                        br#"{"version":1,"zones":[{"cmd":"repaired on disk"}]}"#.to_vec();
                    write_native_zone_fixture(&path, &repaired);
                    assert!(view.retry_history_persistence().is_err());
                    assert_eq!(fs::read(&path).unwrap(), repaired);
                    repaired
                } else {
                    original.clone()
                };
                close_native_history_view(window, view);
                assert_eq!(
                    fs::read(&path).unwrap(),
                    expected,
                    "Drop must preserve the source bytes"
                );
                if later_save {
                    let recovered = inert_unified_history_view(directory.path(), 200);
                    let window = mount_native_history_view(&recovered);
                    recovered.start_history_load();
                    let zones = recovered
                        .render_backend
                        .zone_replay_snapshot(64, 4 * 1024 * 1024)
                        .unwrap();
                    assert_eq!(zones[0].cmd, "repaired on disk");
                    assert!(recovered.notice_dock.first_child().is_none());
                    recovered.save_history().unwrap();
                    close_native_history_view(window, recovered);
                    let saved: serde_json::Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    assert_eq!(saved["zones"][0]["cmd"], "repaired on disk");
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn unified_pane_fresh_drop_reopen_and_runtime_retention_remain_writable() {
        use gtk4::prelude::*;
        gtk4::init().expect("GTK display");
        let directory = TestDir::new("native-unified-fresh");
        let fresh = inert_unified_history_view(directory.path(), 200);
        let path = fresh.zone_history_path().unwrap();
        let window = mount_native_history_view(&fresh);
        fresh.start_history_load();
        assert!(fresh.notice_dock.first_child().is_none());
        let zone =
            serde_json::from_str(r#"{"cmd":"fresh persisted record","output":"retained output"}"#)
                .unwrap();
        assert_eq!(fresh.render_backend.replay_zone_snapshot(vec![zone]), 1);
        // Deliberately rely on Drop, not an explicit save, for this first write.
        close_native_history_view(window, fresh);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["zones"][0]["cmd"], "fresh persisted record");

        let reopened = inert_unified_history_view(directory.path(), 200);
        let window = mount_native_history_view(&reopened);
        reopened.start_history_load();
        let restored = reopened
            .render_backend
            .zone_replay_snapshot(64, 4 * 1024 * 1024)
            .unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].cmd, "fresh persisted record");
        assert!(reopened.notice_dock.first_child().is_none());
        reopened.save_history().unwrap();
        close_native_history_view(window, reopened);

        // The decoder restored both records completely. Applying the user's
        // smaller live max_visible_blocks afterward is intentional runtime
        // retention, not the incomplete-decode state which blocks saves.
        write_native_zone_fixture(
            &path,
            br#"{"version":1,"zones":[{"cmd":"older"},{"cmd":"newer"}]}"#,
        );
        let limited_runtime = inert_unified_history_view(directory.path(), 1);
        let window = mount_native_history_view(&limited_runtime);
        limited_runtime.start_history_load();
        assert!(limited_runtime.notice_dock.first_child().is_none());
        limited_runtime.save_history().unwrap();
        close_native_history_view(window, limited_runtime);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["zones"].as_array().unwrap().len(), 1);
        assert_eq!(saved["zones"][0]["cmd"], "newer");

        write_native_zone_fixture(&path, br#"{"version":1,"zones":[]}"#);
        let empty = inert_unified_history_view(directory.path(), 200);
        let window = mount_native_history_view(&empty);
        empty.start_history_load();
        assert!(empty.notice_dock.first_child().is_none());
        close_native_history_view(window, empty);
        assert!(
            !path.exists(),
            "a genuinely empty restored session may remove its file"
        );
    }

    #[test]
    fn history_load_limit_never_exceeds_runtime_block_cap() {
        assert_eq!(history_load_limit(1_000, 200), 200);
        assert_eq!(history_load_limit(100, 200), 100);
        assert_eq!(history_load_limit(0, 200), 0);
    }

    #[test]
    fn four_default_history_results_leave_room_for_one_decoder() {
        let blocks: Vec<_> = (0..200)
            .map(|id| sample_block(id, "printf small"))
            .collect();
        let candidates: Vec<_> = blocks
            .iter()
            .map(|block| (block.id, estimated_loaded_block_owned_bytes(block)))
            .collect();
        let plan = super::completed_block_retention_plan(
            &candidates,
            200,
            super::MAX_COMPLETED_BLOCK_RETAINED_BYTES,
        );

        assert_eq!(plan.retained_count, 200);
        let four_results_and_one_decoder = plan
            .retained_estimated_bytes
            .saturating_mul(4)
            .saturating_add(HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES);
        assert!(
            four_results_and_one_decoder <= crate::persistence::MAX_PENDING_ESTIMATED_BYTES,
            "four default panes plus the single worker's decoder need {four_results_and_one_decoder} bytes"
        );
    }

    #[test]
    fn streaming_pre_apply_save_fits_the_global_ledger_at_product_maxima() {
        let total = (super::MAX_HISTORY_DECODED_BYTES as usize)
            .saturating_add(super::MAX_COMPLETED_BLOCK_RETAINED_BYTES)
            .saturating_add(HISTORY_SAVE_WORKING_ESTIMATED_BYTES);
        assert_eq!(total, crate::persistence::MAX_PENDING_ESTIMATED_BYTES);
    }

    #[test]
    fn save_working_estimate_covers_the_max_snapshot_and_saturates() {
        let maximum = estimated_history_save_working_bytes(MAX_HISTORY_SAVE_CANDIDATE_RECORDS);
        assert!(maximum <= HISTORY_SAVE_WORKING_ESTIMATED_BYTES);
        assert_eq!(estimated_history_save_working_bytes(usize::MAX), usize::MAX);
    }

    #[test]
    fn loaded_owner_estimate_covers_vecdeque_to_vec_inline_peak() {
        let mut block = sample_block(1, "owner-cost");
        block.output = String::with_capacity(4096);
        block.output.push_str("payload");
        let string_capacities = block
            .prompt
            .capacity()
            .saturating_add(block.cmd.capacity())
            .saturating_add(block.cmd_markup.as_ref().map_or(0, String::capacity))
            .saturating_add(block.output.capacity())
            .saturating_add(block.cwd.as_ref().map_or(0, String::capacity));
        let expected = std::mem::size_of::<BlockData>()
            .saturating_mul(3)
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
            .saturating_add(string_capacities);

        assert_eq!(estimated_loaded_block_owned_bytes(&block), expected);
    }

    #[test]
    fn history_budgets_include_output_notice_contents_and_spare_capacity() {
        let mut block = sample_block(1, "notice");
        let admission = super::estimated_block_payload_bytes(&block);
        let loaded = estimated_loaded_block_owned_bytes(&block);
        let queued = |block: &BlockData| {
            super::estimated_snapshot_retained_bytes(std::slice::from_ref(block), 1)
        };
        let saved = queued(&block);
        let mut notice = String::with_capacity(512);
        notice.push_str("Earlier output not retained");
        let (len, capacity) = (notice.len(), notice.capacity());
        block.output_notice = Some(notice);

        assert_eq!(
            super::estimated_block_payload_bytes(&block),
            admission + len as u64
        );
        assert_eq!(
            estimated_loaded_block_owned_bytes(&block),
            loaded + capacity
        );
        assert_eq!(queued(&block), saved + capacity);
    }

    #[test]
    fn failed_load_keeps_reload_intent_after_apply_and_last_save_lease() {
        for leased in [false, true] {
            let shared = Arc::new(HistoryLoadShared::default());
            shared.begin();
            let lease = leased.then(|| shared.acquire_pre_apply_save_lease().unwrap());
            shared.complete(&Err(io::Error::other("inert load failure")));
            shared.mark_applied_and_consume();
            assert_eq!(
                history_retry_action(&shared.outcome()),
                HistoryRetryAction::ReloadFirst
            );
            drop(lease);
            assert_eq!(
                history_retry_action(&shared.outcome()),
                HistoryRetryAction::ReloadFirst
            );
            shared.discard_for_explicit_clear();
            assert!(matches!(shared.outcome(), HistoryLoadOutcome::Idle));
        }
    }

    #[test]
    fn explicit_clear_releases_failed_state_after_an_outstanding_save_lease() {
        let shared = Arc::new(HistoryLoadShared::default());
        shared.begin();
        let lease = shared.acquire_pre_apply_save_lease().unwrap();
        shared.complete(&Err(io::Error::other("inert load failure")));
        shared.mark_applied_and_consume();
        shared.discard_for_explicit_clear();
        drop(lease);
        assert!(matches!(shared.outcome(), HistoryLoadOutcome::Idle));
    }

    #[test]
    fn applied_outcome_waits_for_pre_apply_save_lease_before_releasing_loaded_arc() {
        let shared = Arc::new(HistoryLoadShared::default());
        shared.begin();
        let lease = shared.acquire_pre_apply_save_lease().unwrap();
        let loaded = Arc::new(LoadedHistory {
            blocks: Arc::new(vec![sample_block(1, "loaded")]),
            total_loaded: 1,
            target_revision: Some(HistoryRevision::Missing),

            retained_estimated_bytes: 123,
            _reservation: None,
        });
        let weak = Arc::downgrade(&loaded);
        shared.complete(&Ok(Arc::clone(&loaded)));
        drop(loaded);

        shared.mark_applied_and_consume();
        assert!(matches!(shared.outcome(), HistoryLoadOutcome::Loaded(_)));
        assert!(weak.upgrade().is_some());

        drop(lease);
        assert!(matches!(shared.outcome(), HistoryLoadOutcome::Idle));
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn live_history_snapshot_is_bounded_before_cloning() {
        let blocks = VecDeque::from([
            sample_block(1, "oldest"),
            sample_block(2, "middle"),
            sample_block(3, "newest"),
        ]);
        let one_record_budget = super::estimated_block_payload_bytes(&blocks[2]);
        let captured =
            snapshot_live_blocks_bounded(&blocks, 100, one_record_budget, one_record_budget);
        assert_eq!(captured.len(), 1);
        assert_eq!(captured.capacity(), captured.len());
        assert_eq!(captured[0].cmd, "newest");
        assert_eq!(
            snapshot_live_blocks_bounded(&blocks, 0, 1_000, 1_000).len(),
            0
        );
    }

    #[test]
    fn loaded_blocks_receive_unique_runtime_ids() {
        let mut blocks = VecDeque::from([sample_block(0, "first"), sample_block(0, "second")]);
        refresh_loaded_block_ids(&mut blocks);
        assert_ne!(blocks[0].id, blocks[1].id);
    }

    #[test]
    fn history_decoder_accepts_raw_and_compressed_records_after_config_toggle() {
        let block = sample_block(7, "printf hello");
        let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&block).unwrap();
        let compressed = zstd::encode_all(raw.as_slice(), 1).unwrap();

        for prefer_compressed in [false, true] {
            assert_eq!(
                decode_block_record(raw.as_slice(), prefer_compressed)
                    .unwrap()
                    .0
                    .cmd,
                "printf hello"
            );
            assert_eq!(
                decode_block_record(&compressed, prefer_compressed)
                    .unwrap()
                    .0
                    .cmd,
                "printf hello"
            );
        }
    }

    #[test]
    fn styled_history_preserves_the_document_and_legacy_plain_record() {
        let document = jterm_core::screen_replay::FinishedDocument::capture(
            "  \x1b[32m中\x1b[0m\t\x1b]8;;https://example.test/\x07label\x1b]8;;\x07\r\n\r\n",
            (83, 27),
        )
        .unwrap();
        assert_eq!(document.archive.text, "  中\tlabel\n");
        let mut block = sample_block(9, "printf");
        block.output = document.archive.text.clone();
        block.finished_document = Some(Arc::new(document.clone()));
        block.output_notice = Some(super::super::FINISHED_OUTPUT_NOT_RETAINED.into());

        for compressed in [false, true] {
            let frames = encode_history_frames_bounded(
                std::slice::from_ref(&block),
                compressed,
                usize::MAX,
                usize::MAX,
                usize::MAX,
            )
            .unwrap();
            let [frame] = frames.as_slice() else {
                panic!("expected one record");
            };
            let (restored, decoded_len) = decode_block_record(frame, compressed).unwrap();
            assert_eq!(restored.output, block.output);
            assert_eq!(restored.finished_document.as_deref(), Some(&document));
            assert_eq!(restored.output_notice, block.output_notice);

            let bytes = if compressed {
                super::decode_zstd_bounded(frame, super::MAX_DECODED_RECORD_BYTES).unwrap()
            } else {
                frame.clone()
            };
            assert_eq!(decoded_len, bytes.len());
            let legacy = super::decode_rkyv_body(&bytes).expect("legacy reader's body");
            assert_eq!(legacy.output, block.output);
            assert_eq!(legacy.exit_code, block.exit_code);
            assert!(legacy.finished_document.is_none());
        }
    }

    /// The card's output notice survives a save and reload; records saved
    /// before it existed still decode, with no notice. Truncated and
    /// PartlyRetained round-trip the same way as EarlierNotRetained — the
    /// known-set restore gate must not drop either richer variant.
    #[test]
    fn history_keeps_the_output_notice_and_reads_the_schema_before_it() {
        let mut block = sample_block(9, "cargo build");
        block.output_notice = Some(super::super::FINISHED_OUTPUT_NOT_RETAINED.to_string());
        let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&block).unwrap();
        let (decoded, _) = decode_block_record(raw.as_slice(), false).unwrap();
        assert_eq!(
            decoded.output_notice.as_deref(),
            Some(super::super::FINISHED_OUTPUT_NOT_RETAINED)
        );

        for notice in [
            super::super::FINISHED_OUTPUT_TEXT_TRUNCATED,
            super::super::FINISHED_OUTPUT_PARTLY_RETAINED,
        ] {
            let mut richer = sample_block(11, "cargo test");
            richer.output_notice = Some(notice.to_string());
            let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&richer).unwrap();
            let (decoded, _) = decode_block_record(raw.as_slice(), false).unwrap();
            assert_eq!(decoded.output_notice.as_deref(), Some(notice));
            assert_eq!(
                crate::block_view::known_output_notice(notice),
                Some(notice),
                "{notice} must stay in the shared known set"
            );
        }

        let legacy = super::LegacyBlockDataV3 {
            id: 10,
            prompt: "$ ".into(),
            cmd: "make".into(),
            cmd_markup: None,
            output: "built".into(),
            exit_code: Some(2),
            lifecycle_schema: super::super::blocks::BLOCK_LIFECYCLE_SCHEMA_V3,
            completion_provenance: super::super::CompletionProvenanceWire::Unknown,
            start_mark_seen: true,
            estimated_height: 20,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(3),
            duration_ms: Some(2),
            cwd: Some("/tmp".into()),
            cols: 80,
            command_exact: true,
            command_truncated: false,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.cmd, "make");
        assert_eq!(decoded.exit_code, Some(2));
        assert!(decoded.command_exact);
        assert_eq!(decoded.cols, 80);
        assert_eq!(decoded.output_notice, None);
        assert_eq!(
            decoded.lifecycle_schema,
            super::super::blocks::BLOCK_LIFECYCLE_SCHEMA
        );
    }

    /// Near-miss / padded / cased Truncated and PartlyRetained strings must
    /// stay outside the known-set restore gate used when remounting finished
    /// cards from Block history — exact family strings round-trip above.
    #[test]
    fn history_restore_gate_rejects_near_miss_output_notice_strings() {
        for base in [
            super::super::FINISHED_OUTPUT_NOT_RETAINED,
            super::super::FINISHED_OUTPUT_TEXT_TRUNCATED,
            super::super::FINISHED_OUTPUT_PARTLY_RETAINED,
        ] {
            for candidate in [
                format!(" {base}"),
                format!("{base} "),
                format!("\t{base}"),
                format!("{base}\n"),
                format!("{base}\r"),
                format!("\u{00a0}{base}"),
                format!("{base}\u{200b}"),
                format!("\u{feff}{base}"),
                format!("{base}\u{00ad}"),
                // ZWJ / NNBSP / LS / NEL / ideographic / FA catch-up beside
                // the sticky unicode wave — still outside the known-set gate.
                format!("{base}\u{200d}"),
                format!("\u{202f}{base}"),
                format!("{base}\u{2028}"),
                format!("{base}\u{0085}"),
                format!("\u{3000}{base}"),
                format!("{base}\u{2061}"),
                // Punct/thin/hair + en/em/three-per-em + RLI catch-up beside
                // the sticky quad-space wave — still outside the known-set gate.
                format!("{base}\u{2008}"),
                format!("{base}\u{2009}"),
                format!("{base}\u{200a}"),
                format!("\u{2000}{base}"),
                format!("\u{2003}{base}"),
                format!("{base}\u{2004}"),
                format!("\u{2067}{base}\u{2069}"),
                // Hangul fillers / Braille blank / format-control catch-up
                // beside the sticky hangul wave — still outside the known-set.
                format!("{base}\u{115f}"),
                format!("{base}\u{3164}"),
                format!("\u{2800}{base}"),
                format!("{base}\u{206a}"),
                format!("{base}\u{206f}"),
                // Ogham / MVS / CGJ / VS / Khmer inherent catch-up beside the
                // sticky ogham wave — still outside the known-set gate.
                format!("{base}\u{1680}"),
                format!("{base}\u{180e}"),
                format!("{base}\u{034f}"),
                format!("{base}\u{fe00}"),
                format!("\u{fe0f}{base}"),
                format!("{base}\u{17b4}"),
                // Mongolian FVS / mid ZWNBSP / interlinear catch-up beside the
                // sticky FVS wave — still outside the known-set gate.
                format!("{base}\u{180b}"),
                format!("{base}\u{180c}"),
                format!("{base}\u{180d}"),
                format!("{base}\u{feff}"),
                format!("\u{fff9}{base}\u{fffb}"),
                format!("{base}\u{fffa}"),
                // Bidi embeddings/overrides + remaining deprecated format
                // controls beside the sticky bidi wave — still outside the gate.
                format!("\u{202a}{base}\u{202c}"),
                format!("\u{202b}{base}\u{202c}"),
                format!("\u{202d}{base}\u{202c}"),
                format!("\u{202e}{base}\u{202c}"),
                format!("{base}\u{206b}"),
                format!("{base}\u{206c}"),
                format!("{base}\u{206d}"),
                format!("{base}\u{206e}"),
                // Mid-range VS / Mongolian FVS4 catch-up beside the sticky
                // VS/FVS4 wave — still outside the known-set gate.
                format!("{base}\u{fe01}"),
                format!("{base}\u{fe0d}"),
                format!("{base}\u{180f}"),
                // Interior mid-range VS / Mongolian nirugu catch-up beside the
                // sticky FE02/FE0C/nirugu wave — still outside the known-set.
                format!("{base}\u{fe02}"),
                format!("{base}\u{fe0c}"),
                format!("{base}\u{180a}"),
                // Closer mid-range VS / Mongolian Todo soft hyphen catch-up
                // beside the sticky FE03/FE0B/1806 wave — still outside the gate.
                format!("{base}\u{fe03}"),
                format!("{base}\u{fe0b}"),
                format!("{base}\u{1806}"),
                // Inner mid-range VS / Mongolian syllable boundary catch-up
                // beside the sticky FE04/FE0A/1807 wave — still outside the gate.
                format!("{base}\u{fe04}"),
                format!("{base}\u{fe0a}"),
                format!("{base}\u{1807}"),
                // Nesting mid-range VS / Mongolian Manchu comma catch-up beside
                // the sticky FE05/FE09/1808 wave — still outside the gate.
                format!("{base}\u{fe05}"),
                format!("{base}\u{fe09}"),
                format!("{base}\u{1808}"),
                // Deeper nesting mid-range VS / Mongolian Manchu full stop
                // catch-up beside sticky FE06/FE08/1809 — still outside the gate.
                format!("{base}\u{fe06}"),
                format!("{base}\u{fe08}"),
                format!("{base}\u{1809}"),
                // Center mid-range VS / Mongolian birga catch-up beside sticky
                // FE07/1800 — still outside the gate.
                format!("{base}\u{fe07}"),
                format!("{base}\u{1800}"),
                // Mongolian ellipsis catch-up beside sticky 1801 — still outside
                // the gate (one edge).
                format!("{base}\u{1801}"),
                // Mongolian comma catch-up beside sticky 1802 — still outside
                // the gate (one edge).
                format!("{base}\u{1802}"),
                // Mongolian full stop catch-up beside sticky 1803 — still outside
                // the gate (one edge).
                format!("{base}\u{1803}"),
                // Mongolian colon catch-up beside sticky 1804 — still outside
                // the gate (one edge).
                format!("{base}\u{1804}"),
                // Mongolian four dots catch-up beside sticky 1805 — still outside
                // the gate (one edge).
                format!("{base}\u{1805}"),
                // Fullwidth colon catch-up beside sticky FF1A — still outside
                // the gate (one edge).
                format!("{base}\u{ff1a}"),
                // Fullwidth semicolon catch-up beside sticky FF1B — still outside
                // the gate (one edge).
                format!("{base}\u{ff1b}"),
                // Fullwidth less-than catch-up beside sticky FF1C — still outside
                // the gate (one edge).
                format!("{base}\u{ff1c}"),
                // Fullwidth equals catch-up beside sticky FF1D — still outside
                // the gate (one edge).
                format!("{base}\u{ff1d}"),
                // Fullwidth greater-than catch-up beside sticky FF1E — still outside
                // the gate (one edge).
                format!("{base}\u{ff1e}"),
                // Fullwidth question mark catch-up beside sticky FF1F — still outside
                // the gate (one edge).
                format!("{base}\u{ff1f}"),
                // Fullwidth commercial at catch-up beside sticky FF20 — still outside
                // the gate (one edge).
                format!("{base}\u{ff20}"),
                // Fullwidth latin A catch-up beside sticky FF21 — still outside
                // the gate (one edge).
                format!("{base}\u{ff21}"),
                // Fullwidth latin B catch-up beside sticky FF22 — still outside
                // the gate (one edge).
                format!("{base}\u{ff22}"),
                // Fullwidth latin C catch-up beside sticky FF23 — still outside
                // the gate (one edge).
                format!("{base}\u{ff23}"),
                // Fullwidth latin D catch-up beside sticky FF24 — still outside
                // the gate (one edge).
                format!("{base}\u{ff24}"),
                // Fullwidth latin E catch-up beside sticky FF25 — still outside
                // the gate (one edge).
                format!("{base}\u{ff25}"),
                // Fullwidth latin F catch-up beside sticky FF26 — still outside
                // the gate (one edge).
                format!("{base}\u{ff26}"),
                // Fullwidth latin G catch-up beside sticky FF27 — still outside
                // the gate (one edge).
                format!("{base}\u{ff27}"),
                // Fullwidth latin H catch-up beside sticky FF28 — still outside
                // the gate (one edge).
                format!("{base}\u{ff28}"),
                // Fullwidth latin I catch-up beside sticky FF29 — still outside
                // the gate (one edge).
                format!("{base}\u{ff29}"),
                // Fullwidth latin J catch-up beside sticky FF2A — still outside
                // the gate (one edge).
                format!("{base}\u{ff2a}"),
                // Fullwidth latin K catch-up beside sticky FF2B — still outside
                // the gate (one edge).
                format!("{base}\u{ff2b}"),
                // Fullwidth latin L catch-up beside sticky FF2C — still outside
                // the gate (one edge).
                format!("{base}\u{ff2c}"),
                // Fullwidth latin M catch-up beside sticky FF2D — still outside
                // the gate (one edge).
                format!("{base}\u{ff2d}"),
                // Fullwidth latin N catch-up beside sticky FF2E — still outside
                // the gate (one edge).
                format!("{base}\u{ff2e}"),
                // Fullwidth latin O catch-up beside sticky FF2F — still outside
                // the gate (one edge).
                format!("{base}\u{ff2f}"),
                // Fullwidth latin P catch-up beside sticky FF30 — still outside
                // the gate (one edge).
                format!("{base}\u{ff30}"),
                // Fullwidth latin Q catch-up beside sticky FF31 — still outside
                // the gate (one edge).
                format!("{base}\u{ff31}"),
                // Fullwidth latin R catch-up beside sticky FF32 — still outside
                // the gate (one edge).
                format!("{base}\u{ff32}"),
                // Fullwidth latin S catch-up beside sticky FF33 — still outside
                // the gate (one edge).
                format!("{base}\u{ff33}"),
                // Fullwidth latin T catch-up beside sticky FF34 — still outside
                // the gate (one edge).
                format!("{base}\u{ff34}"),
                // Fullwidth latin U catch-up beside sticky FF35 — still outside
                // the gate (one edge).
                format!("{base}\u{ff35}"),
                // Fullwidth latin V catch-up beside sticky FF36 — still outside
                // the gate (one edge).
                format!("{base}\u{ff36}"),
                // Fullwidth latin W catch-up beside sticky FF37 — still outside
                // the gate (one edge).
                format!("{base}\u{ff37}"),
                // Fullwidth latin X catch-up beside sticky FF38 — still outside
                // the gate (one edge).
                format!("{base}\u{ff38}"),
                // Fullwidth latin Y catch-up beside sticky FF39 — still outside
                // the gate (one edge).
                format!("{base}\u{ff39}"),
                // Fullwidth latin Z catch-up beside sticky FF3A — still outside
                // the gate (one edge).
                format!("{base}\u{ff3a}"),
                // Fullwidth left square bracket catch-up beside sticky FF3B — still
                // outside the gate (one edge).
                format!("{base}\u{ff3b}"),
                // Fullwidth reverse solidus catch-up beside sticky FF3C — still
                // outside the gate (one edge).
                format!("{base}\u{ff3c}"),
                // Fullwidth right square bracket catch-up beside sticky FF3D — still
                // outside the gate (one edge).
                format!("{base}\u{ff3d}"),
                // Fullwidth circumflex catch-up beside sticky FF3E — still
                // outside the gate (one edge).
                format!("{base}\u{ff3e}"),
                // Fullwidth low line catch-up beside sticky FF3F — still
                // outside the gate (one edge).
                format!("{base}\u{ff3f}"),
                // Fullwidth grave catch-up beside sticky FF40 — still
                // outside the gate (one edge).
                format!("{base}\u{ff40}"),
                // Fullwidth latin small a catch-up beside sticky FF41 — still
                // outside the gate (one edge).
                format!("{base}\u{ff41}"),
                // Fullwidth latin small b catch-up beside sticky FF42 — still
                // outside the gate (one edge).
                format!("{base}\u{ff42}"),
                // Fullwidth latin small c catch-up beside sticky FF43 — still
                // outside the gate (one edge).
                format!("{base}\u{ff43}"),
                // Fullwidth latin small d catch-up beside sticky FF44 — still
                // outside the gate (one edge).
                format!("{base}\u{ff44}"),
                // Fullwidth latin small e catch-up beside sticky FF45 — still
                // outside the gate (one edge).
                format!("{base}\u{ff45}"),
                // Fullwidth latin small f catch-up beside sticky FF46 — still
                // outside the gate (one edge).
                format!("{base}\u{ff46}"),
                // Fullwidth latin small g catch-up beside sticky FF47 — still
                // outside the gate (one edge).
                format!("{base}\u{ff47}"),
                // Fullwidth latin small h catch-up beside sticky FF48 — still
                // outside the gate (one edge).
                format!("{base}\u{ff48}"),
                // Fullwidth latin small i catch-up beside sticky FF49 — still
                // outside the gate (one edge).
                format!("{base}\u{ff49}"),
                // Fullwidth latin small j catch-up beside sticky FF4A — still
                // outside the gate (one edge).
                format!("{base}\u{ff4a}"),
                // Fullwidth latin small k catch-up beside sticky FF4B — still
                // outside the gate (one edge).
                format!("{base}\u{ff4b}"),
                // Fullwidth latin small l catch-up beside sticky FF4C — still
                // outside the gate (one edge).
                format!("{base}\u{ff4c}"),
                // Fullwidth latin small m catch-up beside sticky FF4D — still
                // outside the gate (one edge).
                format!("{base}\u{ff4d}"),
                // Fullwidth latin small n catch-up beside sticky FF4E — still
                // outside the gate (one edge).
                format!("{base}\u{ff4e}"),
                // Fullwidth latin small o catch-up beside sticky FF4F — still
                // outside the gate (one edge).
                format!("{base}\u{ff4f}"),
                // Fullwidth latin small p catch-up beside sticky FF50 — still
                // outside the gate (one edge).
                format!("{base}\u{ff50}"),
                // Fullwidth latin small q catch-up beside sticky FF51 — still
                // outside the gate (one edge).
                format!("{base}\u{ff51}"),
                // Fullwidth latin small r catch-up beside sticky FF52 — still
                // outside the gate (one edge).
                format!("{base}\u{ff52}"),
                // Fullwidth latin small s catch-up beside sticky FF53 — still
                // outside the gate (one edge).
                format!("{base}\u{ff53}"),
                // Fullwidth latin small t catch-up beside sticky FF54 — still
                // outside the gate (one edge).
                format!("{base}\u{ff54}"),
                // Fullwidth latin small u catch-up beside sticky FF55 — still
                // outside the gate (one edge).
                format!("{base}\u{ff55}"),
                // Fullwidth latin small v catch-up beside sticky FF56 — still
                // outside the gate (one edge).
                format!("{base}\u{ff56}"),
                // Fullwidth latin small w catch-up beside sticky FF57 — still
                // outside the gate (one edge).
                format!("{base}\u{ff57}"),
                // Fullwidth latin small x catch-up beside sticky FF58 — still
                // outside the gate (one edge).
                format!("{base}\u{ff58}"),
                // Fullwidth latin small y catch-up beside sticky FF59 — still
                // outside the gate (one edge).
                format!("{base}\u{ff59}"),
                // Fullwidth latin small z catch-up beside sticky FF5A — still
                // outside the gate (one edge).
                format!("{base}\u{ff5a}"),
                // Fullwidth left curly bracket catch-up beside sticky FF5B — still
                // outside the gate (one edge).
                format!("{base}\u{ff5b}"),
                // Fullwidth vertical line catch-up beside sticky FF5C — still
                // outside the gate (one edge).
                format!("{base}\u{ff5c}"),
                // Fullwidth right curly bracket catch-up beside sticky FF5D — still
                // outside the gate (one edge).
                format!("{base}\u{ff5d}"),
                // Fullwidth tilde catch-up beside sticky FF5E — still
                // outside the gate (one edge).
                format!("{base}\u{ff5e}"),
                // Fullwidth left white parenthesis catch-up beside sticky FF5F — still
                // outside the gate (one edge).
                format!("{base}\u{ff5f}"),
                // Fullwidth right white parenthesis catch-up beside sticky FF60 — still
                // outside the gate (one edge).
                format!("{base}\u{ff60}"),
                // Halfwidth ideographic full stop catch-up beside sticky FF61 — still
                // outside the gate (one edge).
                format!("{base}\u{ff61}"),
                // Halfwidth left corner bracket catch-up beside sticky FF62 — still
                // outside the gate (one edge).
                format!("{base}\u{ff62}"),
                // Halfwidth right corner bracket catch-up beside sticky FF63 — still
                // outside the gate (one edge).
                format!("{base}\u{ff63}"),
                // Halfwidth ideographic comma catch-up beside sticky FF64 — still
                // outside the gate (one edge).
                format!("{base}\u{ff64}"),
                // Halfwidth katakana middle dot catch-up beside sticky FF65 — still
                // outside the gate (one edge).
                format!("{base}\u{ff65}"),
                // Halfwidth katakana letter wo catch-up beside sticky FF66 — still
                // outside the gate (one edge).
                format!("{base}\u{ff66}"),
                // Halfwidth katakana letter small a catch-up beside sticky FF67 — still
                // outside the gate (one edge).
                format!("{base}\u{ff67}"),
                // Halfwidth katakana letter small i catch-up beside sticky FF68 — still
                // outside the gate (one edge).
                format!("{base}\u{ff68}"),
                // Halfwidth katakana letter small u catch-up beside sticky FF69 — still
                // outside the gate (one edge).
                format!("{base}\u{ff69}"),
                // Halfwidth katakana letter small e catch-up beside sticky FF6A — still
                // outside the gate (one edge).
                format!("{base}\u{ff6a}"),
                // Halfwidth katakana letter small o catch-up beside sticky FF6B — still
                // outside the gate (one edge).
                format!("{base}\u{ff6b}"),
                // Halfwidth katakana letter small tu catch-up beside sticky FF6C — still
                // outside the gate (one edge).
                format!("{base}\u{ff6c}"),
                // Halfwidth katakana letter small ya catch-up beside sticky FF6D — still
                // outside the gate (one edge).
                format!("{base}\u{ff6d}"),
                // Halfwidth katakana letter small yu catch-up beside sticky FF6E — still
                // outside the gate (one edge).
                format!("{base}\u{ff6e}"),
                // Halfwidth katakana letter small yo catch-up beside sticky FF6F — still
                // outside the gate (one edge).
                format!("{base}\u{ff6f}"),
                // Halfwidth katakana-hiragana prolonged sound mark catch-up beside sticky FF70 — still
                // outside the gate (one edge).
                format!("{base}\u{ff70}"),
                // Halfwidth katakana letter a catch-up beside sticky FF71 — still
                // outside the gate (one edge).
                format!("{base}\u{ff71}"),
                // Halfwidth katakana letter i catch-up beside sticky FF72 — still
                // outside the gate (one edge).
                format!("{base}\u{ff72}"),
                // Halfwidth katakana letter u catch-up beside sticky FF73 — still
                // outside the gate (one edge).
                format!("{base}\u{ff73}"),
                // Halfwidth katakana letter e catch-up beside sticky FF74 — still
                // outside the gate (one edge).
                format!("{base}\u{ff74}"),
                // Halfwidth katakana letter o catch-up beside sticky FF75 — still
                // outside the gate (one edge).
                format!("{base}\u{ff75}"),
                // Halfwidth katakana letter ka catch-up beside sticky FF76 — still
                // outside the gate (one edge).
                format!("{base}\u{ff76}"),
                // Halfwidth katakana letter ki catch-up beside sticky FF77 — still
                // outside the gate (one edge).
                format!("{base}\u{ff77}"),
                // Halfwidth katakana letter ku catch-up beside sticky FF78 — still
                // outside the gate (one edge).
                format!("{base}\u{ff78}"),
                // Halfwidth katakana letter ke catch-up beside sticky FF79 — still
                // outside the gate (one edge).
                format!("{base}\u{ff79}"),
                // Halfwidth katakana letter ko catch-up beside sticky FF7A — still
                // outside the gate (one edge).
                format!("{base}\u{ff7a}"),
                // Halfwidth katakana letter sa catch-up beside sticky FF7B — still
                // outside the gate (one edge).
                format!("{base}\u{ff7b}"),
                // Halfwidth katakana letter si catch-up beside sticky FF7C — still
                // outside the gate (one edge).
                format!("{base}\u{ff7c}"),
                // Halfwidth katakana letter su catch-up beside sticky FF7D — still
                // outside the gate (one edge).
                format!("{base}\u{ff7d}"),
                // Halfwidth katakana letter se catch-up beside sticky FF7E — still
                // outside the gate (one edge).
                format!("{base}\u{ff7e}"),
                // Halfwidth katakana letter so catch-up beside sticky FF7F — still
                // outside the gate (one edge).
                format!("{base}\u{ff7f}"),
                // Halfwidth katakana letter ta catch-up beside sticky FF80 — still
                // outside the gate (one edge).
                format!("{base}\u{ff80}"),
                // Halfwidth katakana letter ti catch-up beside sticky FF81 — still
                // outside the gate (one edge).
                format!("{base}\u{ff81}"),
                // Halfwidth katakana letter tu catch-up beside sticky FF82 — still
                // outside the gate (one edge).
                format!("{base}\u{ff82}"),
                // Halfwidth katakana letter te catch-up beside sticky FF83 — still
                // outside the gate (one edge).
                format!("{base}\u{ff83}"),
                // Halfwidth katakana letter to catch-up beside sticky FF84 — still
                // outside the gate (one edge).
                format!("{base}\u{ff84}"),
                // Halfwidth katakana letter na catch-up beside sticky FF85 — still
                // outside the gate (one edge).
                format!("{base}\u{ff85}"),
                // Halfwidth katakana letter ni catch-up beside sticky FF86 — still
                // outside the gate (one edge).
                format!("{base}\u{ff86}"),
                // Halfwidth katakana letter nu catch-up beside sticky FF87 — still
                // outside the gate (one edge).
                format!("{base}\u{ff87}"),
                // Halfwidth katakana letter ne catch-up beside sticky FF88 — still
                // outside the gate (one edge).
                format!("{base}\u{ff88}"),
                // Halfwidth katakana letter no catch-up beside sticky FF89 — still
                // outside the gate (one edge).
                format!("{base}\u{ff89}"),
                // Halfwidth katakana letter ha catch-up beside sticky FF8A — still
                // outside the gate (one edge).
                format!("{base}\u{ff8a}"),
                // Halfwidth katakana letter hi catch-up beside sticky FF8B — still
                // outside the gate (one edge).
                format!("{base}\u{ff8b}"),
                // Halfwidth katakana letter hu catch-up beside sticky FF8C — still
                // outside the gate (one edge).
                format!("{base}\u{ff8c}"),
                // Halfwidth katakana letter he catch-up beside sticky FF8D — still
                // outside the gate (one edge).
                format!("{base}\u{ff8d}"),
                // Halfwidth katakana letter ho catch-up beside sticky FF8E — still
                // outside the gate (one edge).
                format!("{base}\u{ff8e}"),
                // Halfwidth katakana letter ma catch-up beside sticky FF8F — still
                // outside the gate (one edge).
                format!("{base}\u{ff8f}"),
                // Halfwidth katakana letter mi catch-up beside sticky FF90 — still
                // outside the gate (one edge).
                format!("{base}\u{ff90}"),
                // Halfwidth katakana letter mu catch-up beside sticky FF91 — still
                // outside the gate (one edge).
                format!("{base}\u{ff91}"),
                // Halfwidth katakana letter me catch-up beside sticky FF92 — still
                // outside the gate (one edge).
                format!("{base}\u{ff92}"),
                // Halfwidth katakana letter mo catch-up beside sticky FF93 — still
                // outside the gate (one edge).
                format!("{base}\u{ff93}"),
                // Halfwidth katakana letter ya catch-up beside sticky FF94 — still
                // outside the gate (one edge).
                format!("{base}\u{ff94}"),
                // Halfwidth katakana letter yu catch-up beside sticky FF95 — still
                // outside the gate (one edge).
                format!("{base}\u{ff95}"),
                // Halfwidth katakana letter yo catch-up beside sticky FF96 — still
                // outside the gate (one edge).
                format!("{base}\u{ff96}"),
                // Halfwidth katakana letter small tsu catch-up beside sticky FF97 — still
                // outside the gate (one edge).
                format!("{base}\u{ff97}"),
                // Halfwidth katakana letter ta catch-up beside sticky FF98 — still
                // outside the gate (one edge).
                format!("{base}\u{ff98}"),
                // Halfwidth katakana letter chi catch-up beside sticky FF99 — still
                // outside the gate (one edge).
                format!("{base}\u{ff99}"),
                // Halfwidth katakana letter tsu catch-up beside sticky FF9A — still
                // outside the gate (one edge).
                format!("{base}\u{ff9a}"),
                // Halfwidth katakana letter te catch-up beside sticky FF9B — still
                // outside the gate (one edge).
                format!("{base}\u{ff9b}"),
                // Halfwidth katakana letter to catch-up beside sticky FF9C — still
                // outside the gate (one edge).
                format!("{base}\u{ff9c}"),
                // Halfwidth katakana letter na catch-up beside sticky FF9D — still
                // outside the gate (one edge).
                format!("{base}\u{ff9d}"),
                // Halfwidth katakana letter ni catch-up beside sticky FF9E — still
                // outside the gate (one edge).
                format!("{base}\u{ff9e}"),
                // Halfwidth katakana letter nu catch-up beside sticky FF9F — still
                // outside the gate (one edge).
                format!("{base}\u{ff9f}"),
                // Halfwidth hangul filler catch-up beside sticky FFA0 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa0}"),
                // Halfwidth hangul letter kiyeok catch-up beside sticky FFA1 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa1}"),
                // Halfwidth hangul letter ssangkiyeok catch-up beside sticky FFA2 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa2}"),
                // Halfwidth hangul letter kiyeok-sios catch-up beside sticky FFA3 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa3}"),
                // Halfwidth hangul letter nieun catch-up beside sticky FFA4 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa4}"),
                // Halfwidth hangul letter nieun-cieuc catch-up beside sticky FFA5 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa5}"),
                // Halfwidth hangul letter nieun-hieuh catch-up beside sticky FFA6 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa6}"),
                // Halfwidth hangul letter tikeut catch-up beside sticky FFA7 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa7}"),
                // Halfwidth hangul letter ssangtikeut catch-up beside sticky FFA8 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa8}"),
                // Halfwidth hangul letter tikeut-sios catch-up beside sticky FFA9 — still
                // outside the gate (one edge).
                format!("{base}\u{ffa9}"),
                // Halfwidth hangul letter rieul catch-up beside sticky FFAA — still
                // outside the gate (one edge).
                format!("{base}\u{ffaa}"),
                // Halfwidth hangul letter rieul-kiyeok catch-up beside sticky FFAB — still
                // outside the gate (one edge).
                format!("{base}\u{ffab}"),
                // Halfwidth hangul letter rieul-mieum catch-up beside sticky FFAC — still
                // outside the gate (one edge).
                format!("{base}\u{ffac}"),
                // Halfwidth hangul letter rieul-pieup catch-up beside sticky FFAD — still
                // outside the gate (one edge).
                format!("{base}\u{ffad}"),
                // Halfwidth hangul letter rieul-sios catch-up beside sticky FFAE — still
                // outside the gate (one edge).
                format!("{base}\u{ffae}"),
                // Halfwidth hangul letter rieul-thieuth catch-up beside sticky FFAF — still
                // outside the gate (one edge).
                format!("{base}\u{ffaf}"),
                // Halfwidth hangul letter rieul-phieuph catch-up beside sticky FFB0 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb0}"),
                // Halfwidth hangul letter rieul-hieuh catch-up beside sticky FFB1 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb1}"),
                // Halfwidth hangul letter mieum catch-up beside sticky FFB2 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb2}"),
                // Halfwidth hangul letter pieup catch-up beside sticky FFB3 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb3}"),
                // Halfwidth hangul letter ssangpieup catch-up beside sticky FFB4 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb4}"),
                // Halfwidth hangul letter pieup-sios catch-up beside sticky FFB5 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb5}"),
                // Halfwidth hangul letter sios catch-up beside sticky FFB6 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb6}"),
                // Halfwidth hangul letter ssangsios catch-up beside sticky FFB7 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb7}"),
                // Halfwidth hangul letter ieung catch-up beside sticky FFB8 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb8}"),
                // Halfwidth hangul letter cieuc catch-up beside sticky FFB9 — still
                // outside the gate (one edge).
                format!("{base}\u{ffb9}"),
                // Halfwidth hangul letter ssangcieuc catch-up beside sticky FFBA — still
                // outside the gate (one edge).
                format!("{base}\u{ffba}"),
                // Halfwidth hangul letter chieuch catch-up beside sticky FFBB — still
                // outside the gate (one edge).
                format!("{base}\u{ffbb}"),
                // Halfwidth hangul letter khieukh catch-up beside sticky FFBC — still
                // outside the gate (one edge).
                format!("{base}\u{ffbc}"),
                // Halfwidth hangul letter thieuth catch-up beside sticky FFBD — still
                // outside the gate (one edge).
                format!("{base}\u{ffbd}"),
                // Halfwidth hangul letter phieuph catch-up beside sticky FFBE — still
                // outside the gate (one edge).
                format!("{base}\u{ffbe}"),
                // Halfwidth hangul letter hieuh catch-up beside sticky FFBF — still
                // outside the gate (one edge).
                format!("{base}\u{ffbf}"),
                // Halfwidth cent sign catch-up beside sticky FFE0 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe0}"),
                // Halfwidth pound sign catch-up beside sticky FFE1 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe1}"),
                // Halfwidth yen sign catch-up beside sticky FFE2 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe2}"),
                // Halfwidth macron catch-up beside sticky FFE3 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe3}"),
                // Halfwidth broken bar catch-up beside sticky FFE4 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe4}"),
                // Halfwidth won sign catch-up beside sticky FFE5 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe5}"),
                // Halfwidth double vertical line catch-up beside sticky FFE6 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe6}"),
                // Halfwidth forms light vertical catch-up beside sticky FFE8 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe8}"),
                // Halfwidth forms light down catch-up beside sticky FFE9 — still
                // outside the gate (one edge).
                format!("{base}\u{ffe9}"),
                // Halfwidth forms light up catch-up beside sticky FFEA — still
                // outside the gate (one edge).
                format!("{base}\u{ffea}"),
                // Halfwidth forms light left catch-up beside sticky FFEB — still
                // outside the gate (one edge).
                format!("{base}\u{ffeb}"),
                // Halfwidth forms light right catch-up beside sticky FFEC — still
                // outside the gate (one edge).
                format!("{base}\u{ffec}"),
                // Halfwidth black square catch-up beside sticky FFED — still
                // outside the gate (one edge).
                format!("{base}\u{ffed}"),
                // Halfwidth white circle catch-up beside sticky FFEE — still
                // outside the gate (one edge).
                format!("{base}\u{ffee}"),
                // Interlinear annotation anchor catch-up beside sticky FFF9 — still
                // outside the gate (one edge).
                format!("{base}\u{fff9}"),
                // Interlinear annotation separator catch-up beside sticky FFFA — still
                // outside the gate (one edge).
                format!("{base}\u{fffa}"),
                // Interlinear annotation terminator catch-up beside sticky FFFB — still
                // outside the gate (one edge).
                format!("{base}\u{fffb}"),
                // Object replacement character catch-up beside sticky FFFC — still
                // outside the gate (one edge).
                format!("{base}\u{fffc}"),
                // Replacement character catch-up beside sticky FFFD — still
                // outside the gate (one edge).
                format!("{base}\u{fffd}"),
                // Linear B syllable B008 A catch-up beside sticky 10000 — still
                // outside the gate (one edge).
                format!("{base}\u{10000}"),
                // Linear B syllable B038 E catch-up beside sticky 10001 — still
                // outside the gate (one edge).
                format!("{base}\u{10001}"),
                // Linear B syllable B028 I catch-up beside sticky 10002 — still
                // outside the gate (one edge).
                format!("{base}\u{10002}"),
                // Linear B syllable B053 O catch-up beside sticky 10003 — still
                // outside the gate (one edge).
                format!("{base}\u{10003}"),
                // Linear B syllable B061 U catch-up beside sticky 10004 — still
                // outside the gate (one edge).
                format!("{base}\u{10004}"),
                // Linear B syllable B010 DA catch-up beside sticky 10005 — still
                // outside the gate (one edge).
                format!("{base}\u{10005}"),
                // Linear B syllable B007 DE catch-up beside sticky 10006 — still
                // outside the gate (one edge).
                format!("{base}\u{10006}"),
                // Linear B syllable B011 DI catch-up beside sticky 10007 — still
                // outside the gate (one edge).
                format!("{base}\u{10007}"),
                // Linear B syllable B012 DO catch-up beside sticky 10008 — still
                // outside the gate (one edge).
                format!("{base}\u{10008}"),
                // Linear B syllable B013 DU catch-up beside sticky 10009 — still
                // outside the gate (one edge).
                format!("{base}\u{10009}"),
                // Linear B syllable B014 DWE catch-up beside sticky 1000A — still
                // outside the gate (one edge).
                format!("{base}\u{1000a}"),
                base.to_ascii_uppercase(),
                format!("{base}!"),
            ] {
                assert_eq!(
                    crate::block_view::known_output_notice(&candidate),
                    None,
                    "near-miss {candidate:?} must not remount as a finished-card notice"
                );
                let mut block = sample_block(12, "cargo check");
                block.output_notice = Some(candidate.clone());
                let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&block).unwrap();
                let (decoded, _) = decode_block_record(raw.as_slice(), false).unwrap();
                // Raw bytes may survive decode, but the remount gate drops them.
                assert_eq!(
                    decoded
                        .output_notice
                        .as_deref()
                        .and_then(crate::block_view::known_output_notice),
                    None,
                    "restore gate must drop near-miss {candidate:?}"
                );
            }
        }
    }

    #[test]
    fn history_decoder_rejects_oversized_individual_fields() {
        let mut block = sample_block(8, "safe");
        block.cmd = "x".repeat(MAX_HISTORY_COMMAND_BYTES + 1);
        let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&block).unwrap();
        let error = match decode_block_record(raw.as_slice(), false) {
            Ok(_) => panic!("oversized history command unexpectedly decoded"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn history_decoder_accepts_pre_lifecycle_option_status_frames() {
        let legacy = super::LegacyBlockDataV2 {
            id: 2,
            prompt: "prompt".to_string(),
            cmd: "maybe".to_string(),
            cmd_markup: None,
            output: "output".to_string(),
            exit_code: None,
            estimated_height: 32,
            line_count: 1,
            start_time_ms: Some(5),
            end_time_ms: Some(9),
            duration_ms: Some(4),
            cwd: Some("/tmp".to_string()),
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.cmd, "maybe");
        assert_eq!(decoded.exit_code, None);
        assert_eq!(
            decoded.completion_provenance,
            super::super::CompletionProvenanceWire::Unknown
        );
        assert!(!decoded.start_mark_seen);
    }

    #[test]
    fn pre_lifecycle_background_fields_are_normalized() {
        let legacy = super::LegacyBlockDataV2 {
            id: 6,
            prompt: "forged prompt".into(),
            cmd: String::new(),
            cmd_markup: None,
            output: "background".into(),
            exit_code: Some(9),
            estimated_height: 1,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(2),
            duration_ms: Some(1),
            cwd: None,
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert!(decoded.is_background());
        assert_eq!(decoded.exit_code, None);
        assert_eq!(decoded.start_time_ms, None);
        assert_eq!(decoded.end_time_ms, None);
        assert_eq!(decoded.duration_ms, None);
        assert_eq!(
            decoded.completion_provenance,
            super::super::CompletionProvenanceWire::Unknown
        );
        assert!(!decoded.start_mark_seen);
    }

    /// Round 8 changed `BlockData::exit_code` from `i32` to `Option<i32>`. A
    /// history file written before that must still decode — dropping every old
    /// frame on upgrade would silently erase the user's saved blocks.
    #[test]
    fn history_decoder_accepts_pre_round8_frames_with_bare_exit_codes() {
        let legacy = super::LegacyBlockDataV1 {
            id: 3,
            prompt: "prompt".to_string(),
            cmd: "false".to_string(),
            cmd_markup: None,
            output: "output".to_string(),
            exit_code: 1,
            estimated_height: 32,
            line_count: 1,
            start_time_ms: Some(5),
            end_time_ms: Some(9),
            duration_ms: Some(4),
            cwd: Some("/tmp".to_string()),
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();

        for prefer_compressed in [false, true] {
            let (decoded, _) = decode_block_record(encoded.as_slice(), prefer_compressed).unwrap();
            assert_eq!(decoded.cmd, "false");
            assert_eq!(decoded.output, "output");
            assert_eq!(decoded.exit_code, Some(1));
            assert_eq!(
                decoded.completion_provenance,
                super::super::CompletionProvenanceWire::JournalRecovered
            );
            assert!(decoded.start_mark_seen);
            assert_eq!(decoded.cwd.as_deref(), Some("/tmp"));
        }

        // Round-trip of the current schema still prefers the current shape,
        // including the honest unknown.
        let unknown = BlockData {
            exit_code: None,
            ..sample_block(4, "unreported")
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&unknown).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.exit_code, None);
    }

    #[test]
    fn pre_round8_zero_is_unknown_because_old_schema_conflated_success_and_absence() {
        let legacy = super::LegacyBlockDataV1 {
            id: 5,
            prompt: "prompt".into(),
            cmd: "maybe-success".into(),
            cmd_markup: None,
            output: "output".into(),
            exit_code: 0,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(2),
            duration_ms: Some(1),
            cwd: None,
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.exit_code, None);
        assert_eq!(
            decoded.completion_provenance,
            super::super::CompletionProvenanceWire::Unknown
        );
        assert!(!decoded.start_mark_seen);
        assert_eq!(decoded.start_time_ms, None);
        assert_eq!(decoded.end_time_ms, None);
        assert_eq!(decoded.duration_ms, None);
    }

    #[test]
    fn push_bounded_back_keeps_only_recent_items() {
        let mut items = VecDeque::new();

        for item in 0..5 {
            push_bounded_back(&mut items, item, 3);
        }

        assert_eq!(items.into_iter().collect::<Vec<_>>(), vec![2, 3, 4]);
    }

    #[test]
    fn push_bounded_back_honors_zero_limit() {
        let mut items = VecDeque::new();

        push_bounded_back(&mut items, 1, 0);

        assert!(items.is_empty());
    }

    #[test]
    fn incremental_loaded_record_retention_honors_exact_over_and_tiny_budgets() {
        let first = sample_block(1, "first");
        let second = sample_block(2, "second");
        let first_cost = estimated_loaded_block_owned_bytes(&first);
        let second_cost = estimated_loaded_block_owned_bytes(&second);
        let exact = first_cost.checked_add(second_cost).unwrap();

        let mut blocks = VecDeque::new();
        let mut costs = VecDeque::new();
        let mut retained = 0;
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                first.clone(),
                10,
                exact,
                &mut retained,
            ),
            0
        );
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                second.clone(),
                10,
                exact,
                &mut retained,
            ),
            0
        );
        assert_eq!(retained, exact);

        let mut blocks = VecDeque::new();
        let mut costs = VecDeque::new();
        let mut retained = 0;
        push_loaded_record_bounded(&mut blocks, &mut costs, first, 10, exact - 1, &mut retained);
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                second.clone(),
                10,
                exact - 1,
                &mut retained,
            ),
            1
        );
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].cmd, "second");
        assert_eq!(retained, second_cost);

        let mut blocks = VecDeque::new();
        let mut costs = VecDeque::new();
        let mut retained = 0;
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                second,
                10,
                second_cost - 1,
                &mut retained,
            ),
            1
        );
        assert!(blocks.is_empty());
        assert_eq!(retained, 0);

        let mut blocks = VecDeque::new();
        let mut costs = VecDeque::new();
        let mut retained = 0;
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                sample_block(3, "count-old"),
                1,
                usize::MAX,
                &mut retained,
            ),
            0
        );
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                sample_block(4, "count-new"),
                1,
                usize::MAX,
                &mut retained,
            ),
            1,
            "count truncation must revoke deletion authority just like byte truncation"
        );
        assert_eq!(blocks[0].cmd, "count-new");

        let mut zero_retained = 0;
        assert_eq!(
            push_loaded_record_bounded(
                &mut VecDeque::new(),
                &mut VecDeque::new(),
                sample_block(5, "zero-count"),
                0,
                usize::MAX,
                &mut zero_retained,
            ),
            1
        );

        let mut blocks = VecDeque::new();
        let mut costs = VecDeque::new();
        let mut retained = 0;
        for id in 10..13 {
            assert_eq!(
                push_loaded_record_bounded(
                    &mut blocks,
                    &mut costs,
                    sample_block(id, "existing"),
                    3,
                    usize::MAX,
                    &mut retained,
                ),
                0
            );
        }
        assert_eq!(
            push_loaded_record_bounded(
                &mut blocks,
                &mut costs,
                sample_block(13, "cannot-fit"),
                3,
                0,
                &mut retained,
            ),
            4,
            "one count eviction plus two remaining records and the rejected incoming record are four distinct omissions"
        );
        assert!(blocks.is_empty());
        assert_eq!(retained, 0);
    }

    #[test]
    fn late_history_load_keeps_live_commands_newest_and_respects_cap() {
        let loaded = vec![
            sample_block(1, "old-1"),
            sample_block(2, "old-2"),
            sample_block(3, "old-3"),
        ];

        let kept = loaded_prefix_for_live(&loaded, 2, 4);
        assert!(std::ptr::eq(kept, &loaded[1..]));
        assert_eq!(
            kept.iter()
                .map(|block| block.cmd.as_str())
                .collect::<Vec<_>>(),
            ["old-2", "old-3"]
        );
        assert!(loaded_prefix_for_live(&loaded, 4, 4).is_empty());
    }

    #[test]
    fn history_load_refuses_a_symlink_instead_of_following_it() {
        let dir = TestDir::new("no-follow-load");
        let target = dir.path().join("target.bin");
        let link = dir.path().join("history.bin");
        fs::write(&target, b"not history").unwrap();
        symlink(&target, &link).unwrap();

        let Err(error) = read_history_snapshot(&link, false, 10) else {
            panic!("a symlink must not be accepted as Block history");
        };
        assert!(matches!(
            error.raw_os_error(),
            Some(code) if code == nix::libc::ELOOP
        ));
        assert_eq!(fs::read(&target).unwrap(), b"not history");
    }

    #[test]
    fn history_load_rejects_fifo_without_blocking() {
        let dir = TestDir::new("nonblocking-fifo-load");
        let fifo = dir.path().join("history.fifo");
        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        let result = unsafe { nix::libc::mkfifo(fifo_c.as_ptr(), 0o600) };
        assert_eq!(result, 0, "mkfifo failed: {}", io::Error::last_os_error());

        let Err(error) = read_history_snapshot(&fifo, false, 10) else {
            panic!("a FIFO must not be accepted as Block history");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn history_load_rejects_multiply_linked_regular_file() {
        let dir = TestDir::new("hardlink-load");
        let history = dir.path().join("history.bin");
        let alias = dir.path().join("alias.bin");
        fs::write(&history, []).unwrap();
        fs::hard_link(&history, &alias).unwrap();

        let Err(error) = read_history_snapshot(&history, false, 10) else {
            panic!("a multiply-linked file must not be accepted as Block history");
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn history_load_rejects_oversized_file_before_scanning() {
        let dir = TestDir::new("oversized-load");
        let history = dir.path().join("history.bin");
        let file = fs::File::create(&history).unwrap();
        file.set_len(MAX_HISTORY_FILE_BYTES + 1).unwrap();

        let Err(error) = read_history_snapshot(&history, false, 10) else {
            panic!("an oversized file must not be accepted as Block history");
        };
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn history_load_rejects_an_oversized_frame() {
        let dir = TestDir::new("oversized-frame");
        let history = dir.path().join("history.bin");
        fs::write(
            &history,
            ((MAX_ENCODED_RECORD_BYTES + 1) as u32).to_le_bytes(),
        )
        .unwrap();

        let error = match read_history_snapshot(&history, false, 10) {
            Ok(_) => panic!("oversized frame was accepted"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn save_budget_keeps_newest_complete_frames_in_original_order() {
        let blocks = vec![
            sample_block(1, "oldest"),
            sample_block(2, "middle"),
            sample_block(3, "newest"),
        ];
        let all = encode_history_frames_bounded(&blocks, false, usize::MAX, usize::MAX, usize::MAX)
            .unwrap();
        let newest_two_budget = 8 + all[1].len() + all[2].len();
        let kept = encode_history_frames_bounded(
            &blocks,
            false,
            usize::MAX,
            usize::MAX,
            newest_two_budget,
        )
        .unwrap();
        let commands = kept
            .iter()
            .map(|record| decode_block_record(record, false).unwrap().0.cmd)
            .collect::<Vec<_>>();
        assert_eq!(commands, ["middle", "newest"]);
    }

    #[test]
    fn memory_and_disk_spools_publish_the_same_complete_suffix_under_either_limit() {
        let dir = TestDir::new("spool-suffix");
        let directory = fs::File::open(dir.path()).unwrap();
        let target = dir.path().join("history.bin");
        let mut blocks = [
            sample_block(1, "old"),
            sample_block(2, "middle"),
            sample_block(3, "new"),
        ];
        // Only the raw representation exceeds the in-memory staging limit.
        blocks[1].output = "x".repeat(super::HISTORY_SPOOL_BUFFER_BYTES + 1);

        for compress in [false, true] {
            let frames = encode_history_frames_bounded(
                &blocks,
                compress,
                usize::MAX,
                usize::MAX,
                usize::MAX,
            )
            .unwrap();
            let mut expected = Vec::new();
            let mut decoded = 0;
            for frame in &frames[1..] {
                expected.extend_from_slice(&(frame.len() as u32).to_le_bytes());
                expected.extend_from_slice(frame);
                decoded += decode_block_record(frame, compress).unwrap().1 as u64;
            }
            // Include the frame written before the spill, then trim that
            // same frame independently with each budget.
            let mut all = (frames[0].len() as u32).to_le_bytes().to_vec();
            all.extend_from_slice(&frames[0]);
            all.extend_from_slice(&expected);
            for (encoded_limit, decoded_limit, retained) in [
                (u64::MAX, u64::MAX, &all),
                (expected.len() as u64, u64::MAX, &expected),
                (u64::MAX, decoded, &expected),
            ] {
                let mut spool = super::HistorySpool::new();
                for block in &blocks {
                    spool
                        .push_block(&directory, &target, block, compress)
                        .unwrap();
                }
                assert_eq!(
                    matches!(spool.storage, super::SpoolStorage::Memory(_)),
                    compress
                );
                atomic_write(&target, |file| {
                    spool.write_suffix(file, encoded_limit, decoded_limit)
                })
                .unwrap();
                assert_eq!(&fs::read(&target).unwrap(), retained);
            }
        }
    }

    #[test]
    fn a_truncated_spool_cannot_replace_the_last_good_history() {
        let dir = TestDir::new("short-spool");
        let directory = fs::File::open(dir.path()).unwrap();
        let path = dir.path().join("history.bin");
        fs::write(&path, "last good").unwrap();
        let mut spool = super::HistorySpool::new();
        let mut block = sample_block(1, "large");
        block.output = "x".repeat(super::HISTORY_SPOOL_BUFFER_BYTES);
        spool.push_block(&directory, &path, &block, false).unwrap();
        let super::SpoolStorage::Disk(writer) = &mut spool.storage else {
            panic!("large raw record did not spill");
        };
        writer.flush().unwrap();
        writer.get_ref().set_len(spool.bytes - 1).unwrap();
        let error =
            atomic_write(&path, |file| spool.write_suffix(file, u64::MAX, u64::MAX)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(fs::read(&path).unwrap(), b"last good");
    }

    #[test]
    fn save_refuses_a_field_the_next_reader_would_reject() {
        let dir = TestDir::new("unreadable-field");
        let path = dir.path().join("history.bin");
        let revision =
            write_history_snapshot(&path, &[sample_block(1, "good")], false, None).unwrap();
        let previous = fs::read(&path).unwrap();
        let mut invalid = sample_block(2, "too long");
        invalid.cmd = "x".repeat(MAX_HISTORY_COMMAND_BYTES + 1);
        for compress in [false, true] {
            let error = write_history_snapshot(
                &path,
                std::slice::from_ref(&invalid),
                compress,
                Some(revision),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(fs::read(&path).unwrap(), previous);
        }
        write_history_snapshot(&path, &[sample_block(3, "retry")], true, Some(revision)).unwrap();
    }

    #[test]
    fn runtime_block_history_requires_a_normalized_absolute_path() {
        assert_eq!(
            absolute_history_path("/tmp/forge-block-history.bin").unwrap(),
            PathBuf::from("/tmp/forge-block-history.bin")
        );
        assert!(absolute_history_path("forge-block-history.bin").is_err());
        assert!(absolute_history_path("~/forge-block-history.bin").is_err());
    }

    #[test]
    fn atomic_write_creates_parent_directories_and_replaces_file() {
        let dir = TestDir::new("replace");
        let target = dir.path().join("nested/deeper/history.bin");

        atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"first")
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(target.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"second")
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
    }

    #[test]
    fn atomic_write_rejects_a_symlink_parent() {
        let dir = TestDir::new("no-follow-parent");
        let real_parent = dir.path().join("real");
        let linked_parent = dir.path().join("linked");
        fs::create_dir(&real_parent).unwrap();
        symlink(&real_parent, &linked_parent).unwrap();

        let target = linked_parent.join("history.bin");
        let error = atomic_write(&target, |file| file.write_all(b"payload")).unwrap_err();
        assert!(matches!(
            error.raw_os_error(),
            Some(code) if code == nix::libc::ELOOP || code == nix::libc::ENOTDIR
        ));
        assert!(!real_parent.join("history.bin").exists());
    }

    #[test]
    fn failed_atomic_write_preserves_previous_file_and_cleans_temp() {
        let dir = TestDir::new("failure");
        let target = dir.path().join("history.bin");
        fs::write(&target, b"last-good").unwrap();

        let err = atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated encoder failure"))
        })
        .unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read(&target).unwrap(), b"last-good");
        let entries = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, vec![target.file_name().unwrap()]);
    }

    #[test]
    fn per_session_paths_are_distinct_per_tab_and_filename_safe() {
        // Regression: every tab used to save to the configured path verbatim,
        // so concurrent tabs overwrote each other's history on close.
        let base = Path::new("/state/forge/blocks.bin");
        let first = per_session_history_path(base, "747026-1784511309421544366");
        let second = per_session_history_path(base, "747026-1784511391784501255");
        assert_ne!(first, second);
        assert_eq!(
            first,
            PathBuf::from("/state/forge/blocks-747026-1784511309421544366.bin")
        );

        assert_eq!(
            per_session_history_path(Path::new("/state/history"), "sid-1"),
            PathBuf::from("/state/history-sid-1")
        );
        // Ids round-trip through the user-editable window snapshot.
        assert_eq!(
            per_session_history_path(base, "../../etc/passwd"),
            PathBuf::from("/state/forge/blocks-..~2F..~2Fetc~2Fpasswd.bin")
        );
    }

    #[test]
    fn session_filename_encoding_avoids_replacement_collisions_and_name_amplification() {
        let base = Path::new("/state/forge/blocks.bin");
        assert_ne!(
            per_session_history_path(base, "a/b"),
            per_session_history_path(base, "a?b")
        );

        let path = per_session_history_path(base, &"恶意/".repeat(100_000));
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            name.len() <= 255,
            "bounded component exceeded NAME_MAX: {name}"
        );
        assert!(name.starts_with("blocks-~H"));
        assert!(name.ends_with(".bin"));
    }

    #[test]
    fn block_session_paths_do_not_alias_the_unified_namespace() {
        let base = Path::new("/state/forge/blocks.bin");
        assert_ne!(block_history_path(base, "zones"), legacy_zone_path(base));
        assert_ne!(
            block_history_path(base, "zones-42"),
            per_session_history_path(&legacy_zone_path(base), "42"),
        );
        assert_ne!(
            block_history_path(base, "~7Azones-42"),
            block_history_path(base, "zones-42"),
        );
        assert_eq!(
            block_history_path(base, "42"),
            per_session_history_path(base, "42"),
        );
    }

    /// The failure bar's Retry has to do different things for different
    /// fail-closed states. A save refusing because the load failed is the
    /// refusal working as designed — saving again just refuses again — so that
    /// pane reloads instead. Everything else is a save worth re-attempting.
    #[test]
    fn retrying_a_stuck_pane_reloads_only_when_the_load_is_what_failed() {
        assert_eq!(
            history_retry_action(&HistoryLoadOutcome::Failed {
                kind: io::ErrorKind::InvalidData,
                message: Arc::from("history frame is corrupt"),
            }),
            HistoryRetryAction::ReloadFirst
        );
        for (label, resumable) in [
            ("idle", HistoryLoadOutcome::Idle),
            ("pending", HistoryLoadOutcome::Pending),
            (
                "loaded",
                HistoryLoadOutcome::Loaded(Arc::new(LoadedHistory {
                    blocks: Arc::new(Vec::new()),
                    total_loaded: 0,
                    target_revision: None,

                    retained_estimated_bytes: 0,
                    _reservation: None,
                })),
            ),
        ] {
            assert_eq!(
                history_retry_action(&resumable),
                HistoryRetryAction::SaveAgain,
                "{label}"
            );
        }
    }

    /// ReloadFirst must latch a post-load labeled save (anvil revalidate→save
    /// parity). The sticky tooltip says "Reload and save…"; stopping after
    /// `start_history_load` alone would hide the bar while live blocks stay
    /// unsaved. Sync load-queue Failed clears the latch and returns Err.
    #[test]
    fn reload_first_chains_labeled_save_after_reload() {
        let source = include_str!("history.rs");
        let retry = source
            .split(
                "pub(crate) fn retry_history_persistence(self: &Rc<Self>) -> std::io::Result<()> {",
            )
            .nth(1)
            .expect("retry_history_persistence")
            .split("\n    /// Snapshot block history on the GTK thread")
            .next()
            .expect("retry closes before save_history docs");
        assert!(
            retry.contains("HistoryRetryAction::ReloadFirst")
                && retry.contains("retry_save_after_history_load.set(true)")
                && retry.contains("start_history_load()")
                && retry.contains("HistoryLoadOutcome::Failed")
                && retry.contains("retry_save_after_history_load.set(false)"),
            "ReloadFirst must latch a post-load save and surface sync Failed"
        );
        assert!(
            source.contains("fn finish_reload_first_labeled_save")
                && source.contains("finish_reload_first_labeled_save()")
                && source.contains("retry_save_after_history_load.take()"),
            "Loaded / early sync restore must enqueue labeled save via the latch"
        );
        let loaded_arm = source
            .split("HistoryLoadOutcome::Loaded(loaded) => {")
            .nth(1)
            .expect("Loaded notification arm")
            .split("HistoryLoadOutcome::Failed")
            .next()
            .expect("Loaded arm ends before Failed");
        assert!(
            loaded_arm.contains("finish_reload_first_labeled_save()"),
            "async Loaded must chain the labeled save"
        );
    }

    #[test]
    fn prune_removes_only_stale_matching_session_siblings() {
        let dir = TestDir::new("prune");
        let base = dir.path().join("blocks.bin");
        let keep = per_session_history_path(&base, "sid-live");
        let stale = per_session_history_path(&base, "sid-stale");
        let other_ext = dir.path().join("blocks-sid.log");
        let unrelated = dir.path().join("notes.bin");
        for path in [&keep, &stale, &other_ext, &unrelated] {
            fs::write(path, b"x").unwrap();
        }
        fs::write(&base, b"shared").unwrap();

        // Zero max-age marks every candidate stale, which exercises selection
        // without manipulating file mtimes.
        prune_stale_session_histories(&base, &keep, std::time::Duration::ZERO);

        assert!(keep.exists(), "the just-written file must survive");
        assert!(!stale.exists(), "stale session sibling should be removed");
        assert!(other_ext.exists(), "different extension is not a candidate");
        assert!(unrelated.exists(), "non-matching stem is not a candidate");
        assert!(base.exists(), "the shared base file is not prune's concern");

        // A realistic age leaves freshly-written files alone.
        fs::write(&stale, b"x").unwrap();
        prune_stale_session_histories(&base, &keep, super::STALE_SESSION_HISTORY_MAX_AGE);
        assert!(stale.exists());
    }

    #[test]
    fn saving_one_session_never_prunes_an_old_sibling() {
        let dir = TestDir::new("no-runtime-sibling-prune");
        let base = dir.path().join("blocks.bin");
        let session_a = per_session_history_path(&base, "sid-a");
        let session_b = per_session_history_path(&base, "sid-b");
        write_history_snapshot(
            &session_b,
            &[sample_block(1, "session-b")],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();
        let old = SystemTime::now()
            .checked_sub(Duration::from_secs(31 * 24 * 3600))
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&session_b)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();

        write_history_snapshot(
            &session_a,
            &[sample_block(2, "session-a")],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let restored =
            read_history_records(&session_b, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(restored.blocks.len(), 1);
        assert_eq!(restored.blocks[0].cmd, "session-b");
    }

    #[test]
    fn compressed_record_decode_enforces_output_limit() {
        let compressed = zstd::encode_all(&b"0123456789abcdef"[..], 1).unwrap();

        let error = decode_zstd_bounded(&compressed, 8).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn compressed_record_decode_rejects_an_oversized_window() {
        let mut encoder = zstd::Encoder::new(Vec::new(), 1).unwrap();
        encoder.window_log(25).unwrap();
        encoder.include_contentsize(false).unwrap();
        encoder.write_all(b"small payload").unwrap();
        let compressed = encoder.finish().unwrap();

        assert!(
            decode_zstd_bounded(&compressed, 1024).is_err(),
            "a frame advertising a 32 MiB window must exceed the 16 MiB decoder cap"
        );
    }

    #[test]
    fn truncated_frame_header_and_payload_are_corruption_not_clean_eof() {
        let dir = TestDir::new("truncated-frames");
        let history = dir.path().join("history.bin");

        fs::write(&history, [1_u8, 2]).unwrap();
        let error = match read_history_snapshot(&history, false, 10) {
            Ok(_) => panic!("partial header was accepted"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let mut partial_payload = 8_u32.to_le_bytes().to_vec();
        partial_payload.extend_from_slice(b"tiny");
        fs::write(&history, partial_payload).unwrap();
        let error = match read_history_snapshot(&history, false, 10) {
            Ok(_) => panic!("partial payload was accepted"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn strict_save_preserves_an_undecodable_last_good_file() {
        let dir = TestDir::new("preserve-corrupt");
        let history = dir.path().join("history.bin");
        let original = b"not-a-complete-frame";
        fs::write(&history, original).unwrap();

        let error =
            write_history_snapshot(&history, &[sample_block(1, "new")], false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(&history).unwrap(), original);

        let clear_error = write_history_snapshot_with_intent_parts(
            &history,
            &[],
            &[],
            false,
            HistoryWriteIntent::ExplicitReplace,
        )
        .unwrap_err();
        assert_eq!(clear_error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&history).unwrap(), original);
    }

    #[test]
    fn stale_saves_fail_closed_without_resurrecting_cleared_history() {
        let dir = TestDir::new("stale-fail-closed");
        let history = dir.path().join("history.bin");
        let baseline = sample_block(1, "baseline");
        let initial = write_history_snapshot(
            &history,
            std::slice::from_ref(&baseline),
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let first = vec![baseline.clone(), sample_block(2, "first-writer")];
        let first_outcome = write_history_snapshot(&history, &first, false, Some(initial)).unwrap();
        // This pane still believes the initial revision is current. Refusing
        // the whole write is the only safe choice without a persisted common
        // Clear generation: a union could revive explicitly removed records.
        let second = vec![
            BlockData { id: 99, ..baseline },
            sample_block(3, "stale-writer"),
        ];
        let stale = write_history_snapshot(&history, &second, false, Some(initial)).unwrap_err();
        assert_eq!(stale.kind(), io::ErrorKind::WouldBlock);

        let loaded =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(
            loaded
                .blocks
                .iter()
                .map(|block| block.cmd.as_str())
                .collect::<Vec<_>>(),
            ["baseline", "first-writer"]
        );

        let cleared = write_history_snapshot_with_intent_parts(
            &history,
            &[],
            &[],
            false,
            HistoryWriteIntent::ExplicitReplace,
        )
        .unwrap();
        assert_eq!(fs::metadata(&history).unwrap().len(), 0);

        let stale_after_clear =
            write_history_snapshot(&history, &second, false, Some(first_outcome)).unwrap_err();
        assert_eq!(stale_after_clear.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::metadata(&history).unwrap().len(), 0);

        let new_after_clear = vec![sample_block(4, "new-after-clear")];
        write_history_snapshot(&history, &new_after_clear, false, Some(cleared)).unwrap();
        let stale_after_new =
            write_history_snapshot(&history, &second, false, Some(first_outcome)).unwrap_err();
        assert_eq!(stale_after_new.kind(), io::ErrorKind::WouldBlock);
        let reloaded =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(reloaded.blocks.len(), 1);
        assert_eq!(reloaded.blocks[0].cmd, "new-after-clear");
    }

    #[test]
    fn opening_saving_and_clearing_panes_preserves_the_shared_archive() {
        let dir = TestDir::new("shared-archive");
        let archive = dir.path().join("history.bin");
        let original = sample_block(1, "legacy");
        write_history_snapshot(&archive, &[original], true, Some(HistoryRevision::Missing))
            .unwrap();
        let bytes = fs::read(&archive).unwrap();

        let first = block_history_path(&archive, "first");
        let second = block_history_path(&archive, "second");
        for path in [&first, &second] {
            let loaded = read_history_snapshot(path, false, 10).unwrap();
            assert!(loaded.blocks.is_empty());
            assert_eq!(loaded.target_revision, Some(HistoryRevision::Missing));
            write_history_snapshot(
                path,
                &[sample_block(2, path.file_name().unwrap().to_str().unwrap())],
                false,
                loaded.target_revision,
            )
            .unwrap();
        }
        write_history_snapshot_with_intent_parts(
            &first,
            &[],
            &[],
            false,
            HistoryWriteIntent::ExplicitReplace,
        )
        .unwrap();
        assert!(read_history_snapshot(&first, false, 10)
            .unwrap()
            .blocks
            .is_empty());
        assert_eq!(
            read_history_snapshot(&second, false, 10).unwrap().blocks[0].cmd,
            "history-second.bin"
        );
        assert_eq!(fs::read(&archive).unwrap(), bytes);
        let loaded = read_history_snapshot_reserved(&archive, false, 10).unwrap();
        assert_eq!(loaded.blocks[0].cmd, "legacy");
    }

    #[test]
    fn authoritative_save_preserves_identical_event_multiplicity() {
        let dir = TestDir::new("duplicate-events");
        let history = dir.path().join("history.bin");
        let event = sample_block(7, "same");
        write_history_snapshot(
            &history,
            &[event.clone(), event],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let restored =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(restored.blocks.len(), 2);
        assert!(restored.blocks.iter().all(|block| block.cmd == "same"));
        assert!(restored.blocks.iter().all(|block| block.id == 7));
    }

    #[test]
    fn pre_apply_save_streams_loaded_prefix_before_live_snapshot() {
        let dir = TestDir::new("stream-prefix-live");
        let history = dir.path().join("history.bin");
        let prefix = vec![sample_block(1, "loaded-old"), sample_block(2, "loaded-new")];
        let live = vec![sample_block(3, "live")];
        write_history_snapshot_with_intent_parts(
            &history,
            &prefix,
            &live,
            false,
            HistoryWriteIntent::Revision(Some(HistoryRevision::Missing)),
        )
        .unwrap();

        let restored =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(
            restored
                .blocks
                .iter()
                .map(|block| block.cmd.as_str())
                .collect::<Vec<_>>(),
            ["loaded-old", "loaded-new", "live"]
        );
    }

    #[test]
    fn reserved_load_keeps_a_valid_large_newest_record_for_ui_retention() {
        let dir = TestDir::new("large-result-owner-cost");
        let history = dir.path().join("history.bin");
        let mut block = sample_block(8, "large-output");
        block.output = "x".repeat(super::MAX_HISTORY_OUTPUT_BYTES);
        let ui_cost = block.estimated_restored_retained_bytes();
        let owner_cost = estimated_loaded_block_owned_bytes(&block);
        assert!(
            ui_cost > owner_cost,
            "future bounded VTE/widget cost must stay separate from BlockData ownership"
        );
        assert!(ui_cost <= super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
        assert!(owner_cost < super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
        write_history_snapshot(
            &history,
            std::slice::from_ref(&block),
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let loaded = read_history_snapshot_reserved(&history, false, 200).unwrap();
        assert_eq!(loaded.blocks.len(), 1);
        assert_eq!(
            loaded.blocks[0].output.len(),
            super::MAX_HISTORY_OUTPUT_BYTES
        );
        assert!(loaded.retained_estimated_bytes <= super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
    }

    #[test]
    fn explicit_clear_replaces_history_after_a_low_budget_load() {
        let dir = TestDir::new("pressure-explicit-clear");
        let history = dir.path().join("history.bin");
        let old = vec![sample_block(1, "oldest"), sample_block(2, "newest")];
        write_history_snapshot(&history, &old, false, Some(HistoryRevision::Missing)).unwrap();

        let loaded = read_history_snapshot_with_retained_budget(&history, false, 200, 0).unwrap();
        assert!(loaded.blocks.is_empty());
        assert_eq!(loaded.target_revision, None);

        write_history_snapshot_with_intent_parts(
            &history,
            &[],
            &[],
            false,
            HistoryWriteIntent::ExplicitReplace,
        )
        .unwrap();
        let reloaded =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert!(reloaded.blocks.is_empty());
    }

    #[test]
    fn failed_pending_load_cannot_erase_explicit_clear_intent() {
        let dir = TestDir::new("failed-load-explicit-clear");
        let history = dir.path().join("history.bin");
        write_history_snapshot(
            &history,
            &[sample_block(1, "old")],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let shared = HistoryLoadShared::default();
        shared.begin();
        shared.discard_for_explicit_clear();
        let epoch = shared.pending_explicit_replace_epoch().unwrap();
        let failed: io::Result<Arc<LoadedHistory>> = Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "decoder permit unavailable",
        ));
        shared.complete(&failed);
        assert_eq!(shared.pending_explicit_replace_epoch(), Some(epoch));

        write_history_snapshot_with_intent_parts(
            &history,
            &[],
            &[],
            false,
            HistoryWriteIntent::ExplicitReplace,
        )
        .unwrap();
        shared.mark_explicit_replace_persisted(epoch);
        assert_eq!(shared.pending_explicit_replace_epoch(), None);
        let reloaded =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert!(reloaded.blocks.is_empty());
    }

    #[test]
    fn lock_entry_symlink_hardlink_and_fifo_never_touch_their_victim() {
        for kind in ["symlink", "hardlink", "fifo"] {
            let dir = TestDir::new(kind);
            let history = dir.path().join("history.bin");
            let lock = dir.path().join(lock_file_name(&history).unwrap());
            let victim = dir.path().join("victim");
            fs::write(&victim, b"unchanged").unwrap();
            fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
            match kind {
                "symlink" => symlink(&victim, &lock).unwrap(),
                "hardlink" => fs::hard_link(&victim, &lock).unwrap(),
                "fifo" => {
                    let fifo = CString::new(lock.as_os_str().as_bytes()).unwrap();
                    // SAFETY: fifo is a live NUL-terminated path.
                    assert_eq!(unsafe { nix::libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
                }
                _ => unreachable!(),
            }

            assert!(write_history_snapshot(
                &history,
                &[sample_block(1, "new")],
                false,
                Some(HistoryRevision::Missing),
            )
            .is_err());
            assert_eq!(fs::read(&victim).unwrap(), b"unchanged");
            assert_eq!(
                fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
    }

    #[test]
    fn directory_lock_survives_lock_filename_replacement() {
        let dir = TestDir::new("lock-replacement");
        let history = dir.path().join("history.bin");
        let first = HistoryFileLock::acquire(&history).unwrap();
        let lock = dir.path().join(lock_file_name(&history).unwrap());
        let moved = dir.path().join("old-lock");
        fs::rename(&lock, &moved).unwrap();
        fs::write(&lock, []).unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();

        let error = match HistoryFileLock::acquire_with_timeout(&history, Duration::from_millis(30))
        {
            Ok(_) => panic!("replacement lock bypassed the held directory lock"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        drop(first);
        HistoryFileLock::acquire_with_timeout(&history, Duration::from_millis(30)).unwrap();
    }

    #[test]
    fn held_history_directory_prevents_parent_namespace_redirection() {
        let root = TestDir::new("parent-swap");
        let live = root.path().join("live");
        let displaced = root.path().join("displaced");
        fs::create_dir(&live).unwrap();
        fs::set_permissions(&live, fs::Permissions::from_mode(0o700)).unwrap();
        let history = live.join("history.bin");
        let lock = HistoryFileLock::acquire(&history).unwrap();

        fs::rename(&live, &displaced).unwrap();
        fs::create_dir(&live).unwrap();
        fs::set_permissions(&live, fs::Permissions::from_mode(0o700)).unwrap();
        super::atomic_write_in_directory(&lock.directory, &history, |file| {
            file.write_all(b"payload")
        })
        .unwrap();

        assert_eq!(fs::read(displaced.join("history.bin")).unwrap(), b"payload");
        assert!(!live.join("history.bin").exists());
    }

    #[test]
    fn history_write_rejects_a_world_writable_parent_namespace() {
        let dir = TestDir::new("unsafe-parent");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let history = dir.path().join("history.bin");
        let error = atomic_write(&history, |file| file.write_all(b"payload")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!history.exists());
    }
    #[test]
    fn synchronous_zone_failure_outlives_the_saving_pane() {
        // Isolate the process-global queue from other parallel tests. The
        // child runs only this test, without GTK or a terminal process.
        const ENV: &str = "FORGE_TEST_ZONE_DIAGNOSTIC_CHILD";
        if std::env::var_os(ENV).is_none() {
            let name = concat!(
                module_path!(),
                "::synchronous_zone_failure_outlives_the_saving_pane"
            );
            let test_name = name.split_once("::").unwrap().1;
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test_name, "--nocapture"])
                .env(ENV, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let directory = TestDir::new("zone-diagnostic");
        let path = directory.path().join("zones.json");
        super::atomic_write(&path, |file| {
            file.write_all(br#"{"version":1,"zones":[{"cmd":"saved command"}]}"#)
        })
        .unwrap();
        let mut first = super::zone_history::SessionPersistence::default();
        let mut stale = super::zone_history::SessionPersistence::default();
        let zones = first.restore(&path).unwrap();
        stale.restore(&path).unwrap();
        first.save(&path, zones).unwrap();
        let saved = fs::read(&path).unwrap();
        let wait = || {
            let (tx, rx) = std::sync::mpsc::channel();
            crate::persistence::enqueue(
                crate::persistence::PersistenceKey::unique_for_path(
                    "zone-diagnostic-barrier",
                    &path,
                ),
                "zone diagnostic barrier",
                move || {
                    tx.send(()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        };
        super::report_zone_history_save_result(&path, Ok(())).unwrap();
        wait();
        assert!(crate::persistence::drain_failures().is_empty());
        let result = super::report_zone_history_save_result(&path, stale.save(&path, Vec::new()));
        assert_eq!(
            result.as_ref().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(result);
        drop(stale);
        drop(first); // The diagnostic must outlive the pane's persistence state.
        wait();
        let failures = crate::persistence::drain_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].operation,
            super::BLOCK_HISTORY_PERSIST_OPERATION
        );
        assert!(failures[0].error.contains("new history is not being saved"));
        assert_eq!(
            fs::read(&path).unwrap(),
            saved,
            "reporting never rewrites the snapshot"
        );
        // A successful new pane never queued a diagnostic to reset the
        // worker's failed-target cache. Its later conflict must still report.
        let _ = super::report_zone_history_save_result(
            &path,
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "a later pane also could not save",
            )),
        );
        wait();
        let later = crate::persistence::drain_failures();
        assert_eq!(later.len(), 1);
        assert!(later[0].error.contains("later pane"));
    }

    #[test]
    fn synchronous_zone_save_routes_even_when_close_discards_the_result() {
        let source = include_str!("history.rs");
        let save = source
            .split("fn save_zone_history(&self)")
            .nth(1)
            .unwrap()
            .split("/// Replay this pane")
            .next()
            .unwrap();
        assert!(save.contains("report_zone_history_save_result(&path, result)"));
        let view = include_str!("mod.rs");
        let drop = view
            .split("impl Drop for TermView")
            .nth(1)
            .unwrap()
            .split("/// Reader-pipeline")
            .next()
            .unwrap();
        assert!(drop.contains("self.save_history()"));
        let panes = include_str!("../ui/panes.rs");
        let tabs = include_str!("../ui/tabs.rs");
        assert!(panes.contains("let _ = view.save_history();"));
        assert!(tabs.contains("let _ = term_view.save_history();"));
        let main = include_str!("../main.rs");
        assert!(main.contains("crate::persistence::drain_failures()"));
        assert!(main.contains("ui.show_block_history_failure(&failure.error)"));
    }
}
