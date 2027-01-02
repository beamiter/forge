use gtk4::prelude::*;
use gtk4::{Label, Notebook, Paned};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::num::NonZeroU32;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;
#[cfg(any(test, forge_legacy_renderer))]
use vte4::TerminalExt;

use crate::persistence::{self, PersistenceKey};
use crate::process::deserialize_restorable_argv_bounded;
use jterm_core::snapshot_file;

#[cfg(any(test, forge_legacy_renderer))]
use crate::terminal::{find_first_terminal, terminal_working_directory};
#[cfg(any(test, forge_legacy_renderer))]
use crate::terminal::{terminal_child_lifecycle, terminal_child_pid, TERMINAL_ESCALATION};
use crate::ui::{PaneLeaf, PaneNode};

const MAX_READY_WINDOW_STATES: usize = 32;
/// Quarantined corrupt snapshots kept for manual recovery. Without a bound the
/// windows/ prune predicate would never match `*.corrupt-*` names and a
/// snapshot that corrupts on every launch would grow the directory forever —
/// trading the old data loss for unbounded disk use.
const MAX_QUARANTINED_SNAPSHOTS: usize = 8;
const MAX_WORKSPACE_STATE_BYTES: usize = 20 * 1024 * 1024;
const MAX_AI_METADATA_RESERVE_BYTES: usize = 64 * 1024;
const MAX_WINDOW_STATE_BYTES: usize = MAX_WORKSPACE_STATE_BYTES + MAX_AI_METADATA_RESERVE_BYTES;
const READY_STATE_EXTENSION: &str = "state";
const ACTIVE_STATE_EXTENSION: &str = "active";
const AI_CONVERSATION_PREFIX: &str = "ai_conversation=";
const MAX_AI_CONVERSATION_LINE_BYTES: usize = crate::ai::MAX_CONVERSATION_SNAPSHOT_JSON_BYTES * 2;
// The preservation worker can simultaneously own the bounded input state,
// cloned non-AI lines, and replacement payload. AI compaction additionally
// keeps the captured/working/original/emptied/candidate snapshots plus JSON,
// escaped, and final line encodings. Reserve those worst-case owners rather
// than admitting this multi-MiB job through the legacy zero-weight API.
const PRESERVED_WORKSPACE_BUFFER_OWNERS: usize = 3;
const PRESERVED_AI_JSON_EQUIVALENT_OWNERS: usize = 10;
const MAX_RESTORED_TABS: usize = 32;
const MAX_RESTORED_PANES_PER_TAB: usize = 16;
const MAX_RESTORED_PANES_TOTAL: usize = 64;
const MAX_RESTORED_TAB_NAME_BYTES: usize = 4 * 1024;
const MAX_RESTORED_CWD_BYTES: usize = 4 * 1024;
/// A private state directory normally contains only the retained snapshots.
/// Bound even corrupted/same-user namespaces so startup and shutdown cannot
/// allocate or stat an attacker-controlled number of entries.
const MAX_SCANNED_STATE_DIRECTORY_ENTRIES: usize = 4_096;

#[derive(Debug)]
struct WindowStatePaths {
    directory: PathBuf,
    active: PathBuf,
    ready: PathBuf,
}

static WINDOW_STATE_PATHS: OnceLock<Option<WindowStatePaths>> = OnceLock::new();
static WINDOW_STATE_FINALIZED: AtomicBool = AtomicBool::new(false);
// WINDOW_STATE_PATHS is immutable for this process. A failed recovery move
// must not let any later save (including one already queued) replace that path.
static WINDOW_STATE_WRITABLE: AtomicBool = AtomicBool::new(true);

fn ensure_window_state_writable() -> io::Result<()> {
    let paths = window_state_paths()?;
    if WINDOW_STATE_WRITABLE.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Window session is not being saved because {} could not be preserved for recovery. Keep this file, resolve the storage problem, and reopen the window.", paths.active.display()),
        ))
    }
}
static WINDOW_STATE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
struct AiConversationState {
    generation: u64,
    snapshot: Option<crate::ai::ConversationSnapshot>,
}

static AI_CONVERSATION_SNAPSHOT: OnceLock<Mutex<AiConversationState>> = OnceLock::new();

fn ai_conversation_slot() -> &'static Mutex<AiConversationState> {
    AI_CONVERSATION_SNAPSHOT.get_or_init(|| {
        Mutex::new(AiConversationState {
            generation: 0,
            snapshot: None,
        })
    })
}

/// Return the complete, bounded AI conversation associated with this process's
/// active window snapshot.
pub(crate) fn get_ai_conversation_snapshot() -> Option<crate::ai::ConversationSnapshot> {
    ai_conversation_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .snapshot
        .clone()
}

/// Replace the AI conversation that the next window-state save will embed.
/// Passing `None` durably removes the entire chat library from the snapshot.
pub(crate) fn set_ai_conversation_snapshot(snapshot: Option<crate::ai::ConversationSnapshot>) {
    let mut state = ai_conversation_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.generation = state.generation.wrapping_add(1);
    state.snapshot = snapshot;
}

fn versioned_ai_conversation_snapshot() -> (u64, Option<crate::ai::ConversationSnapshot>) {
    let state = ai_conversation_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (state.generation, state.snapshot.clone())
}

/// A slow older write must never replace newer in-memory chat state. Apply the
/// compacted form only while the UI generation captured by that write is still
/// current; a later autosave owns any subsequent durable update.
fn commit_ai_conversation_snapshot(
    generation: u64,
    snapshot: Option<crate::ai::ConversationSnapshot>,
) {
    let mut state = ai_conversation_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation == generation {
        state.snapshot = snapshot;
    }
}

fn ensure_private_directory(path: &Path) -> io::Result<File> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    builder.create(path)?;

    let directory = open_owned_window_directory(path)?;
    if directory.metadata()?.permissions().mode() & 0o077 != 0 {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(directory)
}

// Listing saved windows must never create the directory or change permissions.
fn open_owned_window_directory(path: &Path) -> io::Result<File> {
    // Keep the descriptor across validation and chmod. A path-based chmod
    // would follow a final symlink if the directory entry were substituted
    // between the metadata check and the permission change.
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "window-state parent is not a directory",
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "window-state parent is not owned by the current user",
        ));
    }
    Ok(directory)
}

fn make_file_private(path: &Path) -> io::Result<()> {
    let file = open_private_regular_file(path)?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Open a private persistence file without following a final symlink or ever
/// blocking on a FIFO, then validate the opened inode rather than the path.
fn open_private_regular_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "window snapshot path is not a regular file",
        ));
    }
    if metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "window snapshot must have exactly one hard link",
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "window snapshot is not owned by the current user",
        ));
    }
    Ok(file)
}

/// Durably replace a private state file without ever truncating the last good
/// snapshot. The shared implementation writes a synced sibling temporary (so the
/// rename cannot cross filesystems), keeps the file `0600`, and syncs the
/// directory entry. This app owns its `windows/` parent, so it explicitly
/// validates and tightens that directory before handing the payload off.
fn atomic_write_private_file(target: &Path, payload: &[u8]) -> io::Result<()> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = ensure_private_directory(parent)?;
    atomic_write_private_file_in_directory(&directory, target, payload)
}

fn atomic_write_private_file_in_directory(
    directory: &File,
    target: &Path,
    payload: &[u8],
) -> io::Result<()> {
    let target_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "window snapshot path has no file name",
        )
    })?;
    let target_name_c = CString::new(target_name.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "window snapshot name contains NUL",
        )
    })?;

    for _ in 0..128 {
        let sequence = WINDOW_STATE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut temp_name = OsString::from(".");
        temp_name.push(target_name);
        temp_name.push(format!(".tmp.{}.{sequence}", std::process::id()));
        let temp_name_c = CString::new(temp_name.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "window snapshot temporary name contains NUL",
            )
        })?;

        // Operate relative to the retained validated directory descriptor.
        // Swapping the parent pathname after validation cannot redirect the
        // create, rename, cleanup, or durability sync to another namespace.
        // SAFETY: both C strings are live and the directory descriptor remains
        // open through every *at operation.
        let fd = unsafe {
            nix::libc::openat(
                directory.as_raw_fd(),
                temp_name_c.as_ptr(),
                nix::libc::O_WRONLY
                    | nix::libc::O_CREAT
                    | nix::libc::O_EXCL
                    | nix::libc::O_NOFOLLOW
                    | nix::libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(error);
        }
        // SAFETY: openat returned a new owned descriptor.
        let mut file = unsafe { File::from_raw_fd(fd) };
        let write_result =
            std::io::Write::write_all(&mut file, payload).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = write_result {
            // SAFETY: arguments remain valid; unlinkat retains no pointer.
            unsafe {
                nix::libc::unlinkat(directory.as_raw_fd(), temp_name_c.as_ptr(), 0);
            }
            return Err(error);
        }
        // SAFETY: names are relative to the same retained directory inode.
        let renamed = unsafe {
            nix::libc::renameat(
                directory.as_raw_fd(),
                temp_name_c.as_ptr(),
                directory.as_raw_fd(),
                target_name_c.as_ptr(),
            )
        };
        if renamed != 0 {
            let error = io::Error::last_os_error();
            // SAFETY: see unlinkat above.
            unsafe {
                nix::libc::unlinkat(directory.as_raw_fd(), temp_name_c.as_ptr(), 0);
            }
            return Err(error);
        }
        directory.sync_all()?;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique window snapshot temporary file",
    ))
}

fn sync_parent_directory(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(parent)?;
    let metadata = directory.metadata()?;
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "window-state parent is not owned by the current user",
        ));
    }
    directory.sync_all()
}

fn rename_noreplace_between_directories(
    source_directory: &File,
    source: &Path,
    target_directory: &File,
    target: &Path,
) -> io::Result<()> {
    let source_name = source.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "snapshot source has no file name",
        )
    })?;
    let target_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "snapshot target has no file name",
        )
    })?;
    let source_name = CString::new(source_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "snapshot name contains NUL"))?;
    let target_name = CString::new(target_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "snapshot name contains NUL"))?;

    #[cfg(target_os = "linux")]
    {
        // SAFETY: both names are live and relative to the retained directory
        // descriptor; renameat2 retains no pointers.
        let result = unsafe {
            nix::libc::renameat2(
                source_directory.as_raw_fd(),
                source_name.as_ptr(),
                target_directory.as_raw_fd(),
                target_name.as_ptr(),
                nix::libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        // The GTK build currently targets Unix/Linux. Keep a conservative
        // fallback for other Unix builds: refuse an existing destination, then
        // perform the descriptor-relative rename.
        if target.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "snapshot destination already exists",
            ));
        }
        // SAFETY: see the Linux branch.
        let result = unsafe {
            nix::libc::renameat(
                source_directory.as_raw_fd(),
                source_name.as_ptr(),
                target_directory.as_raw_fd(),
                target_name.as_ptr(),
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

fn rename_noreplace_in_directory(directory: &File, source: &Path, target: &Path) -> io::Result<()> {
    rename_noreplace_between_directories(directory, source, directory, target)
}

fn window_state_directory() -> io::Result<PathBuf> {
    crate::config::config_home().map(|root| root.join("forge").join("windows"))
}

fn window_state_paths() -> io::Result<&'static WindowStatePaths> {
    resolve_window_state_paths(&WINDOW_STATE_PATHS, window_state_directory)
}

fn resolve_window_state_paths(
    slot: &OnceLock<Option<WindowStatePaths>>,
    resolve_directory: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<&WindowStatePaths> {
    slot.get_or_init(|| {
        let directory = resolve_directory().ok()?;
        let id = generate_window_state_id();
        Some(WindowStatePaths {
            active: directory.join(format!("window-{id}.{ACTIVE_STATE_EXTENSION}")),
            ready: directory.join(format!("window-{id}.{READY_STATE_EXTENSION}")),
            directory,
        })
    })
    .as_ref()
    .ok_or_else(crate::config::config_root_unavailable)
}

pub(crate) fn tabs_state_file_path() -> io::Result<PathBuf> {
    window_state_paths().map(|paths| paths.active.clone())
}

fn report_unavailable_window_storage() {
    let key = PersistenceKey::for_operation("window-state-unavailable");
    if let Err(error) = persistence::enqueue(key, "Save window session", || {
        Err(crate::config::config_root_unavailable())
    }) {
        log::error!("Could not report unavailable window session storage: {error}");
    }
}

/// Generate a unique session ID for jsh session persistence.
pub(crate) fn generate_session_id() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{}", std::process::id(), ts)
}

/// New window snapshots bind their owner PID to the kernel process start tick.
/// A PID alone can be recycled while an interrupted `.active` file remains on
/// disk; the extra token lets the next window distinguish that stale owner
/// without signalling any unrelated process. Falling back to the legacy shape
/// is deliberately conservative on systems where `/proc` is unreadable.
fn generate_window_state_id() -> String {
    let pid = std::process::id();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    match process_start_ticks_result(pid as i32) {
        Ok(start_ticks) => format!("{pid}-{start_ticks}-{timestamp}"),
        Err(_) => format!("{pid}-{timestamp}"),
    }
}

fn numeric_fields(value: &str, count: usize) -> bool {
    let mut fields = value.split('-');
    (0..count).all(|_| {
        fields.next().is_some_and(|field| {
            !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit())
        })
    }) && fields.next().is_none()
}

/// A window ID is the numeric part of a ready snapshot name, never a path.
/// CLI callers cannot select an active window or a recovery backup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SavedWindowId(String);

impl SavedWindowId {
    pub(crate) fn parse(id: &str) -> Option<Self> {
        (id.len() <= 255 - "window-.state".len()
            && (numeric_fields(id, 2) || numeric_fields(id, 3)))
        .then(|| Self(id.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn ready_path(&self, directory: &Path) -> PathBuf {
        directory.join(format!(
            "window-{}.{}",
            self.as_str(),
            READY_STATE_EXTENSION
        ))
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct SavedWindow {
    pub(crate) id: SavedWindowId,
    pub(crate) modified_unix_seconds: i64,
    pub(crate) size_bytes: u64,
}

// Accept both the original pid-wallclock and current pid-start_ticks-wallclock
// shapes. An extension alone is not enough to claim unrelated files.
fn is_window_snapshot(path: &Path, extension: &str) -> bool {
    path.extension().and_then(|value| value.to_str()) == Some(extension)
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix("window-"))
            .is_some_and(|id| numeric_fields(id, 2) || numeric_fields(id, 3))
}

/// Visit the usable entries even when another entry has disappeared. Restore
/// can still try them, but retention and doctor require a complete scan.
fn visit_window_snapshots(
    directory: &Path,
    limit: usize,
    accepts: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(PathBuf, fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // SAFETY: geteuid has no preconditions and only reads process state.
    let uid = unsafe { nix::libc::geteuid() };
    let mut result = Ok(());
    for (index, entry) in entries.enumerate() {
        if index >= limit {
            return Err(io::Error::other(format!(
                "window snapshot scan exceeded {limit} directory entries"
            )));
        }
        if let Err(error) = entry.and_then(|entry| {
            let path = entry.path();
            if !accepts(&path) {
                return Ok(());
            }
            // DirEntry::metadata never follows the final symlink. Match
            // open_private_regular_file before counting a retention slot.
            let metadata = entry.metadata()?;
            if metadata.is_file() && metadata.nlink() == 1 && metadata.uid() == uid {
                visit(path, metadata)?;
            }
            Ok(())
        }) {
            result = Err(error);
        }
    }
    result
}

fn snapshots_with_extension(directory: &Path, extension: &str) -> Vec<PathBuf> {
    let mut snapshots = Vec::new();
    if let Err(error) = visit_window_snapshots(
        directory,
        MAX_SCANNED_STATE_DIRECTORY_ENTRIES,
        |path| is_window_snapshot(path, extension),
        |path, metadata| {
            snapshots.push((metadata.modified()?, path));
            Ok(())
        },
    ) {
        log::warn!(
            "Incomplete window snapshot scan in {}: {error}",
            directory.display()
        );
    }
    // Sample each timestamp once. A concurrent autosave must never change
    // comparator results mid-sort or trigger O(n log n) filesystem calls.
    snapshots.sort_unstable_by(|left, right| right.cmp(left));
    snapshots.into_iter().map(|(_, path)| path).collect()
}

/// Return a complete inventory in the same order as automatic restore. Only
/// metadata is accessed, never saved commands, tab names, paths or chat data.
pub(crate) fn saved_windows() -> io::Result<Vec<SavedWindow>> {
    saved_windows_in(
        &window_state_directory()?,
        MAX_SCANNED_STATE_DIRECTORY_ENTRIES,
    )
}

fn saved_windows_in(directory: &Path, limit: usize) -> io::Result<Vec<SavedWindow>> {
    let _directory = match open_owned_window_directory(directory) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries = Vec::new();
    visit_window_snapshots(
        directory,
        limit,
        |path| is_window_snapshot(path, READY_STATE_EXTENSION),
        |path, metadata| {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.strip_prefix("window-"))
                .and_then(SavedWindowId::parse)
                .ok_or_else(|| io::Error::other("invalid saved window ID"))?;
            entries.push((
                metadata.modified()?,
                path,
                SavedWindow {
                    id,
                    modified_unix_seconds: metadata.mtime(),
                    size_bytes: metadata.len(),
                },
            ));
            Ok(())
        },
    )?;
    entries.sort_unstable_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    Ok(entries.into_iter().map(|(_, _, info)| info).collect())
}

fn ready_snapshots_in(directory: &Path) -> Vec<PathBuf> {
    snapshots_with_extension(directory, READY_STATE_EXTENSION)
}

fn snapshot_owner_pid(path: &Path) -> Option<i32> {
    path.file_stem()?
        .to_str()?
        .strip_prefix("window-")?
        .split('-')
        .next()?
        .parse()
        .ok()
}

fn snapshot_owner_start_ticks(path: &Path) -> Option<u64> {
    let mut fields = path
        .file_stem()?
        .to_str()?
        .strip_prefix("window-")?
        .split('-');
    fields.next()?.parse::<i32>().ok()?;
    let start_ticks = fields.next()?.parse().ok()?;
    // Legacy names are `pid-wallclock`; new names are
    // `pid-start_ticks-wallclock`. Extra fields are not trusted as a token.
    fields.next()?;
    fields.next().is_none().then_some(start_ticks)
}

fn parse_process_start_ticks(contents: &str) -> Option<u64> {
    // `/proc/<pid>/stat` field 2 is parenthesized `comm` and may itself contain
    // spaces or `)`, so index from its final closing paren. The remaining
    // sequence begins at field 3; starttime is field 22, hence index 19.
    let after_comm = contents.get(contents.rfind(')')? + 1..)?;
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

fn process_start_ticks_result(pid: i32) -> io::Result<u64> {
    if pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "process id must be positive",
        ));
    }
    let contents = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_process_start_ticks(&contents)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed proc stat"))
}

fn snapshot_owner_is_current(path: &Path) -> bool {
    let Some(pid) = snapshot_owner_pid(path) else {
        return false;
    };
    let Some(expected_start_ticks) = snapshot_owner_start_ticks(path) else {
        // Preserve the conservative behavior for every pre-token snapshot.
        return snapshot_owner_is_running(pid);
    };
    match process_start_ticks_result(pid) {
        Ok(actual_start_ticks) => actual_start_ticks == expected_start_ticks,
        Err(error) => !matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
        ),
    }
}

fn recover_stale_active_snapshots(directory: &Path) {
    let Ok(directory_file) = ensure_private_directory(directory) else {
        return;
    };
    for active in snapshots_with_extension(directory, ACTIVE_STATE_EXTENSION) {
        if snapshot_owner_is_current(&active) {
            continue;
        }
        if let Err(error) = open_private_regular_file(&active) {
            log::warn!(
                "Ignoring unsafe interrupted window snapshot {}: {error}",
                active.display()
            );
            continue;
        }
        let ready = active.with_extension(READY_STATE_EXTENSION);
        match rename_noreplace_in_directory(&directory_file, &active, &ready) {
            Ok(()) => {
                if let Err(error) = make_file_private(&ready) {
                    log::warn!(
                        "Failed to tighten snapshot permissions {}: {error}",
                        ready.display()
                    );
                }
                log::info!("Recovered interrupted window snapshot {}", ready.display());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!(
                "Failed to recover interrupted window snapshot {}: {error}",
                active.display()
            ),
        }
    }
}

fn claim_ready_snapshot_in(directory: &Path, active: &Path) -> Option<PathBuf> {
    let directory_file = ensure_private_directory(directory).ok()?;
    for candidate in ready_snapshots_in(directory) {
        if let Err(error) = open_private_regular_file(&candidate) {
            log::warn!(
                "Ignoring unsafe ready window snapshot {}: {error}",
                candidate.display()
            );
            continue;
        }
        match rename_noreplace_in_directory(&directory_file, &candidate, active) {
            Ok(()) => return Some(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => log::debug!(
                "Failed to claim window snapshot {}: {error}",
                candidate.display()
            ),
        }
    }
    None
}

/// Quarantine appends .corrupt-<millis>-<pid>-<attempt> to the original name.
fn is_quarantined_snapshot(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .and_then(|value| value.strip_prefix("corrupt-"))
        .is_some_and(|suffix| numeric_fields(suffix, 3))
}

fn snapshot_stamp(metadata: &fs::Metadata) -> (u64, u64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

fn prune_unchanged_snapshot(path: &Path, stamp: (u64, u64, i64, i64)) {
    // If another window claimed, replaced, relinked or edited this entry
    // since enumeration, leave it to the next retention pass.
    if !fs::symlink_metadata(path)
        .is_ok_and(|now| now.is_file() && now.nlink() == 1 && snapshot_stamp(&now) == stamp)
    {
        return;
    }
    if let Err(error) = fs::remove_file(path) {
        log::debug!(
            "Failed to prune old window snapshot {}: {error}",
            path.display()
        );
    }
}

fn prune_window_snapshots_in(
    directory: &Path,
    keep_ready: usize,
    keep_quarantined: usize,
    scan_limit: usize,
) {
    let mut ready = Vec::new();
    let mut quarantined = Vec::new();
    if let Err(error) = visit_window_snapshots(
        directory,
        scan_limit,
        |path| {
            is_window_snapshot(path, READY_STATE_EXTENSION)
                || (is_quarantined_snapshot(path)
                    && path.file_stem().is_some_and(|name| {
                        is_window_snapshot(Path::new(name), ACTIVE_STATE_EXTENSION)
                    }))
        },
        |path, metadata| {
            let group = if is_quarantined_snapshot(&path) {
                &mut quarantined
            } else {
                &mut ready
            };
            group.push((metadata.modified()?, path, snapshot_stamp(&metadata)));
            Ok(())
        },
    ) {
        log::warn!(
            "Skipping window snapshot retention after incomplete scan in {}: {error}",
            directory.display()
        );
        return;
    }

    for (mut group, keep) in [(ready, keep_ready), (quarantined, keep_quarantined)] {
        if group.len() <= keep {
            continue;
        }
        // Only the newest set matters. Partition once with the same
        // timestamp and path ordering used by the restore chooser.
        group.select_nth_unstable_by(keep, |left, right| right.cmp(left));
        for (_, path, stamp) in group.into_iter().skip(keep) {
            prune_unchanged_snapshot(&path, stamp);
        }
    }
}

fn prune_window_snapshots(directory: &Path) {
    prune_window_snapshots_in(
        directory,
        MAX_READY_WINDOW_STATES,
        MAX_QUARANTINED_SNAPSHOTS,
        MAX_SCANNED_STATE_DIRECTORY_ENTRIES,
    );
}

/// Move an unreadable snapshot aside so the fresh state the session is about to
/// save cannot overwrite it, and report where it went.
///
/// Ordering is the point: this window has already *claimed* the snapshot by
/// renaming a `window-*.state` onto its own `.active` name, so by the time a
/// parse fails the original file name is gone and the very first autosave (or
/// the unconditional save right after restore in `main.rs`) would destroy the
/// only copy. Quarantining before returning from the failed load is what keeps
/// the bytes recoverable.
fn quarantine_corrupt_snapshot(path: &Path) -> bool {
    match snapshot_file::quarantine_corrupt(path) {
        Ok(backup) => {
            log::warn!(
                "Preserved window snapshot {} for recovery as {}",
                path.display(),
                backup.display()
            );
            true
        }
        Err(error) => {
            log::warn!(
                "Failed to quarantine corrupt window snapshot {}: {error}",
                path.display()
            );
            false
        }
    }
}

/// Preserve a valid source whose UI restoration could not create every pane.
/// Use the same bounded recovery namespace as parse-time omissions. A prior
/// write prohibition must never be cleared by this later preservation attempt.
fn preserve_incomplete_snapshot(path: &Path, writable: &AtomicBool) -> bool {
    if !writable.swap(false, Ordering::AcqRel) {
        return false;
    }
    let preserved = match snapshot_file::quarantine_corrupt(path) {
        Ok(backup) => {
            log::warn!(
                "Partial window restore: preserved original snapshot {} as {}",
                path.display(),
                backup.display()
            );
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Parse-time preservation may already have moved it. This proves
            // only that no source remains to overwrite, not that a backup exists.
            log::debug!(
                "Partial window restore has no remaining source at {}",
                path.display()
            );
            true
        }
        Err(error) => {
            log::warn!(
                "Partial window restore: cannot preserve {}; session saving remains paused: {error}",
                path.display()
            );
            false
        }
    };
    writable.store(preserved, Ordering::Release);
    preserved
}

pub(crate) fn preserve_incomplete_tabs_restore() {
    match tabs_state_file_path() {
        Ok(path) => {
            preserve_incomplete_snapshot(&path, &WINDOW_STATE_WRITABLE);
        }
        Err(error) => {
            WINDOW_STATE_WRITABLE.store(false, Ordering::Release);
            log::warn!("Partial window restore cannot preserve its source: {error}");
            report_unavailable_window_storage();
        }
    }
}

fn prepare_active_tabs_state_path() -> io::Result<PathBuf> {
    let paths = window_state_paths()?;
    let directory_file = match ensure_private_directory(&paths.directory) {
        Ok(directory) => directory,
        Err(error) => {
            log::warn!(
                "Failed to create window-state directory {}: {error}",
                paths.directory.display()
            );
            return Ok(paths.active.clone());
        }
    };

    recover_stale_active_snapshots(&paths.directory);
    if paths.active.exists() {
        return Ok(paths.active.clone());
    }

    // Upgrade the old single-file format first. Atomic rename means concurrent
    // launches cannot restore the same legacy snapshot.
    // Derive legacy storage from this process's already-resolved root, so
    // a later environment change cannot select a different claim directory.
    let legacy = paths
        .directory
        .parent()
        .ok_or_else(crate::config::config_root_unavailable)?
        .join("tabs.state");
    if let Ok(legacy_file) = open_private_regular_file(&legacy) {
        let legacy_parent = legacy.parent().unwrap_or_else(|| Path::new("."));
        match ensure_private_directory(legacy_parent).and_then(|legacy_directory| {
            let expected = legacy_file.metadata()?;
            rename_noreplace_between_directories(
                &legacy_directory,
                &legacy,
                &directory_file,
                &paths.active,
            )?;
            let claimed = open_private_regular_file(&paths.active)?;
            let actual = claimed.metadata()?;
            if expected.dev() != actual.dev() || expected.ino() != actual.ino() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "legacy snapshot entry changed while it was being claimed",
                ));
            }
            legacy_directory.sync_all()?;
            directory_file.sync_all()
        }) {
            Ok(()) => {
                if let Err(error) = make_file_private(&paths.active) {
                    log::warn!(
                        "Failed to tighten legacy snapshot permissions {}: {error}",
                        paths.active.display()
                    );
                }
                log::info!("Claimed legacy tabs snapshot {}", legacy.display());
                return Ok(paths.active.clone());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!(
                "Failed to claim legacy tabs snapshot {}: {error}",
                legacy.display()
            ),
        }
    } else if fs::symlink_metadata(&legacy).is_ok() {
        log::warn!("Ignoring unsafe legacy tabs snapshot {}", legacy.display());
    }

    if let Some(claimed) = claim_ready_snapshot_in(&paths.directory, &paths.active) {
        if let Err(error) = make_file_private(&paths.active) {
            log::warn!(
                "Failed to tighten claimed snapshot permissions {}: {error}",
                paths.active.display()
            );
        }
        log::info!("Claimed window snapshot {}", claimed.display());
    }
    prune_window_snapshots(&paths.directory);
    Ok(paths.active.clone())
}

/// Report saved and currently active window snapshots without exposing paths.
pub(crate) fn session_snapshot_counts() -> io::Result<(usize, usize)> {
    session_snapshot_counts_in(
        &window_state_paths()?.directory,
        MAX_SCANNED_STATE_DIRECTORY_ENTRIES,
    )
}

fn session_snapshot_counts_in(directory: &Path, limit: usize) -> io::Result<(usize, usize)> {
    let mut ready = 0;
    let mut active = 0;
    visit_window_snapshots(
        directory,
        limit,
        |path| {
            is_window_snapshot(path, READY_STATE_EXTENSION)
                || is_window_snapshot(path, ACTIVE_STATE_EXTENSION)
        },
        |path, _| {
            if is_window_snapshot(&path, READY_STATE_EXTENSION) {
                ready += 1;
            } else {
                active += 1;
            }
            Ok(())
        },
    )?;
    Ok((ready, active))
}

/// Whether any pane in this tab's split tree hosts a native agent task
/// terminal (the codex CLI or a validation rerun). The walk mirrors
/// [`serialize_pane_layout`]: `Paned` nodes recurse, anything else is a leaf
/// whose `PaneLeaf` marker decides.
fn widget_hosts_task_terminal(widget: &gtk4::Widget) -> bool {
    if let Some(paned) = widget.downcast_ref::<Paned>() {
        return paned
            .start_child()
            .is_some_and(|child| widget_hosts_task_terminal(&child))
            || paned
                .end_child()
                .is_some_and(|child| widget_hosts_task_terminal(&child));
    }
    PaneLeaf::from_widget(widget).is_some_and(|leaf| {
        // Session managers and mirrors are local, single-use commands.
        #[cfg(all(forge_shared_terminal, target_os = "linux"))]
        if matches!(&leaf, PaneLeaf::Shared(view) if view.session_helper) {
            return true;
        }
        leaf.task_role().is_some()
    })
}

/// Select which tabs survive snapshot capture when some hold task terminals.
///
/// Task terminals (native agent / validation reruns) exist only at runtime:
/// their task metadata is never persisted, and a restored pane would be an
/// ordinary shell that happens to land inside the task worktree — an easy
/// footgun. The save side therefore drops every tab containing a task pane as
/// a whole, exactly like ember's `sessions_snapshot_for_persistence`, instead
/// of resurrecting it. Returns the kept tab indices in original order plus
/// the active index remapped into the kept list (falling back to the first
/// survivor, and to 0 when nothing survives, which restores as the explicit
/// empty tombstone).
pub(crate) fn pruned_snapshot_tabs(tab_is_task: &[bool], active: usize) -> (Vec<usize>, usize) {
    let kept: Vec<usize> = tab_is_task
        .iter()
        .enumerate()
        .filter_map(|(index, is_task)| (!*is_task).then_some(index))
        .collect();
    let remapped = kept.iter().position(|&index| index == active).unwrap_or(0);
    (kept, remapped)
}

// Keep the on-disk spelling separate from GTK's backend names. Unknown
// values preserve the rest of the pane and follow the current default.
mod saved_presentation {
    use crate::config::TerminalMode;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        mode: &Option<TerminalMode>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match mode {
            Some(TerminalMode::Vte) => serializer.serialize_str("shell"),
            Some(mode) => serializer.serialize_str(mode.as_str()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<TerminalMode>, D::Error> {
        let name = Option::<String>::deserialize(deserializer)?;
        Ok(name
            .as_deref()
            .filter(|s| s.len() <= 16)
            .and_then(TerminalMode::parse))
    }
}

/// Pane layout structure for serialization
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PaneLayout {
    Leaf {
        dir: String,
        sid: String,
        /// True when `dir` belongs to an ssh/docker namespace and must never be
        /// supplied as a local process working directory during restore.
        #[serde(default)]
        cwd_external: bool,
        /// Stable name of a managed remote profile. The mutable connection argv
        /// is deliberately omitted and rebuilt from current validated config.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_name: Option<String>,
        /// Explicit tab-title ownership. Older snapshots omit this and retain
        /// the historical inference behavior during restore.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_title: Option<bool>,
        /// Hide title details in tab chrome while retaining the real title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        private_title: Option<bool>,
        #[serde(
            default,
            with = "saved_presentation",
            skip_serializing_if = "Option::is_none"
        )]
        presentation: Option<crate::config::TerminalMode>,
        /// Restorable command argv to replay on restore (e.g. `["ssh", "host"]`).
        /// Keeping it structured prevents shell metacharacters inside one
        /// argument from becoming a different local command after a restart.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_restorable_argv_bounded"
        )]
        cmds: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pinned: Option<bool>,
    },
    Split {
        orientation: char, // 'h' or 'v'
        position: i32,
        start: Box<PaneLayout>,
        end: Box<PaneLayout>,
    },
}

/// Serialize a pane layout tree from a GTK widget
pub(crate) fn serialize_pane_layout(
    widget: &gtk4::Widget,
    session_ids: &HashMap<u32, String>,
) -> PaneLayout {
    let custom_title = crate::ui::tab_custom_title_cell(widget).map(|flag| flag.get());
    let private_title = crate::ui::tab_private_title_cell(widget).map(|flag| flag.get());
    serialize_pane_layout_with_tab_state(widget, session_ids, custom_title, private_title)
}

fn serialize_pane_layout_with_tab_state(
    widget: &gtk4::Widget,
    session_ids: &HashMap<u32, String>,
    custom_title: Option<bool>,
    private_title: Option<bool>,
) -> PaneLayout {
    if let Some(paned) = widget.downcast_ref::<Paned>() {
        let orientation = match paned.orientation() {
            gtk4::Orientation::Horizontal => 'h',
            gtk4::Orientation::Vertical => 'v',
            _ => 'h',
        };

        let start = paned.start_child().expect("Paned must have start child");
        let end = paned.end_child().expect("Paned must have end child");

        PaneLayout::Split {
            orientation,
            position: paned.position(),
            start: Box::new(serialize_pane_layout_with_tab_state(
                &start,
                session_ids,
                custom_title,
                private_title,
            )),
            end: Box::new(serialize_pane_layout_with_tab_state(
                &end,
                session_ids,
                custom_title,
                private_title,
            )),
        }
    } else {
        let pane_leaf = PaneLeaf::from_widget(widget);
        // Legacy/oracle builds retain widget-tree compatibility metadata.
        #[cfg(any(test, forge_legacy_renderer))]
        let terminal = find_first_terminal(widget);
        let dir = pane_leaf
            .as_ref()
            .and_then(PaneLeaf::block_view)
            .map(|view| view.cwd())
            .filter(|cwd| !cwd.is_empty())
            .or_else(|| pane_leaf.as_ref().and_then(PaneLeaf::working_directory));
        #[cfg(any(test, forge_legacy_renderer))]
        let dir = dir.or_else(|| terminal.as_ref().and_then(terminal_working_directory));
        let dir = dir.unwrap_or_else(|| std::env::var("HOME").unwrap_or_else(|_| "/".to_string()));

        // Prefer the identity attached to this exact leaf. The tab-number map
        // remains a compatibility fallback for older/top-level pages.
        let widget_name = widget.widget_name();
        let sid = pane_leaf
            .as_ref()
            .and_then(PaneLeaf::managed_remote_session_id)
            .or_else(|| pane_leaf.as_ref().and_then(PaneLeaf::session_id))
            .unwrap_or_else(|| {
                if let Some(tab_str) = widget_name.to_string().strip_prefix("tab-") {
                    if let Ok(tab_num) = tab_str.parse::<u32>() {
                        session_ids
                            .get(&tab_num)
                            .cloned()
                            .unwrap_or_else(generate_session_id)
                    } else {
                        generate_session_id()
                    }
                } else {
                    generate_session_id()
                }
            });

        let remote_name = pane_leaf.as_ref().and_then(PaneLeaf::managed_remote_name);
        let cmds = remote_name
            .is_none()
            .then(|| {
                let argv = pane_leaf.as_ref().and_then(PaneLeaf::restorable_command);
                #[cfg(any(test, forge_legacy_renderer))]
                let argv = argv.or_else(|| terminal.as_ref().and_then(get_restorable_commands));
                argv.and_then(|argv| crate::process::match_restorable_command_bounded(&argv))
            })
            .flatten();
        let cwd_external = pane_leaf.as_ref().is_some_and(PaneLeaf::is_remote)
            || cmds
                .as_deref()
                .is_some_and(jterm_core::process::command_uses_external_cwd);

        // Check if this tab is pinned
        let pinned = unsafe { widget.data::<bool>("pinned").map(|p| *p.as_ref()) };

        PaneLayout::Leaf {
            presentation: pane_leaf.as_ref().map(PaneLeaf::presentation),
            dir,
            sid,
            cwd_external,
            remote_name,
            custom_title,
            private_title,
            cmds,
            pinned,
        }
    }
}

pub fn escape_tab_state(value: &str) -> String {
    // Optimized: single pass instead of multiple replace() calls
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn unescape_tab_state(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('t') => {
                    out.push('\t');
                    chars.next();
                }
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('\\') => {
                    out.push('\\');
                    chars.next();
                }
                _ => out.push(ch),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn ai_conversation_state_line(
    snapshot: &crate::ai::ConversationSnapshot,
) -> Result<String, crate::ai::ConversationSnapshotError> {
    let encoded = snapshot.to_json()?;
    let escaped = escape_tab_state(&encoded);
    if escaped.len() > MAX_AI_CONVERSATION_LINE_BYTES {
        return Err(crate::ai::ConversationSnapshotError::EncodedTooLarge);
    }
    Ok(format!("{AI_CONVERSATION_PREFIX}{escaped}"))
}

fn compact_ai_conversation_for_window(
    snapshot: &crate::ai::ConversationSnapshot,
    base_lines: &[String],
    max_workspace_bytes: usize,
    max_total_bytes: usize,
) -> Option<(String, crate::ai::ConversationSnapshot, bool)> {
    let base_len = window_state_payload_len(base_lines)?;
    if base_len > max_workspace_bytes {
        return None;
    }

    let line_separator = usize::from(!base_lines.is_empty());
    let mut compacted = snapshot.clone();
    compacted.compact_to_measured_limit(max_total_bytes, |candidate| {
        let line = ai_conversation_state_line(candidate).ok()?;
        base_len
            .checked_add(line_separator)?
            .checked_add(line.len())
    })?;
    let line = ai_conversation_state_line(&compacted).ok()?;
    let changed = compacted != *snapshot;
    Some((line, compacted, changed))
}

fn window_state_payload_len(lines: &[String]) -> Option<usize> {
    if lines.is_empty() {
        return Some(1);
    }
    lines.iter().try_fold(0usize, |total, line| {
        total.checked_add(line.len())?.checked_add(1)
    })
}

fn bounded_window_state_payload(lines: &[String], max_bytes: usize) -> Option<String> {
    let payload = lines.join("\n") + "\n";
    (payload.len() <= max_bytes).then_some(payload)
}

fn estimated_workspace_ai_preservation_bytes(has_ai_snapshot: bool) -> usize {
    let workspace_bytes = MAX_WINDOW_STATE_BYTES.saturating_mul(PRESERVED_WORKSPACE_BUFFER_OWNERS);
    if has_ai_snapshot {
        workspace_bytes.saturating_add(
            crate::ai::MAX_CONVERSATION_SNAPSHOT_JSON_BYTES
                .saturating_mul(PRESERVED_AI_JSON_EQUIVALENT_OWNERS),
        )
    } else {
        workspace_bytes
    }
}

/// When the current workspace itself is too large to replace, preserve the
/// previous tab/pane payload but still refresh its optional AI line. This
/// keeps New chat and newly enabled redaction durable even at the workspace
/// size boundary.
fn rewrite_existing_ai_conversation(
    path: &Path,
    snapshot: Option<&crate::ai::ConversationSnapshot>,
) -> io::Result<(bool, Option<crate::ai::ConversationSnapshot>)> {
    let contents = read_window_state_bounded(path)?;
    let mut lines = Vec::new();
    let mut had_ai_line = false;
    for line in contents.lines() {
        if line.trim().starts_with(AI_CONVERSATION_PREFIX) {
            had_ai_line = true;
        } else {
            lines.push(line.to_string());
        }
    }

    if snapshot.is_none() && !had_ai_line {
        return Ok((false, None));
    }

    let mut compacted_ai = false;
    let mut durable_ai_snapshot = None;
    if let Some(snapshot) = snapshot {
        let (line, compacted_snapshot, compacted) = compact_ai_conversation_for_window(
            snapshot,
            &lines,
            MAX_WORKSPACE_STATE_BYTES,
            MAX_WINDOW_STATE_BYTES,
        )
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "AI chat metadata cannot fit the preserved workspace snapshot",
            )
        })?;
        compacted_ai = compacted;
        durable_ai_snapshot = Some(compacted_snapshot);
        if compacted {
            log::warn!("Compacted AI chats to fit the preserved workspace snapshot");
        }
        let insertion = usize::from(
            lines
                .first()
                .is_some_and(|line| line.starts_with("current_page=")),
        );
        lines.insert(insertion, line);
    }

    let payload_limit = if snapshot.is_some() {
        MAX_WINDOW_STATE_BYTES
    } else {
        MAX_WORKSPACE_STATE_BYTES
    };
    let payload = bounded_window_state_payload(&lines, payload_limit).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "previous workspace snapshot cannot be safely rewritten",
        )
    })?;
    atomic_write_private_file(path, payload.as_bytes())?;
    Ok((compacted_ai, durable_ai_snapshot))
}

/// What the optional `ai_conversation=` line of a window snapshot yielded.
///
/// `Absent` and `Rejected` both restore no chats, but they must not be handled
/// the same way: `Rejected` means the bytes on disk hold a chat library this
/// build cannot read, and the session is about to save over them.
#[derive(Debug, PartialEq)]
enum AiConversationLine {
    /// The snapshot carries no AI line. Nothing to restore, nothing to lose.
    Absent,
    /// A well-formed line this build understands.
    Parsed(Box<crate::ai::ConversationSnapshot>),
    /// The line is present but unusable here — duplicated, oversized,
    /// malformed, or written by a newer forge with a newer snapshot schema.
    Rejected,
}

#[cfg(test)]
impl AiConversationLine {
    /// Test convenience: the snapshot this line yielded, dropping the reason a
    /// line without one was refused.
    fn snapshot(self) -> Option<crate::ai::ConversationSnapshot> {
        match self {
            Self::Parsed(snapshot) => Some(*snapshot),
            Self::Absent | Self::Rejected => None,
        }
    }
}

/// Parse the AI payload independently from tabs. Any malformed, duplicated,
/// unsupported, or oversized value is reported as [`AiConversationLine::Rejected`]
/// without affecting tab recovery.
fn parse_ai_conversation(contents: &str) -> AiConversationLine {
    let mut parsed = AiConversationLine::Absent;
    let mut found = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        let Some(value) = line.strip_prefix(AI_CONVERSATION_PREFIX) else {
            continue;
        };
        if found {
            log::warn!("Ignoring duplicated AI conversation in window snapshot");
            return AiConversationLine::Rejected;
        }
        found = true;
        if value.len() > MAX_AI_CONVERSATION_LINE_BYTES {
            log::warn!("Ignoring oversized AI conversation in window snapshot");
            return AiConversationLine::Rejected;
        }
        let encoded = unescape_tab_state(value);
        match crate::ai::ConversationSnapshot::from_json(&encoded) {
            Ok(snapshot) => parsed = AiConversationLine::Parsed(Box::new(snapshot)),
            Err(error) => {
                log::warn!("Ignoring invalid AI conversation in window snapshot: {error}");
                return AiConversationLine::Rejected;
            }
        }
    }
    parsed
}

struct RestoredConversation {
    snapshot: Option<crate::ai::ConversationSnapshot>,
    source_writable: bool,
}

/// Decide what a readable snapshot's AI line means for this session, moving the
/// file aside when the line is unusable or tab recovery omitted layouts.
///
/// The quarantine is the whole point. `parse_tabs_state` cannot fail, so a
/// damaged tab line still restores as *something*; the AI line has its own
/// parser that can reject it, and a rejection used to be indistinguishable from
/// "this snapshot has no chats". The window has already claimed these bytes
/// under its own `.active` name, and the next autosave writes a payload with no
/// `ai_conversation=` line over exactly that path — so an interrupted write, or
/// a library written by a newer forge pinning a newer snapshot schema, was
/// silently and permanently deleted. Move the bytes aside first and the chats
/// stay recoverable, exactly as for an unreadable snapshot.
fn restore_ai_conversation(
    path: &Path,
    conversation: AiConversationLine,
    preserve_unrestored_tabs: bool,
) -> RestoredConversation {
    // The same original can contain both rejected layouts and an unusable AI
    // line. Preserve it once before the first autosave replaces the active file.
    let source_writable = !(preserve_unrestored_tabs
        || matches!(conversation, AiConversationLine::Rejected))
        || quarantine_corrupt_snapshot(path);
    let snapshot = match conversation {
        AiConversationLine::Parsed(snapshot) => Some(*snapshot),
        AiConversationLine::Absent | AiConversationLine::Rejected => None,
    };
    RestoredConversation {
        snapshot,
        source_writable,
    }
}

fn normalize_pane_layout_bounded(layout: &mut PaneLayout, limit: usize) -> Option<usize> {
    let mut pending = vec![layout];
    let mut leaves = 0usize;
    let mut managed_remote_seen = false;
    while let Some(node) = pending.pop() {
        match node {
            PaneLayout::Leaf {
                dir,
                sid,
                cwd_external,
                remote_name,
                cmds,
                ..
            } => {
                leaves = leaves.checked_add(1)?;
                if leaves > limit {
                    return None;
                }
                if dir.is_empty()
                    || dir.len() > MAX_RESTORED_CWD_BYTES
                    || dir.chars().any(char::is_control)
                {
                    return None;
                }
                if !jterm_core::execution_journal::is_valid_jsh_session_id(sid) {
                    // Session ids are fed to the shell bootstrap and become
                    // history routing keys. Preserve the tab, but never retain
                    // an identifier outside the exact grammar those consumers
                    // share with jsh.
                    *sid = generate_session_id();
                }
                if cmds.as_ref().is_some_and(|argv| {
                    crate::process::match_restorable_command_bounded(argv).is_none()
                }) {
                    *cmds = None;
                }
                if cmds
                    .as_deref()
                    .is_some_and(jterm_core::process::command_uses_external_cwd)
                {
                    *cwd_external = true;
                }
                if let Some(name) = remote_name.as_deref() {
                    let valid = !name.trim().is_empty()
                        && name.len() <= MAX_RESTORED_TAB_NAME_BYTES
                        && !name.chars().any(char::is_control)
                        && !jterm_core::review_input::contains_visual_spoofing(name);
                    // One tab owns at most one reconnect controller. A modified
                    // snapshot must not smuggle a second managed argv into a
                    // local shell when that invariant cannot be represented.
                    *cmds = None;
                    *cwd_external = true;
                    if !valid || managed_remote_seen {
                        *remote_name = None;
                    } else {
                        managed_remote_seen = true;
                    }
                }
            }
            PaneLayout::Split {
                orientation,
                position,
                start,
                end,
            } => {
                if !matches!(*orientation, 'h' | 'v') {
                    return None;
                }
                *position = (*position).clamp(0, 1_000_000);
                pending.push(end);
                pending.push(start);
            }
        }
    }
    Some(leaves)
}

fn pane_layout_leaf_count_bounded(layout: &PaneLayout, limit: usize) -> Option<usize> {
    let mut pending = vec![layout];
    let mut leaves = 0usize;
    while let Some(node) = pending.pop() {
        match node {
            PaneLayout::Leaf { .. } => {
                leaves = leaves.checked_add(1)?;
                if leaves > limit {
                    return None;
                }
            }
            PaneLayout::Split { start, end, .. } => {
                pending.push(end);
                pending.push(start);
            }
        }
    }
    Some(leaves)
}

fn push_restored_tab_bounded(
    tabs: &mut Vec<(Option<String>, PaneLayout)>,
    total_panes: &mut usize,
    name: Option<String>,
    mut layout: PaneLayout,
) {
    if tabs.len() >= MAX_RESTORED_TABS {
        return;
    }
    let Some(panes) = normalize_pane_layout_bounded(&mut layout, MAX_RESTORED_PANES_PER_TAB) else {
        return;
    };
    if total_panes.saturating_add(panes) > MAX_RESTORED_PANES_TOTAL {
        return;
    }
    let name = name.filter(|name| {
        name.len() <= MAX_RESTORED_TAB_NAME_BYTES && !name.chars().any(char::is_control)
    });
    *total_panes += panes;
    tabs.push((name, layout));
}

struct ParsedTabsState {
    current_page: Option<u32>,
    tabs: Vec<(Option<String>, PaneLayout)>,
    omitted_layouts: bool,
}

pub fn parse_tabs_state(contents: &str) -> (Option<u32>, Vec<(Option<String>, PaneLayout)>) {
    let parsed = parse_tabs_state_for_restore(contents);
    (parsed.current_page, parsed.tabs)
}

fn looks_like_structured_layout(data: &str) -> bool {
    data.trim_start().strip_prefix('{').is_some_and(|rest| {
        // Preserve historical literal cwd names such as `{legacy-path}`;
        // actual JSON object keys are quoted (or the object is empty/truncated).
        // A cwd literally shaped like a JSON object is inherently ambiguous;
        // preserve that snapshot for recovery instead of silently overwriting it.
        matches!(rest.trim_start().chars().next(), Some('"' | '}') | None)
    })
}

fn parse_tabs_state_for_restore(contents: &str) -> ParsedTabsState {
    let mut current_page: Option<u32> = None;
    let mut tabs: Vec<(Option<String>, PaneLayout)> = Vec::new();
    let mut total_panes = 0usize;
    // Keep at most one original index per retained tab. Rejected layouts must
    // not shift the saved selection onto an unrelated surviving tab.
    let mut source_tab_indices = Vec::new();
    let mut source_tab_index = 0usize;
    let mut omitted_layouts = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("current_page=") {
            current_page = rest.trim().parse::<u32>().ok();
            continue;
        }
        // Metadata can appear after tabs in legacy snapshots. Still read the
        // selected page after reaching the cap, without decoding more layouts.
        if tabs.len() == MAX_RESTORED_TABS {
            // AI metadata is handled separately; every other nonempty,
            // non-selection line would have represented another legacy/new tab.
            omitted_layouts |= !line.starts_with(AI_CONVERSATION_PREFIX);
            continue;
        }
        if let Some(rest) = line.strip_prefix("tab=") {
            let previous_len = tabs.len();
            // Split into fields
            let fields: Vec<&str> = rest.splitn(4, '\t').collect();
            match fields.len() {
                1 => {
                    // Just dir (legacy)
                    let dir = unescape_tab_state(fields[0]);
                    let layout = PaneLayout::Leaf {
                        dir,
                        sid: generate_session_id(),
                        cwd_external: false,
                        remote_name: None,
                        custom_title: None,
                        private_title: None,
                        presentation: None,
                        cmds: None,
                        pinned: None,
                    };
                    push_restored_tab_bounded(&mut tabs, &mut total_panes, None, layout);
                }
                2 => {
                    // New format: name + layout_json OR legacy: name + dir
                    let name = unescape_tab_state(fields[0]);
                    let data = unescape_tab_state(fields[1]);

                    // Try parsing as JSON first (new format)
                    if let Ok(layout) = serde_json::from_str::<PaneLayout>(&data) {
                        push_restored_tab_bounded(&mut tabs, &mut total_panes, Some(name), layout);
                    } else if !looks_like_structured_layout(&data) {
                        // Legacy: treat as directory
                        let layout = PaneLayout::Leaf {
                            dir: data,
                            sid: generate_session_id(),
                            cwd_external: false,
                            remote_name: None,
                            custom_title: None,
                            private_title: None,
                            presentation: None,
                            cmds: None,
                            pinned: None,
                        };
                        push_restored_tab_bounded(&mut tabs, &mut total_panes, Some(name), layout);
                    } else {
                        // JSON-shaped objects are structured layouts, not cwds.
                        // Treating malformed/future JSON as a directory would
                        // count it as restored and let autosave replace the
                        // only recoverable copy. The omitted-index accounting
                        // below routes the original snapshot to preservation.
                        log::warn!("Ignoring invalid structured pane layout; preserving snapshot");
                    }
                }
                3 => {
                    // Legacy: name + dir + session_id
                    let name = unescape_tab_state(fields[0]);
                    let dir = unescape_tab_state(fields[1]);
                    let sid = unescape_tab_state(fields[2]);
                    let effective_sid = if sid.is_empty() {
                        generate_session_id()
                    } else {
                        sid
                    };
                    let layout = PaneLayout::Leaf {
                        dir,
                        sid: effective_sid,
                        cwd_external: false,
                        remote_name: None,
                        custom_title: None,
                        private_title: None,
                        presentation: None,
                        cmds: None,
                        pinned: None,
                    };
                    push_restored_tab_bounded(&mut tabs, &mut total_panes, Some(name), layout);
                }
                4 => {
                    // Legacy: name + dir + session_id + commands. The old
                    // command field was a joined string whose argv boundaries
                    // cannot be recovered safely, so the tab loads but the
                    // command is never replayed.
                    let name = unescape_tab_state(fields[0]);
                    let dir = unescape_tab_state(fields[1]);
                    let sid = unescape_tab_state(fields[2]);
                    if !fields[3].is_empty() {
                        log::debug!(
                            "Ignoring legacy session restore command without argv boundaries"
                        );
                    }
                    let effective_sid = if sid.is_empty() {
                        generate_session_id()
                    } else {
                        sid
                    };
                    let layout = PaneLayout::Leaf {
                        dir,
                        sid: effective_sid,
                        cwd_external: false,
                        remote_name: None,
                        custom_title: None,
                        private_title: None,
                        presentation: None,
                        cmds: None,
                        pinned: None,
                    };
                    push_restored_tab_bounded(&mut tabs, &mut total_panes, Some(name), layout);
                }
                _ => {}
            }
            if tabs.len() > previous_len {
                source_tab_indices.push(source_tab_index);
            }
            source_tab_index = source_tab_index.saturating_add(1);
            continue;
        }
        // Parsed separately so a damaged or future AI payload cannot create a
        // bogus legacy path tab or interfere with workspace recovery.
        if line.starts_with(AI_CONVERSATION_PREFIX) {
            continue;
        }
        // Legacy: bare path line
        let layout = PaneLayout::Leaf {
            dir: line.to_string(),
            sid: generate_session_id(),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: None,
            cmds: None,
            pinned: None,
        };
        let previous_len = tabs.len();
        push_restored_tab_bounded(&mut tabs, &mut total_panes, None, layout);
        if tabs.len() > previous_len {
            source_tab_indices.push(source_tab_index);
        }
        source_tab_index = source_tab_index.saturating_add(1);
    }

    if !source_tab_indices.is_empty() {
        current_page = current_page.map(|selected| {
            // Prefer the same tab; if it was rejected, select its nearest
            // surviving predecessor, or the first survivor when none precedes it.
            source_tab_indices
                .iter()
                .rposition(|&index| index <= selected as usize)
                .unwrap_or(0) as u32
        });
    }
    omitted_layouts |= source_tab_index > tabs.len();
    ParsedTabsState {
        current_page,
        tabs,
        omitted_layouts,
    }
}

/// Read a window snapshot through the family's bounded loader: an oversized
/// file, a fifo or device at the path, and non-UTF-8 bytes are all rejected
/// before anything is parsed, and the fifo case cannot block the GTK thread.
fn read_window_state_bounded(path: &Path) -> io::Result<String> {
    read_window_file_bounded(path, &open_private_regular_file(path)?)
}

fn read_window_file_bounded(path: &Path, file: &File) -> io::Result<String> {
    let declared_len = file.metadata()?.len();
    let max_bytes = MAX_WINDOW_STATE_BYTES as u64;
    if declared_len > max_bytes {
        return Err(window_state_oversize_error(path, declared_len));
    }

    // The descriptor can grow after fstat. Read one byte past the budget so a
    // concurrent append is rejected instead of silently truncated and parsed.
    let mut bytes = Vec::with_capacity(declared_len as usize);
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(window_state_oversize_error(path, bytes.len() as u64));
    }
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("window snapshot {} is not valid UTF-8", path.display()),
        )
    })
}

fn window_state_oversize_error(path: &Path, actual: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!(
            "window snapshot {} is {actual} bytes, over the {MAX_WINDOW_STATE_BYTES}-byte limit",
            path.display()
        ),
    )
}

type RestoredTabs = (Option<u32>, Vec<(Option<String>, PaneLayout)>);

/// Keep decoding side-effect free. Inspection and both restore paths use
/// exactly the same layout bounds, tab remapping and conversation validation.
struct DecodedWindow {
    layout: ParsedTabsState,
    conversation: AiConversationLine,
}

impl DecodedWindow {
    fn parse(contents: &str) -> Self {
        Self {
            layout: parse_tabs_state_for_restore(contents),
            conversation: parse_ai_conversation(contents),
        }
    }

    fn can_restore(&self) -> bool {
        !self.layout.tabs.is_empty() || matches!(self.conversation, AiConversationLine::Parsed(_))
    }
}

/// Passed only to the child opened from the picker. A direct CLI restore
/// still selects the current file by ID.
pub(crate) const WINDOW_REVIEW_ENV: &str = "FORGE_REVIEWED_WINDOW";

fn window_revision(id: &SavedWindowId, metadata: &fs::Metadata) -> String {
    let (device, inode, seconds, nanos) = snapshot_stamp(metadata);
    format!(
        "{}:{device}:{inode}:{seconds}:{nanos}:{}",
        id.as_str(),
        metadata.len()
    )
}

/// Geometry only. Leaves never carry terminal data, and absolute divider
/// positions have no useful scale without the old window's allocation.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PaneShape {
    Pane,
    Columns(Box<[Self; 2]>),
    Rows(Box<[Self; 2]>),
}

impl PaneShape {
    /// Only called after the restore parser and per-tab leaf bound have
    /// validated the tree. A binary tree with 16 leaves has depth at most 15.
    fn from_validated(layout: &PaneLayout) -> Self {
        match layout {
            PaneLayout::Leaf { .. } => Self::Pane,
            PaneLayout::Split {
                orientation,
                start,
                end,
                ..
            } => {
                let children = Box::new([Self::from_validated(start), Self::from_validated(end)]);
                if *orientation == 'h' {
                    Self::Columns(children)
                } else {
                    Self::Rows(children)
                }
            }
        }
    }

    pub(crate) fn count(&self) -> usize {
        match self {
            Self::Pane => 1,
            Self::Columns(pair) | Self::Rows(pair) => pair[0].count() + pair[1].count(),
        }
    }
}

impl std::fmt::Display for PaneShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pane => f.write_str("pane"),
            Self::Columns(pair) => write!(f, "columns({}, {})", pair[0], pair[1]),
            Self::Rows(pair) => write!(f, "rows({}, {})", pair[0], pair[1]),
        }
    }
}

// Preserve the existing machine-readable interface, including the per-tab
// counts. Derive them from the same shapes that drive the visual preview.
fn serialize_pane_counts<S: serde::Serializer>(
    tabs: &[PaneShape],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(tabs.iter().map(PaneShape::count))
}

#[derive(Debug, Serialize)]
pub(crate) struct WindowInspection {
    #[serde(skip)]
    pub(crate) revision: String,
    pub(crate) restorable: bool,
    #[serde(rename = "panes_per_tab", serialize_with = "serialize_pane_counts")]
    pub(crate) tabs: Vec<PaneShape>,
    pub(crate) selected_tab: Option<u32>,
    pub(crate) omitted_layouts: bool,
    pub(crate) conversation: &'static str,
}

pub(crate) fn inspect_saved_window(id: &SavedWindowId) -> io::Result<WindowInspection> {
    inspect_saved_window_in(&window_state_directory()?, id)
}

fn inspect_saved_window_in(directory: &Path, id: &SavedWindowId) -> io::Result<WindowInspection> {
    let _directory = open_owned_window_directory(directory)?;
    let source = id.ready_path(directory);
    let file = open_private_regular_file(&source)?;
    let before = file.metadata()?;
    let decoded = DecodedWindow::parse(&read_window_file_bounded(&source, &file)?);
    // A concurrent restore may already have claimed this window. Do not
    // present a stale preview as if the original ID were still available.
    let after = fs::symlink_metadata(&source)?;
    if snapshot_stamp(&before) != snapshot_stamp(&after) || before.len() != after.len() {
        return Err(io::Error::other("window changed during inspection"));
    }
    let tabs = decoded
        .layout
        .tabs
        .iter()
        .map(|(_, layout)| {
            pane_layout_leaf_count_bounded(layout, MAX_RESTORED_PANES_PER_TAB)
                .map(|_| PaneShape::from_validated(layout))
                .ok_or_else(|| io::Error::other("invalid saved tab layout"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(WindowInspection {
        revision: window_revision(id, &before),
        restorable: decoded.can_restore(),
        selected_tab: decoded
            .layout
            .current_page
            .filter(|_| !tabs.is_empty())
            .map(|page| page + 1),
        tabs,
        omitted_layouts: decoded.layout.omitted_layouts,
        conversation: match decoded.conversation {
            AiConversationLine::Absent => "absent",
            AiConversationLine::Parsed(_) => "ready",
            AiConversationLine::Rejected => "rejected",
        },
    })
}

fn open_restore_candidate(
    source: &Path,
    id: &SavedWindowId,
    reviewed: Option<&OsStr>,
) -> io::Result<(File, fs::Metadata)> {
    let file = open_private_regular_file(source)?;
    let expected = file.metadata()?;
    if reviewed.is_some_and(|review| review != OsStr::new(&window_revision(id, &expected))) {
        return Err(io::Error::other("saved window changed since inspection"));
    }
    Ok((file, expected))
}

/// Check only the selected entry's metadata, off the GTK thread. The new
/// window still performs its own validation before claiming the snapshot.
pub(crate) fn check_window_revision(id: &SavedWindowId, reviewed: &str) -> io::Result<()> {
    let dir = window_state_directory()?;
    let _directory = open_owned_window_directory(&dir)?;
    open_restore_candidate(&id.ready_path(&dir), id, Some(OsStr::new(reviewed)))?;
    Ok(())
}

/// An explicit choice never enters automatic recovery, legacy migration or
/// newest-first fallback. Read the bounded bytes from a validated descriptor
/// before the atomic claim, then verify the entry is still the same file.
fn claim_selected_window(
    paths: &WindowStatePaths,
    id: &SavedWindowId,
    tab: Option<NonZeroU32>,
    reviewed: Option<&OsStr>,
) -> io::Result<DecodedWindow> {
    let directory = open_owned_window_directory(&paths.directory)?;
    let source = id.ready_path(&paths.directory);
    let (file, expected) = open_restore_candidate(&source, id, reviewed)?;
    let mut decoded = DecodedWindow::parse(&read_window_file_bounded(&source, &file)?);
    if !decoded.can_restore() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no restorable tabs or conversation",
        ));
    }
    // Use the same compacted tab order as inspection. Reject unavailable
    // choices before changing permissions or claiming anything.
    if let Some(tab) = tab {
        if tab.get() as usize > decoded.layout.tabs.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tab unavailable",
            ));
        }
        decoded.layout.current_page = Some(tab.get() - 1);
    }
    if snapshot_stamp(&expected) != snapshot_stamp(&fs::symlink_metadata(&source)?) {
        return Err(io::Error::other("saved window changed during restore"));
    }
    if directory.metadata()?.permissions().mode() & 0o077 != 0 {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    rename_noreplace_in_directory(&directory, &source, &paths.active)?;
    let verify_claim = || -> io::Result<()> {
        let claimed = open_private_regular_file(&paths.active)?;
        let actual = claimed.metadata()?;
        if expected.dev() != actual.dev()
            || expected.ino() != actual.ino()
            || expected.len() != actual.len()
            || expected.modified()? != actual.modified()?
        {
            return Err(io::Error::other("saved window changed during restore"));
        }
        if actual.permissions().mode() & 0o077 != 0 {
            claimed.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        directory.sync_all()
    };
    if let Err(error) = verify_claim() {
        // A failed claim must not silently consume the requested ID. Never
        // replace a newly published snapshot if its name has been reused.
        if let Err(rollback) = rename_noreplace_in_directory(&directory, &paths.active, &source) {
            log::warn!("Saved window claim could not be rolled back: {rollback}");
            return Err(io::Error::other(
                "window claim failed and could not be rolled back",
            ));
        }
        return Err(error);
    }
    Ok(decoded)
}

pub(crate) fn load_selected_window(
    id: &SavedWindowId,
    tab: Option<NonZeroU32>,
    reviewed: Option<&OsStr>,
) -> io::Result<RestoredTabs> {
    let paths = window_state_paths()?;
    let decoded = claim_selected_window(paths, id, tab, reviewed)?;
    Ok(restore_claimed_window(&paths.active, decoded))
}

pub(crate) fn load_tabs_state() -> RestoredTabs {
    let path = match prepare_active_tabs_state_path() {
        Ok(path) => path,
        Err(error) => {
            WINDOW_STATE_WRITABLE.store(false, Ordering::Release);
            set_ai_conversation_snapshot(None);
            log::warn!("Window session restore unavailable: {error}");
            report_unavailable_window_storage();
            return (None, Vec::new());
        }
    };
    log::info!("Loading tabs state from: {}", path.display());

    let contents = match read_window_state_bounded(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            WINDOW_STATE_WRITABLE.store(true, Ordering::Release);
            set_ai_conversation_snapshot(None);
            log::info!("No window snapshot found (first run or a new window)");
            return (None, Vec::new());
        }
        Err(error) => {
            set_ai_conversation_snapshot(None);
            log::warn!(
                "Ignoring unreadable window snapshot {}: {error}",
                path.display()
            );
            // The claim above already renamed the snapshot onto this window's
            // .active name, and main.rs saves over that path unconditionally
            // right after restore — move the bytes aside first or they are
            // unrecoverable.
            WINDOW_STATE_WRITABLE.store(quarantine_corrupt_snapshot(&path), Ordering::Release);
            return (None, Vec::new());
        }
    };

    restore_claimed_window(&path, DecodedWindow::parse(&contents))
}

fn restore_claimed_window(path: &Path, decoded: DecodedWindow) -> RestoredTabs {
    let parsed = decoded.layout;
    // Parsing retains legacy compatibility, but restore bounds can omit whole
    // layouts. Keep the exact source alongside rejected AI snapshots before
    // startup's unconditional autosave writes the surviving workspace.
    let conversation = restore_ai_conversation(path, decoded.conversation, parsed.omitted_layouts);
    WINDOW_STATE_WRITABLE.store(conversation.source_writable, Ordering::Release);
    set_ai_conversation_snapshot(conversation.snapshot);
    log::info!("Loaded {} tabs from window snapshot", parsed.tabs.len());
    (parsed.current_page, parsed.tabs)
}

/// Publish this process's active snapshot for a future forge window. Active
/// snapshots are deliberately invisible to other running instances.
pub(crate) fn finalize_tabs_state() {
    if let Err(error) = ensure_window_state_writable() {
        log::warn!("Window snapshot publication paused: {error}");
        return;
    }
    if WINDOW_STATE_FINALIZED.swap(true, Ordering::AcqRel) {
        return;
    }

    let paths = match window_state_paths() {
        Ok(paths) => paths,
        Err(error) => {
            log::warn!("Window snapshot publication unavailable: {error}");
            return;
        }
    };
    let active = paths.active.clone();
    let ready = paths.ready.clone();
    let directory = paths.directory.clone();
    let key = PersistenceKey::for_path("window-finalize", &active);
    if let Err(error) = persistence::enqueue(key, "Publish window session", move || {
        ensure_window_state_writable()?;
        match open_private_regular_file(&active) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
        let directory_file = ensure_private_directory(&directory)?;
        rename_noreplace_in_directory(&directory_file, &active, &ready)?;
        if let Err(error) = make_file_private(&ready) {
            log::warn!(
                "Failed to tighten published snapshot permissions {}: {error}",
                ready.display()
            );
        }
        if let Err(error) = sync_parent_directory(&ready) {
            log::debug!(
                "Failed to sync window-state directory {}: {error}",
                directory.display()
            );
        }
        prune_window_snapshots(&directory);
        log::info!("Published window snapshot {}", ready.display());
        Ok(())
    }) {
        log::error!("Could not queue window snapshot publication: {error}");
    }
}

pub(crate) fn tab_label_text(notebook: &Notebook, widget: &gtk4::Widget) -> Option<String> {
    let tab_label = notebook.tab_label(widget)?;
    let tab_box = tab_label.downcast::<gtk4::Box>().ok()?;
    let first_child = tab_box.first_child()?;
    let label = first_child.downcast::<Label>().ok()?;
    Some(label.text().to_string())
}

/// Whether the window process that owns an interrupted snapshot is still
/// running.
///
/// Deliberately not a [`crate::process::ChildLifecycle`] question: this pid
/// belongs to another forge window, never to a child of this process, so
/// nothing on this path may ever signal it — not even signal 0. A `/proc` probe
/// answers the only thing snapshot recovery asks, and anything short of a
/// definitely-vanished process counts as alive so a live window's snapshot is
/// never stolen.
fn snapshot_owner_is_running(pid: i32) -> bool {
    match crate::process::process_stat_result(pid) {
        Ok(_) => true,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput
        ),
    }
}

pub(crate) fn kill_widget_child_processes(widget: &gtk4::Widget) -> bool {
    #[cfg(forge_shared_terminal)]
    if let Some(session) = crate::ui::shared_terminal::SharedTerminal::from_page(widget) {
        if let Some(window) = widget
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok())
        {
            crate::gtk_process::retain_children(&window, vec![session.child_cleanup()]);
        }
        session.stop();
        return true;
    }
    if let Some(node) = PaneNode::from_widget(widget) {
        for leaf in node.leaves() {
            leaf.kill();
        }
        return true;
    }
    false
}

/// Terminate a terminal child process and everything it dragged into its PTY
/// session before the UI tears down.
///
/// The lifecycle attached to the widget carries who reaps that child — VTE's
/// glib child watch for a conventional pane, this process for a Block pane —
/// so this path never has to guess from the widget type. Calling it a second
/// time (an explicit close followed by the drop of the same pane) is a no-op.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn kill_terminal_child(terminal: &Terminal) {
    let cleanup = crate::gtk_process::vte_cleanup(terminal)
        .or_else(|| terminal_child_lifecycle(terminal).map(Into::into));
    if let (Some(window), Some(cleanup)) = (
        terminal
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok()),
        cleanup,
    ) {
        crate::gtk_process::retain_children(&window, vec![cleanup]);
    }
    #[cfg(any(test, not(all(forge_shared_terminal, target_os = "linux"))))]
    crate::terminal::close_terminal_launch(terminal);
    if let Some(lifecycle) = terminal_child_lifecycle(terminal) {
        lifecycle.terminate(TERMINAL_ESCALATION);
    }
}

/// Send SIGHUP to all child process groups across every terminal in the notebook.
pub(crate) fn terminal_children(notebook: &Notebook) -> Vec<crate::gtk_process::ChildDrain> {
    let mut children = Vec::new();
    for page in (0..notebook.n_pages()).filter_map(|index| notebook.nth_page(Some(index))) {
        #[cfg(forge_shared_terminal)]
        if let Some(session) = crate::ui::shared_terminal::SharedTerminal::from_page(&page) {
            children.push(session.child_cleanup());
            continue;
        }
        if let Some(node) = PaneNode::from_widget(&page) {
            children.extend(
                node.leaves()
                    .into_iter()
                    .filter_map(|leaf| leaf.child_cleanup()),
            );
        }
    }
    children
}

pub(crate) fn withdrawal_work_probe(
    notebook: &Notebook,
    zoom: Option<&crate::ui::ZoomPageSwap>,
) -> Box<dyn Fn() -> bool> {
    let mut probes = Vec::new();
    for page in (0..notebook.n_pages()).filter_map(|index| notebook.nth_page(Some(index))) {
        #[cfg(forge_shared_terminal)]
        if zoom.is_none_or(|swap| swap.zoomed_page != page) {
            if let Some(session) = crate::ui::shared_terminal::SharedTerminal::from_page(&page) {
                probes.push(session.withdrawal_work_probe());
                continue;
            }
        }
        if let Some(node) = PaneNode::from_notebook_page(&page, zoom) {
            probes.extend(
                node.leaves()
                    .into_iter()
                    .map(|leaf| leaf.withdrawal_work_probe()),
            );
        }
    }
    Box::new(move || probes.iter().any(|probe| probe()))
}

pub(crate) fn kill_all_terminal_children(notebook: &Notebook) {
    for i in 0..notebook.n_pages() {
        if let Some(page_widget) = notebook.nth_page(Some(i)) {
            let _ = kill_widget_child_processes(&page_widget);
        }
    }
}

/// Finish the decoded PTY read before shutdown stops the child that
/// still owns its shell-marker boundary.
pub(crate) fn finish_block_reads_before_close(notebook: &Notebook) {
    for index in 0..notebook.n_pages() {
        let Some(page) = notebook.nth_page(Some(index)) else {
            continue;
        };
        let Some(node) = PaneNode::from_widget(&page) else {
            continue;
        };
        for leaf in node.leaves() {
            if let PaneLeaf::Block(view) = leaf {
                view.finish_in_flight_terminal_read_before_close();
            }
        }
    }
}

/// Capture every Block pane before teardown. Exit notification is dispatched
/// through the GLib loop and may not run before `Application::quit`, while the
/// pane root intentionally owns its controller through qdata. Relying on either
/// callback or `Drop` therefore loses the last commands on an ordinary close.
pub(crate) fn save_all_block_histories(notebook: &Notebook) {
    for i in 0..notebook.n_pages() {
        let Some(page_widget) = notebook.nth_page(Some(i)) else {
            continue;
        };
        let Some(node) = PaneNode::from_widget(&page_widget) else {
            continue;
        };
        for leaf in node.leaves() {
            if let PaneLeaf::Block(view) = leaf {
                view.finish_in_flight_terminal_read_before_close();
                if let Err(error) = view.save_history() {
                    log::warn!("could not queue Block history before shutdown: {error}");
                }
            }
        }
    }
}

/// Break each `root -> PaneLeaf -> controller -> root` qdata cycle before GTK
/// unparents the notebook pages. Temporary split/zoom reparenting must retain
/// qdata, but permanent window teardown must release it explicitly.
pub(crate) fn detach_all_pane_leaves(notebook: &Notebook) {
    for i in 0..notebook.n_pages() {
        let Some(page_widget) = notebook.nth_page(Some(i)) else {
            continue;
        };
        let Some(node) = PaneNode::from_widget(&page_widget) else {
            continue;
        };
        for leaf in node.leaves() {
            let _ = PaneLeaf::detach_from(&leaf.root_widget());
        }
    }
}

/// Conventional-VTE compatibility wrapper. Block panes must use their
/// `PaneLeaf` probe because their custom PTY is intentionally not VTE-owned.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn get_restorable_commands(terminal: &Terminal) -> Option<Vec<String>> {
    let shell_pid = terminal_child_pid(terminal)?;
    let pty_fd = terminal.pty()?.fd().as_raw_fd();
    crate::process::restorable_command(pty_fd, shell_pid)
        .and_then(|argv| crate::process::match_restorable_command_bounded(&argv))
}

/// Conventional-VTE compatibility wrapper for tooltip callers.
#[cfg(any(test, forge_legacy_renderer))]
pub(crate) fn get_foreground_process_name(terminal: &Terminal) -> Option<String> {
    let shell_pid = terminal_child_pid(terminal)?;
    let pty_fd = terminal.pty()?.fd().as_raw_fd();
    crate::process::foreground_process_name(pty_fd, shell_pid)
        .map(|name| jterm_core::review_input::safe_inline_display(&name, 256))
}

fn preserve_existing_workspace_with_ai(
    path: PathBuf,
    ai_generation: u64,
    ai_snapshot: Option<crate::ai::ConversationSnapshot>,
    reason: &str,
) {
    log::error!("Refusing to replace the window snapshot: {reason}");
    let key = PersistenceKey::for_path("window-state", &path);
    let path_for_job = path.clone();
    let estimated_bytes = estimated_workspace_ai_preservation_bytes(ai_snapshot.is_some());
    if let Err(error) = persistence::enqueue_weighted(
        key,
        "Save window session",
        estimated_bytes,
        move || {
            ensure_window_state_writable()?;
            match rewrite_existing_ai_conversation(&path_for_job, ai_snapshot.as_ref()) {
                Ok((compacted, durable_snapshot)) => {
                    commit_ai_conversation_snapshot(ai_generation, durable_snapshot);
                    if compacted {
                        log::warn!(
                            "Preserved the previous workspace snapshot and compacted its AI conversation"
                        );
                    } else {
                        log::warn!(
                            "Preserved the previous workspace snapshot and refreshed its AI conversation"
                        );
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    log::debug!("No previous workspace snapshot exists to refresh")
                }
                Err(error) => return Err(error),
            }
            Ok(())
        },
    ) {
        log::error!("Could not queue window session preservation: {error}");
    }
}

pub(crate) fn save_tabs_state(notebook: &Notebook, session_ids: &HashMap<u32, String>) {
    if WINDOW_STATE_FINALIZED.load(Ordering::Acquire) {
        return;
    }
    let path = match tabs_state_file_path() {
        Ok(path) => path,
        Err(_) => {
            report_unavailable_window_storage();
            return;
        }
    };
    if ensure_window_state_writable().is_err() {
        let key = PersistenceKey::for_path("window-state", &path);
        if let Err(error) =
            persistence::enqueue(key, "Save window session", ensure_window_state_writable)
        {
            log::error!("Could not report paused window session save: {error}");
        }
        return;
    }
    log::info!("Saving tabs state to: {}", path.display());

    let _home = std::env::var("HOME").ok();
    let n_pages = notebook.n_pages();
    log::info!("Saving {} tabs", n_pages);
    let (ai_generation, ai_snapshot) = versioned_ai_conversation_snapshot();
    if n_pages as usize > MAX_RESTORED_TABS {
        preserve_existing_workspace_with_ai(
            path,
            ai_generation,
            ai_snapshot,
            "the live tab count exceeds the restore budget",
        );
        return;
    }
    // Tabs containing task terminals (native agent / validation reruns) are
    // excluded as a whole: their task metadata is runtime-only, and a
    // restored pane would become an ordinary shell that happens to land
    // inside the task worktree. Interactive tabs keep their original
    // relative order and `current_page` is remapped onto the survivors.
    let tab_is_task: Vec<bool> = (0..n_pages)
        .map(|index| {
            notebook.nth_page(Some(index)).is_some_and(|widget| {
                #[cfg(forge_shared_terminal)]
                if crate::ui::shared_terminal::SharedTerminal::from_page(&widget).is_some() {
                    return true;
                }
                widget_hosts_task_terminal(&widget)
            })
        })
        .collect();
    let active = notebook
        .current_page()
        .and_then(|page| usize::try_from(page).ok())
        .unwrap_or(0);
    let (kept_tabs, remapped_current) = pruned_snapshot_tabs(&tab_is_task, active);
    let mut lines: Vec<String> = Vec::with_capacity(kept_tabs.len() + 2);
    if !kept_tabs.is_empty() && notebook.current_page().is_some() {
        lines.push(format!("current_page={remapped_current}"));
    }
    let mut total_panes = 0usize;

    for i in kept_tabs
        .iter()
        .filter_map(|&index| u32::try_from(index).ok())
    {
        let Some(widget) = notebook.nth_page(Some(i)) else {
            continue;
        };

        let label_text = tab_label_text(notebook, &widget)
            .filter(|label| {
                label.len() <= MAX_RESTORED_TAB_NAME_BYTES && !label.chars().any(char::is_control)
            })
            .unwrap_or_else(|| format!("Terminal {}", i + 1));

        // Serialize the pane layout (supports splits)
        let mut layout = serialize_pane_layout(&widget, session_ids);
        let Some(panes) = normalize_pane_layout_bounded(&mut layout, MAX_RESTORED_PANES_PER_TAB)
        else {
            preserve_existing_workspace_with_ai(
                path,
                ai_generation,
                ai_snapshot,
                "a live pane layout contains invalid fields or exceeds the per-tab pane budget",
            );
            return;
        };
        if total_panes.saturating_add(panes) > MAX_RESTORED_PANES_TOTAL {
            preserve_existing_workspace_with_ai(
                path,
                ai_generation,
                ai_snapshot,
                "the live pane count exceeds the total restore budget",
            );
            return;
        }
        total_panes += panes;
        let layout_json = match serde_json::to_string(&layout) {
            Ok(layout) => layout,
            Err(error) => {
                preserve_existing_workspace_with_ai(
                    path,
                    ai_generation,
                    ai_snapshot,
                    &format!("a pane layout could not be serialized: {error}"),
                );
                return;
            }
        };

        let line = format!(
            "tab={}\t{}",
            escape_tab_state(&label_text),
            escape_tab_state(&layout_json)
        );
        lines.push(line);
    }

    if window_state_payload_len(&lines).is_none_or(|length| length > MAX_WORKSPACE_STATE_BYTES) {
        preserve_existing_workspace_with_ai(
            path,
            ai_generation,
            ai_snapshot,
            &format!("tabs and panes exceed the {MAX_WORKSPACE_STATE_BYTES}-byte workspace limit"),
        );
        return;
    }

    let mut has_ai_line = false;
    let mut durable_ai_snapshot = None;
    let mut durable_ai_estimated_bytes = 0usize;
    if let Some(snapshot) = ai_snapshot.as_ref() {
        match compact_ai_conversation_for_window(
            snapshot,
            &lines,
            MAX_WORKSPACE_STATE_BYTES,
            MAX_WINDOW_STATE_BYTES,
        ) {
            Some((line, compacted_snapshot, compacted)) => {
                if compacted {
                    log::warn!(
                        "Compacted older AI chat content to fit the complete window snapshot"
                    );
                }
                let insertion = usize::from(
                    lines
                        .first()
                        .is_some_and(|line| line.starts_with("current_page=")),
                );
                // The durable snapshot owns the same bounded text represented
                // by this serialized line. Charge twice its encoded size to
                // conservatively cover Vec/String container storage as well as
                // the final payload handed to the worker below.
                durable_ai_estimated_bytes = line.len().saturating_mul(2);
                lines.insert(insertion, line);
                has_ai_line = true;
                durable_ai_snapshot = Some(compacted_snapshot);
            }
            None => {
                log::error!(
                    "Refusing to replace the window snapshot because valid AI chat metadata cannot fit its reserved budget"
                );
                return;
            }
        }
    }

    let payload_limit = if has_ai_line {
        MAX_WINDOW_STATE_BYTES
    } else {
        MAX_WORKSPACE_STATE_BYTES
    };
    let Some(payload) = bounded_window_state_payload(&lines, payload_limit) else {
        log::error!(
            "Refusing to replace the window snapshot because its measured payload exceeds the {} byte limit",
            payload_limit
        );
        return;
    };
    let estimated_bytes = payload
        .capacity()
        .saturating_add(durable_ai_estimated_bytes);

    // GTK traversal ends here. Directory creation, write, fsync and atomic
    // replacement run on the single bounded persistence worker. Repeated
    // autosaves for this window replace an older pending snapshot.
    let key = PersistenceKey::for_path("window-state", &path);
    let path_for_job = path.clone();
    if let Err(error) =
        persistence::enqueue_weighted(key, "Save window session", estimated_bytes, move || {
            ensure_window_state_writable()?;
            if let Some(parent) = path_for_job.parent() {
                ensure_private_directory(parent)?;
            }
            atomic_write_private_file(&path_for_job, payload.as_bytes())?;
            commit_ai_conversation_snapshot(ai_generation, durable_ai_snapshot);
            log::info!(
                "Successfully saved tabs state to {}",
                path_for_job.display()
            );
            Ok(())
        })
    {
        log::error!("Could not queue window session save: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pane_persistence_keeps_raw_widget_search_in_legacy_oracles_only() {
        let source = include_str!("state.rs")
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        let leaf = source
            .split_once("fn serialize_pane_layout_with_tab_state(")
            .unwrap()
            .1
            .split_once("pub fn escape_tab_state(")
            .unwrap()
            .0;
        assert!(leaf.contains("#[cfg(any(test, forge_legacy_renderer))]\n        let terminal = find_first_terminal(widget);"));
        assert!(leaf.contains("#[cfg(any(test, forge_legacy_renderer))]\n        let dir = dir.or_else(|| terminal.as_ref().and_then(terminal_working_directory));"));
        assert!(leaf.contains("#[cfg(any(test, forge_legacy_renderer))]\n                let argv = argv.or_else(|| terminal.as_ref().and_then(get_restorable_commands));"));
        assert_eq!(leaf.matches("find_first_terminal(widget)").count(), 1);
        for metadata in [
            "PaneLeaf::working_directory",
            "PaneLeaf::managed_remote_session_id",
            "PaneLeaf::session_id",
            "PaneLeaf::managed_remote_name",
            "PaneLeaf::restorable_command",
        ] {
            assert!(leaf.contains(metadata), "{metadata}");
        }
    }

    #[cfg(all(forge_shared_terminal, target_os = "linux"))]
    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn typed_shared_pane_persistence_retains_identity_and_tab_metadata() {
        gtk4::init().expect("GTK display");
        let pane = crate::ui::shared_terminal::SharedPane::failed(
            &crate::config::Config::safe_defaults(),
            &["synthetic-shell".into()],
            "synthetic launch failure",
        );
        let leaf = PaneLeaf::Shared(pane);
        let widget = leaf.root_widget();
        widget.set_widget_name("tab-7");
        leaf.set_session_id("123-456");
        leaf.set_managed_remote_session_id("456-789");
        leaf.set_managed_remote_name("fixture-host");
        leaf.set_remote(true);
        leaf.attach_to(&widget);
        unsafe {
            widget.set_data("pinned", true);
        }
        let sessions = [(7, "999-000".to_owned())].into_iter().collect();
        let layout =
            serialize_pane_layout_with_tab_state(&widget, &sessions, Some(true), Some(false));
        let PaneLayout::Leaf {
            dir,
            sid,
            cwd_external,
            remote_name,
            custom_title,
            private_title,
            cmds,
            pinned,
            ..
        } = layout
        else {
            panic!("typed leaf")
        };
        assert_eq!(
            dir,
            std::env::var("HOME").unwrap_or_else(|_| "/".to_string())
        );
        assert_eq!(sid, "456-789");
        assert!(cwd_external);
        assert_eq!(remote_name.as_deref(), Some("fixture-host"));
        assert_eq!(custom_title, Some(true));
        assert_eq!(private_title, Some(false));
        assert!(cmds.is_none());
        assert_eq!(pinned, Some(true));
    }
    #[test]
    fn unavailable_window_root_remains_unavailable_without_filesystem_work() {
        let slot = OnceLock::new();
        let first =
            resolve_window_state_paths(&slot, || Err(crate::config::config_root_unavailable()));
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(slot.get().is_some_and(Option::is_none));
        let later = resolve_window_state_paths(&slot, || {
            panic!("unavailable storage must not be retried against a new directory")
        });
        assert_eq!(later.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn pruned_snapshot_tabs_keep_interactive_order_and_remap_active() {
        // No task tabs: the selection is the identity.
        assert_eq!(
            pruned_snapshot_tabs(&[false, false, false], 2),
            (vec![0, 1, 2], 2)
        );
        // A task tab in the middle is dropped; later tabs shift down.
        assert_eq!(
            pruned_snapshot_tabs(&[false, true, false, false], 3),
            (vec![0, 2, 3], 2)
        );
        // Leading task tab: everything shifts and the active tab follows.
        assert_eq!(
            pruned_snapshot_tabs(&[true, false, false], 2),
            (vec![1, 2], 1)
        );
    }

    #[test]
    fn pruned_snapshot_tabs_fall_back_when_active_was_pruned() {
        // The active tab itself holds a task terminal: fall back to the first
        // survivor rather than pointing past the kept list.
        assert_eq!(
            pruned_snapshot_tabs(&[false, true, false], 1),
            (vec![0, 2], 0)
        );
        // Everything is a task tab: nothing survives and the snapshot becomes
        // the explicit empty tombstone the restore path already understands.
        assert_eq!(pruned_snapshot_tabs(&[true, true], 1), (Vec::new(), 0));
        // Degenerate empty input stays empty.
        assert_eq!(pruned_snapshot_tabs(&[], 0), (Vec::new(), 0));
    }

    fn conversation_snapshot(question: &str, answer: &str) -> crate::ai::ConversationSnapshot {
        let history = vec![
            crate::ai::Turn {
                role: crate::ai::Role::User,
                text: question.into(),
            },
            crate::ai::Turn {
                role: crate::ai::Role::Assistant,
                text: answer.into(),
            },
        ];
        crate::ai::ConversationSnapshot::from_completed_history(&history, None).unwrap()
    }

    #[test]
    fn workspace_ai_preservation_estimate_covers_all_bounded_owners() {
        let workspace_only =
            MAX_WINDOW_STATE_BYTES.saturating_mul(PRESERVED_WORKSPACE_BUFFER_OWNERS);
        assert_eq!(
            estimated_workspace_ai_preservation_bytes(false),
            workspace_only
        );
        assert_eq!(
            estimated_workspace_ai_preservation_bytes(true),
            workspace_only.saturating_add(
                crate::ai::MAX_CONVERSATION_SNAPSHOT_JSON_BYTES
                    .saturating_mul(PRESERVED_AI_JSON_EQUIVALENT_OWNERS)
            )
        );
        assert!(
            estimated_workspace_ai_preservation_bytes(true)
                <= crate::persistence::MAX_PENDING_ESTIMATED_BYTES
        );
    }

    fn temporary_state_dir(test_name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("forge-{test_name}-{}", generate_session_id()));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn test_leaf(index: usize) -> PaneLayout {
        PaneLayout::Leaf {
            dir: format!("/tmp/{index}"),
            sid: format!("sid-{index}"),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: None,
            cmds: None,
            pinned: None,
        }
    }

    fn deep_test_layout(leaves: usize) -> PaneLayout {
        let mut layout = test_leaf(0);
        for index in 1..leaves {
            layout = PaneLayout::Split {
                orientation: 'h',
                position: 100,
                start: Box::new(layout),
                end: Box::new(test_leaf(index)),
            };
        }
        layout
    }

    fn wide_test_layout(start: usize, leaves: usize) -> PaneLayout {
        if leaves == 1 {
            return test_leaf(start);
        }
        let left = leaves / 2;
        PaneLayout::Split {
            orientation: 'v',
            position: 100,
            start: Box::new(wide_test_layout(start, left)),
            end: Box::new(wide_test_layout(start + left, leaves - left)),
        }
    }

    fn layout_tab_line(name: &str, layout: &PaneLayout) -> String {
        format!(
            "tab={name}\t{}",
            escape_tab_state(&serde_json::to_string(layout).unwrap())
        )
    }

    fn restored_test_sid(input: &str) -> String {
        let mut layout = test_leaf(0);
        let PaneLayout::Leaf { sid, .. } = &mut layout else {
            unreachable!("test_leaf always returns a leaf")
        };
        *sid = input.to_string();
        let (_, tabs) = parse_tabs_state(&layout_tab_line("sid", &layout));
        let PaneLayout::Leaf { sid, .. } = &tabs[0].1 else {
            panic!("expected a leaf")
        };
        sid.clone()
    }

    #[test]
    fn parses_snapshot_owner_pid() {
        assert_eq!(
            snapshot_owner_pid(Path::new("window-123-456.active")),
            Some(123)
        );
        assert_eq!(
            snapshot_owner_start_ticks(Path::new("window-123-456-789.active")),
            Some(456)
        );
        assert_eq!(
            snapshot_owner_start_ticks(Path::new("window-123-789.active")),
            None,
            "legacy pid-wallclock names have no reuse-proof owner token"
        );
        assert_eq!(snapshot_owner_pid(Path::new("other.active")), None);
    }

    #[test]
    fn parses_process_start_ticks_after_a_tricky_comm_field() {
        let mut stat = "77 (worker ) name) S".to_string();
        for _ in 0..18 {
            stat.push_str(" 0");
        }
        stat.push_str(" 4242 0 0");
        assert_eq!(parse_process_start_ticks(&stat), Some(4242));
        assert!(process_start_ticks_result(std::process::id() as i32).is_ok());
    }

    /// Snapshot recovery reclaims a file only from a window process that is
    /// definitely gone. The probe reads `/proc` and never signals: this pid
    /// belongs to another window, not to a child of this process.
    #[test]
    fn snapshot_recovery_only_reclaims_a_vanished_owner() {
        assert!(snapshot_owner_is_running(std::process::id() as i32));
        // Ill-formed owners parsed out of a file name must not read as alive.
        assert!(!snapshot_owner_is_running(0));
        assert!(!snapshot_owner_is_running(-1));

        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn test child");
        let pid = child.id() as i32;
        child.wait().expect("reap test child");
        assert!(
            !snapshot_owner_is_running(pid),
            "a reaped process must read as gone so its snapshot can be recovered"
        );
    }

    #[test]
    fn snapshot_recovery_distinguishes_a_reused_live_pid() {
        let directory = temporary_state_dir("pid-reuse-owner-token");
        let pid = std::process::id() as i32;
        let actual_start = process_start_ticks_result(pid).expect("current process start token");
        let different_start = actual_start.checked_add(1).unwrap_or(actual_start - 1);

        let current = directory.join(format!("window-{pid}-{actual_start}-1.active"));
        let reused = directory.join(format!("window-{pid}-{different_start}-2.active"));
        let legacy = directory.join(format!("window-{pid}-3.active"));
        fs::write(&current, "current").unwrap();
        fs::write(&reused, "reused").unwrap();
        fs::write(&legacy, "legacy").unwrap();

        recover_stale_active_snapshots(&directory);

        assert!(
            current.exists(),
            "matching live owner token must be retained"
        );
        assert!(
            legacy.exists(),
            "legacy live-PID snapshots stay conservative"
        );
        assert!(!reused.exists(), "mismatched start token is stale");
        assert_eq!(
            fs::read_to_string(reused.with_extension(READY_STATE_EXTENSION)).unwrap(),
            "reused"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    fn choice_paths(directory: &Path, owner: u32) -> WindowStatePaths {
        WindowStatePaths {
            directory: directory.into(),
            active: directory.join(format!("window-{owner}-1.active")),
            ready: directory.join(format!("window-{owner}-1.state")),
        }
    }

    #[test]
    fn saved_window_inventory_is_read_only_ordered_and_payload_free() {
        use std::os::unix::fs::symlink;
        let root = temporary_state_dir("inventory");
        let dir = root.join("windows");
        assert!(saved_windows_in(&dir, 8).unwrap().is_empty());
        assert!(!dir.exists());
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let first = dir.join("window-4-2-6.state");
        let last = dir.join("window-3-5.state");
        for (path, instant) in [(&first, 100), (&last, 50)] {
            fs::write(path, "tab=/private/place").unwrap();
            File::open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(instant))
                .unwrap();
        }
        fs::write(dir.join("window-3-4.active"), "live").unwrap();
        fs::write(dir.join("window-9-8.active.corrupt-1-2-3"), "backup").unwrap();
        fs::write(dir.join("notes.state"), "other").unwrap();
        symlink(&first, dir.join("window-1-2.state")).unwrap();
        fs::hard_link(dir.join("notes.state"), dir.join("window-11-22.state")).unwrap();
        assert!(saved_windows_in(&dir, 6).is_err());
        let entries = saved_windows_in(&dir, 7).unwrap();
        assert_eq!(
            serde_json::to_value(&entries).unwrap(),
            serde_json::json!([
                {"id":"4-2-6","modified_unix_seconds":100,"size_bytes":18},
                {"id":"3-5","modified_unix_seconds":50,"size_bytes":18},
            ])
        );
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o755);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 7);
        let alias = root.join("alias");
        symlink(&dir, &alias).unwrap();
        assert!(saved_windows_in(&alias, 10).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn window_inspection_is_private_and_matches_the_claimed_layout() {
        let dir = temporary_state_dir("inspect");
        let id = SavedWindowId::parse("1-2").unwrap();
        let source = id.ready_path(&dir);
        let split = PaneLayout::Split {
            orientation: 'h',
            position: 100,
            start: Box::new(test_leaf(1)),
            end: Box::new(test_leaf(2)),
        };
        let contents = format!(
            "current_page=2\ntab=/private\ntab=bad\t{{}}\ntab=secret\t{}\nai_conversation=bad\n",
            escape_tab_state(&serde_json::to_string(&split).unwrap())
        );
        fs::write(&source, &contents).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        let before = snapshot_stamp(&fs::metadata(&source).unwrap());
        let report = inspect_saved_window_in(&dir, &id).unwrap();
        assert_eq!(report.tabs[0].to_string(), "pane");
        assert_eq!(report.tabs[1].to_string(), "columns(pane, pane)");
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::json!({
                "restorable":true, "panes_per_tab":[1,2], "selected_tab":2,
                "omitted_layouts":true, "conversation":"rejected"
            })
        );
        assert_eq!(snapshot_stamp(&fs::metadata(&source).unwrap()), before);
        assert_eq!(fs::read_to_string(&source).unwrap(), contents);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let chosen = claim_selected_window(&choice_paths(&dir, 15), &id, None, None).unwrap();
        assert_eq!(chosen.layout.current_page, Some(1));
        assert_eq!(chosen.layout.tabs.len(), 2);
        assert!(inspect_saved_window_in(&dir, &id).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn selected_starting_tab_uses_surviving_order_and_never_claims_an_invalid_choice() {
        let dir = temporary_state_dir("start-tab");
        let id = SavedWindowId::parse("3-4-5").unwrap();
        let paths = choice_paths(&dir, 28);
        let source = id.ready_path(&dir);
        let original = "current_page=0\ntab=/one\ntab=bad\t{}\ntab=/two\n";
        fs::write(&source, original).unwrap();
        let report = inspect_saved_window_in(&dir, &id).unwrap();
        let review = Some(OsStr::new(&report.revision));
        assert_eq!(report.tabs, [PaneShape::Pane, PaneShape::Pane]);
        assert!(report.omitted_layouts);
        for n in [3, u32::MAX] {
            let result = claim_selected_window(&paths, &id, NonZeroU32::new(n), review);
            assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read_to_string(&source).unwrap(), original);
            assert!(!paths.active.exists());
        }
        let chosen = claim_selected_window(&paths, &id, NonZeroU32::new(2), review).unwrap();
        assert_eq!(chosen.layout.current_page, Some(1));
        assert_eq!(chosen.layout.tabs.len(), 2);
        assert_eq!(fs::read_to_string(&paths.active).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_replacement_under_the_same_id_requires_another_inspection() {
        let dir = temporary_state_dir("review-changed");
        let id = SavedWindowId::parse("7-8").unwrap();
        let source = id.ready_path(&dir);
        let paths = choice_paths(&dir, 31);
        fs::write(&source, "tab=/one").unwrap();
        let report = inspect_saved_window_in(&dir, &id).unwrap();
        let replacement = dir.join("replacement");
        let stale = Some(OsStr::new(&report.revision));
        assert!(open_restore_candidate(&source, &id, stale).is_ok());
        fs::write(&replacement, "tab=/two").unwrap();
        fs::rename(&replacement, &source).unwrap();
        assert!(open_restore_candidate(&source, &id, stale).is_err());
        assert!(claim_selected_window(&paths, &id, None, stale).is_err());
        assert!(!paths.active.exists());
        assert_eq!(fs::read_to_string(&source).unwrap(), "tab=/two");
        let fresh = inspect_saved_window_in(&dir, &id).unwrap();
        assert!(
            claim_selected_window(&paths, &id, None, Some(OsStr::new(&fresh.revision))).is_ok()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn conversation_only_inspection_distinguishes_empty_rejected_and_ready() {
        let dir = temporary_state_dir("inspect-chat");
        let id = SavedWindowId::parse("10-20-30").unwrap();
        let source = id.ready_path(&dir);
        let snapshot = conversation_snapshot("private", "answer");
        let valid = ai_conversation_state_line(&snapshot).unwrap();
        for (line, state, restorable) in [
            ("", "absent", false),
            ("ai_conversation=invalid", "rejected", false),
            (valid.as_str(), "ready", true),
        ] {
            fs::write(&source, format!("current_page=99\n{line}\n")).unwrap();
            let report = inspect_saved_window_in(&dir, &id).unwrap();
            assert_eq!(report.conversation, state);
            assert_eq!(report.restorable, restorable);
            assert!(report.tabs.is_empty());
            assert_eq!(report.selected_tab, None);
            assert!(!serde_json::to_string(&report).unwrap().contains("private"));
        }
        let paths = choice_paths(&dir, 51);
        assert!(claim_selected_window(&paths, &id, NonZeroU32::new(1), None).is_err());
        assert!(source.exists());
        assert!(!paths.active.exists());
        let claimed = claim_selected_window(&paths, &id, None, None).unwrap();
        assert_eq!(claimed.conversation.snapshot(), Some(snapshot));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_window_claim_is_exclusive_and_never_falls_back() {
        let directory = temporary_state_dir("claim-explicit");
        let selected = directory.join("window-1-2.state");
        let other = directory.join("window-8-9-10.state");
        fs::write(&selected, "tab=/chosen").unwrap();
        fs::write(&other, "tab=/other").unwrap();
        let id = SavedWindowId::parse("1-2").unwrap();
        let barrier = std::sync::Barrier::new(2);
        let successes = std::thread::scope(|scope| {
            let launch = |owner| {
                let paths = choice_paths(&directory, owner);
                barrier.wait();
                let result = claim_selected_window(&paths, &id, None, None);
                if let Ok(decoded) = result {
                    assert_eq!(decoded.layout.tabs.len(), 1);
                    assert!(
                        matches!(&decoded.layout.tabs[0].1, PaneLayout::Leaf {dir, ..} if dir == "/chosen")
                    );
                    assert_eq!(fs::read_to_string(paths.active).unwrap(), "tab=/chosen");
                    true
                } else {
                    assert!(!paths.active.exists());
                    false
                }
            };
            let contender = scope.spawn(move || launch(21));
            usize::from(launch(22)) + usize::from(contender.join().unwrap())
        });
        assert_eq!(successes, 1);
        assert!(!selected.exists());
        assert!(claim_selected_window(&choice_paths(&directory, 23), &id, None, None).is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "tab=/other");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_or_unavailable_window_selection_preserves_the_originals() {
        for bad in [
            "",
            "../1-2",
            "3-4.state",
            "1-2.active",
            "1--2",
            "-2",
            "1-2-3-4",
            "１-2",
        ] {
            assert!(SavedWindowId::parse(bad).is_none(), "{bad}");
        }
        let directory = temporary_state_dir("invalid-selection");
        let paths = choice_paths(&directory, 21);
        let id = SavedWindowId::parse("1-2-3").unwrap();
        let source = directory.join("window-1-2-3.state");
        for bytes in [b"".as_slice(), b"\xff", b"tab=name\t{\"broken\":"] {
            fs::write(&source, bytes).unwrap();
            assert!(claim_selected_window(&paths, &id, None, None).is_err());
            assert_eq!(fs::read(&source).unwrap(), bytes);
            assert!(!paths.active.exists());
        }
        fs::remove_file(&source).unwrap();
        let other = directory.join("window-77-888.active");
        fs::write(&other, "tab=/live").unwrap();
        std::os::unix::fs::symlink(&other, &source).unwrap();
        assert!(claim_selected_window(&paths, &id, None, None).is_err());
        fs::remove_file(&source).unwrap();
        fs::hard_link(&other, &source).unwrap();
        assert!(claim_selected_window(&paths, &id, None, None).is_err());
        fs::remove_file(&source).unwrap();
        fs::write(&source, "tab=/saved").unwrap();
        fs::write(&paths.active, "tab=/already-active").unwrap();
        assert!(claim_selected_window(&paths, &id, None, None).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "tab=/saved");
        assert_eq!(
            fs::read_to_string(&paths.active).unwrap(),
            "tab=/already-active"
        );
        assert_eq!(fs::read_to_string(other).unwrap(), "tab=/live");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn claims_each_ready_snapshot_at_most_once() {
        let directory = temporary_state_dir("claim-ready");
        fs::write(directory.join("window-1-1.state"), "one").unwrap();
        fs::write(directory.join("window-2-2.state"), "two").unwrap();

        let active_one = directory.join("window-10-10.active");
        let active_two = directory.join("window-11-11.active");
        assert!(claim_ready_snapshot_in(&directory, &active_one).is_some());
        assert!(claim_ready_snapshot_in(&directory, &active_two).is_some());
        assert!(
            claim_ready_snapshot_in(&directory, &directory.join("window-12-12.active")).is_none()
        );

        let mut payloads = vec![
            fs::read_to_string(active_one).unwrap(),
            fs::read_to_string(active_two).unwrap(),
        ];
        payloads.sort();
        assert_eq!(payloads, ["one", "two"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn never_claims_an_active_window_snapshot() {
        let directory = temporary_state_dir("ignore-active");
        fs::write(directory.join("window-1-1.active"), "live").unwrap();
        let destination = directory.join("window-2-2.active");
        assert!(claim_ready_snapshot_in(&directory, &destination).is_none());
        assert!(!destination.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn claiming_and_recovery_never_overwrite_an_existing_destination() {
        let directory = temporary_state_dir("noreplace-state");
        let ready = directory.join("window-1-1.state");
        let active = directory.join("window-2-2.active");
        fs::write(&ready, "ready-last-good").unwrap();
        fs::write(&active, "active-current").unwrap();

        assert!(claim_ready_snapshot_in(&directory, &active).is_none());
        assert_eq!(fs::read_to_string(&ready).unwrap(), "ready-last-good");
        assert_eq!(fs::read_to_string(&active).unwrap(), "active-current");

        let stale = directory.join(format!("window-{}-9.active", i32::MAX));
        let collision = stale.with_extension(READY_STATE_EXTENSION);
        fs::write(&stale, "interrupted").unwrap();
        fs::write(&collision, "published").unwrap();
        recover_stale_active_snapshots(&directory);
        assert_eq!(fs::read_to_string(&stale).unwrap(), "interrupted");
        assert_eq!(fs::read_to_string(&collision).unwrap(), "published");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prunes_ready_snapshots_to_retention_limit() {
        let directory = temporary_state_dir("prune-ready");
        for index in 0..5 {
            fs::write(
                directory.join(format!("window-{index}-{index}.state")),
                index.to_string(),
            )
            .unwrap();
        }
        prune_window_snapshots_in(&directory, 2, 0, MAX_SCANNED_STATE_DIRECTORY_ENTRIES);
        assert_eq!(ready_snapshots_in(&directory).len(), 2);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn window_snapshot_order_matches_retention_even_with_timestamp_ties() {
        let directory = temporary_state_dir("snapshot-order");
        let paths = ["window-9-1.state", "window-8-2.state", "window-1-4-3.state"]
            .map(|name| directory.join(name));
        for (path, seconds) in paths.iter().zip([1, 1, 2]) {
            File::create(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                .unwrap();
        }
        let expected = [2, 0, 1].map(|index| paths[index].as_path());
        assert_eq!(ready_snapshots_in(&directory), expected);
        prune_window_snapshots_in(&directory, 2, 0, 3);
        assert_eq!(ready_snapshots_in(&directory), expected[..2]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn window_snapshot_incomplete_scan_skips_both_retention_groups() {
        let directory = temporary_state_dir("incomplete-snapshot-scan");
        let ready = directory.join("window-1-2.state");
        let active = directory.join("window-3-4.active");
        let backup = directory.join("window-5-6.active.corrupt-7-8-9");
        for path in [&ready, &active, &backup] {
            fs::write(path, "preserve").unwrap();
        }
        assert!(session_snapshot_counts_in(&directory, 2).is_err());
        prune_window_snapshots_in(&directory, 0, 0, 2);
        for path in [&ready, &active, &backup] {
            assert_eq!(fs::read(path).unwrap(), b"preserve");
        }
        assert_eq!(session_snapshot_counts_in(&directory, 3).unwrap(), (1, 1));
        prune_window_snapshots_in(&directory, 0, 0, 3);
        assert!(active.exists());
        assert!(!ready.exists() && !backup.exists());
        fs::remove_dir_all(&directory).unwrap();
        assert_eq!(session_snapshot_counts_in(&directory, 3).unwrap(), (0, 0));
    }

    #[test]
    fn window_snapshot_scan_leaves_unrelated_and_linked_files_alone() {
        let directory = temporary_state_dir("snapshot-files");
        for name in [
            "notes.state",
            "window-bad.active",
            "log.corrupt-1-2-3",
            "window-3-2.active.corrupt-custom",
            "window-7-8.state",
        ] {
            fs::write(directory.join(name), "keep").unwrap();
        }
        let original = directory.join("window-7-8.state");
        fs::hard_link(&original, directory.join("window-2-1.state")).unwrap();
        std::os::unix::fs::symlink(&original, directory.join("window-5-6.active")).unwrap();
        assert_eq!(session_snapshot_counts_in(&directory, 7).unwrap(), (0, 0));
        assert!(ready_snapshots_in(&directory).is_empty());
        prune_window_snapshots_in(&directory, 0, 0, 7);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 7);
        assert!(session_snapshot_counts_in(&original, 1).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn window_snapshot_retention_skips_a_replaced_entry() {
        let directory = temporary_state_dir("snapshot-replacement");
        let path = directory.join("window-1-2.state");
        fs::write(&path, "old").unwrap();
        let stamp = snapshot_stamp(&fs::symlink_metadata(&path).unwrap());
        let replacement = directory.join("new");
        fs::write(&replacement, "new").unwrap();
        fs::rename(replacement, &path).unwrap();
        prune_unchanged_snapshot(&path, stamp);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn private_state_storage_uses_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = temporary_state_dir("private-permissions");
        let directory = root.join("windows");
        let snapshot = directory.join("window-1-1.active");
        atomic_write_private_file(&snapshot, b"state").unwrap();

        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&snapshot).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ai_conversation_line_round_trips_without_becoming_a_tab() {
        let snapshot = conversation_snapshot("为什么？\n第二行", "因为 C:\\tmp");
        let line = ai_conversation_state_line(&snapshot).unwrap();
        let contents = format!("current_page=0\n{line}\ntab=/tmp\n");

        assert_eq!(parse_ai_conversation(&contents).snapshot(), Some(snapshot));
        let (current_page, tabs) = parse_tabs_state(&contents);
        assert_eq!(current_page, Some(0));
        assert_eq!(tabs.len(), 1);
    }

    #[test]
    fn restore_limits_many_tabs_before_any_spawn() {
        let contents = (0..(MAX_RESTORED_TABS + 20))
            .map(|index| format!("/tmp/tab-{index}"))
            .collect::<Vec<_>>()
            .join("\n");

        let (_, tabs) = parse_tabs_state(&contents);
        assert_eq!(tabs.len(), MAX_RESTORED_TABS);
        assert_eq!(
            tabs.iter()
                .filter_map(|(_, layout)| pane_layout_leaf_count_bounded(layout, usize::MAX))
                .sum::<usize>(),
            MAX_RESTORED_TABS
        );
    }

    #[test]
    fn restore_limits_discard_deep_and_wide_splits_and_cap_total_panes() {
        let deep = deep_test_layout(MAX_RESTORED_PANES_PER_TAB + 1);
        let wide = wide_test_layout(100, MAX_RESTORED_PANES_PER_TAB + 1);
        let full = wide_test_layout(200, MAX_RESTORED_PANES_PER_TAB);
        let mut lines = vec![
            layout_tab_line("deep", &deep),
            layout_tab_line("wide", &wide),
        ];
        for index in 0..5 {
            lines.push(layout_tab_line(&format!("full-{index}"), &full));
        }

        let (_, tabs) = parse_tabs_state(&lines.join("\n"));
        assert_eq!(tabs.len(), 4);
        assert_eq!(
            tabs.iter()
                .map(|(_, layout)| pane_layout_leaf_count_bounded(layout, usize::MAX).unwrap())
                .sum::<usize>(),
            MAX_RESTORED_PANES_TOTAL
        );
        assert!(tabs.iter().all(|(name, _)| name
            .as_deref()
            .is_some_and(|name| name.starts_with("full-"))));
    }

    #[test]
    fn window_headroom_compacts_chat_payload_without_dropping_metadata() {
        let snapshot = conversation_snapshot(&"q".repeat(4096), &"a".repeat(4096));
        let mut base_lines = vec!["current_page=0".to_string(), "tab=/tmp".to_string()];
        let base_len = base_lines.iter().map(String::len).sum::<usize>() + base_lines.len();
        let max_bytes = base_len + 512;

        let (line, compacted, changed) =
            compact_ai_conversation_for_window(&snapshot, &base_lines, base_len, max_bytes)
                .unwrap();
        assert!(changed);
        assert_eq!(compacted.chats().len(), 1);
        assert!(compacted.active_chat().unwrap().turns().is_empty());
        assert!(compacted.active_chat().unwrap().history_truncated());

        base_lines.insert(1, line.clone());
        let payload = base_lines.join("\n") + "\n";
        assert!(payload.len() <= max_bytes);
        assert_eq!(parse_ai_conversation(&line).snapshot(), Some(compacted));
    }

    #[test]
    fn metadata_reserve_keeps_fifty_worst_case_chat_rows() {
        let first_id = u64::MAX - (crate::ai::MAX_PERSISTED_CHATS as u64 - 1);
        let title = "\\".repeat(80);
        let draft = "d".repeat(64 * 1024);
        let chats: Vec<_> = (0..crate::ai::MAX_PERSISTED_CHATS)
            .map(|offset| {
                crate::ai::ChatSnapshot::from_completed_history(
                    first_id + offset as u64,
                    &title,
                    offset % 2 == 0,
                    &[],
                    None,
                    &draft,
                )
            })
            .collect();
        let snapshot = crate::ai::ConversationSnapshot::from_chats(u64::MAX, chats).unwrap();
        let workspace_limit = 1024;
        let mut base_lines = vec!["x".repeat(workspace_limit - 1)];

        let (line, compacted, changed) = compact_ai_conversation_for_window(
            &snapshot,
            &base_lines,
            workspace_limit,
            workspace_limit + MAX_AI_METADATA_RESERVE_BYTES,
        )
        .unwrap();
        assert!(changed);
        assert_eq!(compacted.active_chat_id(), u64::MAX);
        assert_eq!(compacted.chats().len(), crate::ai::MAX_PERSISTED_CHATS);
        assert!(compacted.chats().iter().all(|chat| chat.title() == title));
        assert!(compacted.chats().iter().all(|chat| chat.draft().is_empty()));
        assert!(compacted
            .chats()
            .iter()
            .all(crate::ai::ChatSnapshot::history_truncated));

        base_lines.push(line);
        assert!(
            (base_lines.join("\n") + "\n").len() <= workspace_limit + MAX_AI_METADATA_RESERVE_BYTES
        );

        let oversized_base = vec!["x".repeat(workspace_limit)];
        assert!(compact_ai_conversation_for_window(
            &snapshot,
            &oversized_base,
            workspace_limit,
            workspace_limit + MAX_AI_METADATA_RESERVE_BYTES,
        )
        .is_none());
    }

    #[test]
    fn invalid_ai_payload_does_not_prevent_tab_recovery() {
        let contents = concat!(
            "ai_conversation={not-json}\n",
            "current_page=0\n",
            "tab=Terminal 1\t/tmp\t123-456\n"
        );

        assert_eq!(
            parse_ai_conversation(contents),
            AiConversationLine::Rejected
        );
        let (current_page, tabs) = parse_tabs_state(contents);
        assert_eq!(current_page, Some(0));
        assert_eq!(tabs.len(), 1);
    }

    #[test]
    fn duplicate_or_future_ai_payload_is_ignored() {
        let snapshot = conversation_snapshot("q", "a");
        let line = ai_conversation_state_line(&snapshot).unwrap();
        assert_eq!(
            parse_ai_conversation(&format!("{line}\n{line}\n")),
            AiConversationLine::Rejected
        );

        let future = r#"ai_conversation={"version":3,"active_chat_id":1,"chats":[]}"#;
        assert_eq!(parse_ai_conversation(future), AiConversationLine::Rejected);
    }

    #[test]
    fn invalid_structured_layouts_are_preserved_instead_of_becoming_cwds() {
        for data in [
            r#"{"type":"leaf","dir":"/work","sid":"1-2""#,
            r#"{"type":"future-layout","dir":"/work","sid":"1-2"}"#,
            r#"{"type":"leaf","dir":"/work","sid":7}"#,
            r#"  {"type":"leaf","dir":"/work"}"#,
            "{}",
            "{",
        ] {
            let contents = format!("tab=broken\t{}\n", escape_tab_state(data));
            let parsed = parse_tabs_state_for_restore(&contents);
            assert!(
                parsed.tabs.is_empty(),
                "restored invalid layout as cwd: {data}"
            );
            assert!(parsed.omitted_layouts, "source must remain recoverable");
        }
    }

    #[test]
    fn malformed_layouts_do_not_shift_selection_or_break_legacy_paths() {
        let contents = concat!(
            "current_page=2\n",
            "tab=before\t/tmp/before\n",
            "tab=broken\t{\"type\":\"future-layout\"}\n",
            "tab=after\t/tmp/{project}\n",
        );
        let parsed = parse_tabs_state_for_restore(contents);
        assert!(parsed.omitted_layouts);
        assert_eq!(parsed.current_page, Some(1));
        assert_eq!(parsed.tabs.len(), 2);
        let PaneLayout::Leaf { dir, .. } = &parsed.tabs[1].1 else {
            panic!("expected a legacy leaf");
        };
        assert_eq!(dir, "/tmp/{project}");

        for (contents, expected_page) in [
            ("current_page=0\ntab=broken\t{}\ntab=ok\t/tmp/ok\n", 0),
            (
                "current_page=2\ntab=one\t/tmp/one\ntab=two\t/tmp/two\ntab=broken\t{}\n",
                1,
            ),
        ] {
            let parsed = parse_tabs_state_for_restore(contents);
            assert!(parsed.omitted_layouts);
            assert_eq!(parsed.current_page, Some(expected_page));
        }
        let all_invalid = parse_tabs_state_for_restore("current_page=1\ntab=one\t{}\ntab=two\t{\n");
        assert!(all_invalid.omitted_layouts);
        assert!(all_invalid.tabs.is_empty());
    }

    #[test]
    fn omitted_layout_tracking_preserves_legacy_paths_and_late_metadata() {
        let legacy = parse_tabs_state_for_restore("tab=literal\t{legacy-path}\n");
        assert_eq!(legacy.tabs.len(), 1);
        assert!(!legacy.omitted_layouts);
        let mut document = (0..MAX_RESTORED_TABS)
            .map(|index| layout_tab_line(&format!("tab-{index}"), &test_leaf(index)))
            .collect::<Vec<_>>()
            .join("\n");
        document.push_str("\n\ncurrent_page=31\nai_conversation=handled-separately\n");
        let parsed = parse_tabs_state_for_restore(&document);
        assert_eq!(parsed.current_page, Some(31));
        assert_eq!(parsed.tabs.len(), MAX_RESTORED_TABS);
        assert!(!parsed.omitted_layouts);
        document.push_str("/another-legacy-tab\n");
        assert!(parse_tabs_state_for_restore(&document).omitted_layouts);
    }

    fn flush_window_fixture_worker(active: &Path) {
        let (tx, rx) = std::sync::mpsc::channel();
        persistence::enqueue(
            PersistenceKey::unique_for_path("fixture-barrier", active),
            "fixture barrier",
            move || {
                tx.send(()).unwrap();
                Ok(())
            },
        )
        .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }

    fn hold_window_fixture_worker(active: &Path) -> std::sync::mpsc::Sender<()> {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        persistence::enqueue(
            PersistenceKey::unique_for_path("fixture-blocker", active),
            "fixture blocker",
            move || {
                started_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(())
            },
        )
        .unwrap();
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        release_tx
    }

    #[test]
    #[ignore = "requires an isolated GTK display and process-local window state"]
    fn failed_quarantine_blocks_the_real_window_autosave() {
        gtk4::init().expect("GTK display");
        let directory = temporary_state_dir("failed-quarantine-autosave");
        // Normal atomic-write temporary names fit NAME_MAX, but the longer
        // recovery suffix cannot. This is a real private-fixture I/O failure;
        // no permission changes, full disk, or external file are needed.
        let target_len = 255 - (format!(".tmp.{}.0", std::process::id()).len() + 1);
        let prefix = format!("window-{}-", generate_window_state_id());
        let name = format!(
            "{prefix}{}.active",
            "x".repeat(target_len - prefix.len() - 7)
        );
        let active = directory.join(name);
        WINDOW_STATE_PATHS
            .set(Some(WindowStatePaths {
                directory: directory.clone(),
                active: active.clone(),
                ready: active.with_extension(READY_STATE_EXTENSION),
            }))
            .expect("isolated process owns its window state");
        let original = b"ai_conversation={\"version\":9999}\ntab=/tmp\n";
        atomic_write_private_file(&active, original).unwrap();
        let failure = snapshot_file::quarantine_corrupt(&active).unwrap_err();
        assert_eq!(failure.raw_os_error(), Some(nix::libc::ENAMETOOLONG));
        assert_eq!(fs::read(&active).unwrap(), original);
        let (_, tabs) = load_tabs_state();
        assert_eq!(tabs.len(), 1);
        let notebook = Notebook::new();
        notebook.append_page(&Terminal::new(), Some(&Label::new(Some("live"))));
        save_tabs_state(&notebook, &HashMap::new());
        let (tx, rx) = std::sync::mpsc::channel();
        persistence::enqueue(
            PersistenceKey::unique_for_path("fixture-barrier", &active),
            "fixture barrier",
            move || {
                tx.send(()).unwrap();
                Ok(())
            },
        )
        .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let preserved = fs::read(&active).unwrap() == original;
        let failures = persistence::drain_failures();
        eprintln!(
            "quarantine_errno={} preserved_original={preserved} write_failures={}",
            nix::libc::ENAMETOOLONG,
            failures.len()
        );
        assert!(
            preserved,
            "failed quarantine must not authorize replacement"
        );
        assert!(failures
            .iter()
            .any(|failure| failure.operation == "Save window session"));
        finalize_tabs_state();
        flush_window_fixture_worker(&active);
        assert_eq!(fs::read(&active).unwrap(), original);
        assert!(!active.with_extension(READY_STATE_EXTENSION).exists());

        for preserve_existing in [false, true] {
            // Only an actual successful load can re-enable the path. A save
            // already queued when another restore fails must recheck authority.
            atomic_write_private_file(&active, b"tab=/tmp\n").unwrap();
            assert_eq!(load_tabs_state().1.len(), 1);
            save_tabs_state(&notebook, &HashMap::new());
            flush_window_fixture_worker(&active);
            assert!(persistence::drain_failures().is_empty());
            let release = hold_window_fixture_worker(&active);
            if preserve_existing {
                let too_many = Notebook::new();
                for _ in 0..MAX_RESTORED_TABS + 1 {
                    too_many.append_page(&Terminal::new(), None::<&Label>);
                }
                save_tabs_state(&too_many, &HashMap::new());
            } else {
                save_tabs_state(&notebook, &HashMap::new());
            }
            atomic_write_private_file(&active, original).unwrap();
            assert_eq!(load_tabs_state().1.len(), 1);
            release.send(()).unwrap();
            flush_window_fixture_worker(&active);
            assert_eq!(fs::read(&active).unwrap(), original);
            assert!(persistence::drain_failures()
                .iter()
                .any(|failure| failure.operation == "Save window session"));
        }
        let unreadable = [0xff, 0xfe];
        atomic_write_private_file(&active, &unreadable).unwrap();
        assert!(load_tabs_state().1.is_empty());
        save_tabs_state(&notebook, &HashMap::new());
        flush_window_fixture_worker(&active);
        assert_eq!(fs::read(&active).unwrap(), unreadable);
        // Return to the original fixture before exercising actual missing-file
        // recovery, keeping the final backup assertion byte-exact.
        atomic_write_private_file(&active, original).unwrap();
        load_tabs_state();
        let backup = directory.join("preserved-original");
        fs::rename(&active, &backup).unwrap();
        assert!(load_tabs_state().1.is_empty());
        save_tabs_state(&notebook, &HashMap::new());
        flush_window_fixture_worker(&active);
        assert!(persistence::drain_failures().is_empty());
        assert_ne!(fs::read(&active).unwrap(), original);
        finalize_tabs_state();
        flush_window_fixture_worker(&active);
        assert!(!active.exists());
        assert!(active.with_extension(READY_STATE_EXTENSION).is_file());
        assert_eq!(fs::read(backup).unwrap(), original);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    #[ignore = "requires an isolated GTK display and process-local window state"]
    fn rejected_window_layouts_survive_the_first_real_autosave() {
        gtk4::init().expect("GTK display");
        let directory = temporary_state_dir("rejected-layout-autosave");
        let active = directory.join(format!("window-{}.active", generate_window_state_id()));
        WINDOW_STATE_PATHS
            .set(Some(WindowStatePaths {
                directory: directory.clone(),
                active: active.clone(),
                ready: active.with_extension(READY_STATE_EXTENSION),
            }))
            .expect("isolated process owns its window state");
        let too_wide = layout_tab_line(
            "recoverable wide layout",
            &wide_test_layout(0, MAX_RESTORED_PANES_PER_TAB + 1),
        );
        let too_many = (0..MAX_RESTORED_TABS + 1)
            .map(|index| layout_tab_line(&format!("tab-{index}"), &test_leaf(index)))
            .collect::<Vec<_>>()
            .join("\n");
        let mixed = format!("ai_conversation={{\"version\":9999}}\n{too_wide}");
        let cases = [
            ("empty", "current_page=0\n".to_string(), 0, false),
            ("legacy", "/tmp\n".to_string(), 1, false),
            ("all-rejected", too_wide, 0, true),
            ("tabs-and-ai-rejected", mixed, 0, true),
            ("partial", too_many, MAX_RESTORED_TABS, true),
        ];
        let mut results = Vec::new();
        for (name, original, expected_tabs, preserve) in cases {
            let recovery_count_before = fs::read_dir(&directory)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| is_quarantined_snapshot(&entry.path()))
                .count();
            atomic_write_private_file(&active, original.as_bytes()).unwrap();
            let (_, tabs) = load_tabs_state();
            assert_eq!(tabs.len(), expected_tabs, "{name}");
            // Model the survivor count or the fresh fallback tab using native
            // VTE widgets without a PTY or child process. Exercise the actual
            // autosave entry point that follows startup restoration.
            let notebook = Notebook::new();
            for index in 0..expected_tabs.max(1) {
                notebook.append_page(
                    &Terminal::new(),
                    Some(&Label::new(Some(&format!("restored-{index}")))),
                );
            }
            save_tabs_state(&notebook, &HashMap::new());
            let (tx, rx) = std::sync::mpsc::channel();
            persistence::enqueue(
                PersistenceKey::unique_for_path("fixture-barrier", &active),
                "fixture barrier",
                move || {
                    tx.send(()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert!(
                persistence::drain_failures().is_empty(),
                "{name}: autosave failed"
            );
            assert_ne!(
                fs::read(&active).unwrap(),
                original.as_bytes(),
                "{name}: actual autosave must replace the active payload"
            );
            let preserved = fs::read_dir(&directory)
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| is_quarantined_snapshot(path))
                .any(|path| fs::read(path).unwrap() == original.as_bytes());
            let recovery_count_after = fs::read_dir(&directory)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| is_quarantined_snapshot(&entry.path()))
                .count();
            assert_eq!(
                recovery_count_after - recovery_count_before,
                usize::from(preserve),
                "{name}: quarantine once"
            );
            eprintln!(
                "{name}: restored_tabs={} preserved_original={preserved}",
                tabs.len()
            );
            results.push((name, preserved == preserve));
        }
        fs::remove_dir_all(directory).unwrap();
        assert!(
            results.iter().all(|(_, matched)| *matched),
            "recovery preservation outcomes: {results:?}"
        );
    }

    /// A chat library this build cannot read is still the user's only copy, and
    /// the very next autosave replaces the claimed `.active` file with a payload
    /// carrying no `ai_conversation=` line at all. Move the bytes aside first —
    /// the same treatment an unreadable snapshot already gets.
    #[test]
    fn unusable_ai_line_is_quarantined_before_the_library_is_dropped() {
        let directory = temporary_state_dir("quarantine-ai");
        let path = directory.join("window-1.active");
        // A snapshot schema this build does not support: what a library written
        // by a newer forge looks like from here.
        let contents = concat!(
            "current_page=0\n",
            r#"ai_conversation={"version":3,"active_chat_id":1,"chats":[]}"#,
            "\ntab=Terminal 1\t/tmp\t123-456\n"
        );
        fs::write(&path, contents).unwrap();

        assert!(
            restore_ai_conversation(&path, parse_ai_conversation(contents), false)
                .snapshot
                .is_none()
        );
        assert!(
            !path.exists(),
            "the claimed snapshot must not stay where the next save overwrites it"
        );
        let quarantined: Vec<PathBuf> = fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|entry| is_quarantined_snapshot(entry))
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read_to_string(&quarantined[0]).unwrap(), contents);

        // Tab recovery is unaffected: it reads the bytes already in memory.
        let (current_page, tabs) = parse_tabs_state(contents);
        assert_eq!(current_page, Some(0));
        assert_eq!(tabs.len(), 1);

        fs::remove_dir_all(&directory).unwrap();
    }

    /// A snapshot that never had an AI line is not damage, and a valid one is
    /// not either: neither may be moved aside.
    #[test]
    fn absent_or_valid_ai_line_leaves_the_snapshot_in_place() {
        let directory = temporary_state_dir("keep-ai");
        let snapshot = conversation_snapshot("q", "a");
        let line = ai_conversation_state_line(&snapshot).unwrap();

        for (name, contents, expected) in [
            (
                "window-1.active",
                "current_page=0\ntab=Terminal 1\t/tmp\t123-456\n".to_string(),
                None,
            ),
            (
                "window-2.active",
                format!("current_page=0\n{line}\ntab=Terminal 1\t/tmp\t123-456\n"),
                Some(snapshot.clone()),
            ),
        ] {
            let path = directory.join(name);
            fs::write(&path, &contents).unwrap();
            assert_eq!(
                restore_ai_conversation(&path, parse_ai_conversation(&contents), false).snapshot,
                expected,
                "{name}"
            );
            assert!(path.exists(), "{name}");
        }

        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn stale_active_recovery_keeps_conversation_with_its_window() {
        let directory = temporary_state_dir("recover-ai");
        let snapshot = conversation_snapshot("crash question", "last complete answer");
        let line = ai_conversation_state_line(&snapshot).unwrap();
        let stale = directory.join(format!("window-{}-1.active", i32::MAX));
        fs::write(&stale, format!("{line}\ntab=/tmp\n")).unwrap();

        recover_stale_active_snapshots(&directory);
        let ready = stale.with_extension(READY_STATE_EXTENSION);
        assert!(ready.exists());
        let claimed = directory.join("window-10-10.active");
        assert!(claim_ready_snapshot_in(&directory, &claimed).is_some());
        let contents = fs::read_to_string(claimed).unwrap();
        assert_eq!(parse_ai_conversation(&contents).snapshot(), Some(snapshot));
        assert_eq!(parse_tabs_state(&contents).1.len(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_private_replace_is_durable_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let root = temporary_state_dir("atomic-replace");
        let directory = root.join("windows");
        ensure_private_directory(&directory).unwrap();
        let target = directory.join("window-1-1.active");
        atomic_write_private_file(&target, b"first").unwrap();
        atomic_write_private_file(&target, b"second").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::read_dir(&directory).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")
        }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn held_state_directory_prevents_parent_namespace_redirection() {
        let root = temporary_state_dir("parent-swap");
        let live = root.join("live");
        let displaced = root.join("displaced");
        let directory = ensure_private_directory(&live).unwrap();
        let target = live.join("window-1-1.active");

        fs::rename(&live, &displaced).unwrap();
        ensure_private_directory(&live).unwrap();
        atomic_write_private_file_in_directory(&directory, &target, b"payload").unwrap();

        assert_eq!(
            fs::read(displaced.join("window-1-1.active")).unwrap(),
            b"payload"
        );
        assert!(!live.join("window-1-1.active").exists());
        fs::remove_dir_all(root).unwrap();
    }

    /// Oversized data is kept distinct from malformed UTF-8 in diagnostics.
    #[test]
    fn bounded_reader_rejects_pathological_snapshot_before_parsing() {
        let root = temporary_state_dir("bounded-read");
        let path = root.join("oversized.state");
        let file = fs::File::create(&path).unwrap();
        file.set_len((MAX_WINDOW_STATE_BYTES + 1) as u64).unwrap();
        drop(file);

        let error = read_window_state_bounded(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_reader_rejects_symlink_hardlink_and_fifo() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;

        let root = temporary_state_dir("bounded-special-files");
        let original = root.join("original.state");
        let linked = root.join("linked.state");
        let symbolic = root.join("symbolic.state");
        let fifo = root.join("fifo.state");
        fs::write(&original, b"tab=/tmp\n").unwrap();
        fs::hard_link(&original, &linked).unwrap();
        symlink(&original, &symbolic).unwrap();
        let fifo_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_path is a live, NUL-terminated path and mkfifo retains
        // no pointer after returning.
        assert_eq!(unsafe { nix::libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);

        assert!(read_window_state_bounded(&original).is_err());
        assert!(read_window_state_bounded(&linked).is_err());
        assert!(read_window_state_bounded(&symbolic).is_err());
        assert!(read_window_state_bounded(&fifo).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_helpers_do_not_follow_file_or_parent_symlinks() {
        use std::os::unix::fs::symlink;

        let root = temporary_state_dir("private-symlinks");
        let real_parent = root.join("real-parent");
        fs::create_dir(&real_parent).unwrap();
        fs::set_permissions(&real_parent, fs::Permissions::from_mode(0o755)).unwrap();
        let parent_link = root.join("parent-link");
        symlink(&real_parent, &parent_link).unwrap();

        let result = atomic_write_private_file(&parent_link.join("window.state"), b"state");
        assert!(result.is_err());
        assert!(!real_parent.join("window.state").exists());
        assert_eq!(
            fs::metadata(&real_parent).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let target = root.join("target");
        let file_link = root.join("file-link");
        fs::write(&target, b"do not touch").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, &file_link).unwrap();
        assert!(make_file_private(&file_link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"do not touch");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_restore_preserves_original_before_fresh_autosave() {
        let directory = temporary_state_dir("partial-restore-preserve");
        let active = directory.join("window-1-1.active");
        let original = b"tab=/synthetic/one\ntab=/synthetic/two\n";
        fs::write(&active, original).unwrap();
        let writable = AtomicBool::new(true);
        assert!(preserve_incomplete_snapshot(&active, &writable));
        assert!(writable.load(Ordering::Acquire));
        let backups: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_quarantined_snapshot(path))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), original);
        atomic_write_private_file(&active, b"tab=/synthetic/survivor\n").unwrap();
        assert_eq!(fs::read(&backups[0]).unwrap(), original);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn partial_restore_preservation_failure_keeps_source_and_write_prohibition() {
        let directory = temporary_state_dir("partial-restore-preserve-failure");
        // Original NAME_MAX-sized file exists, but recovery's appended suffix
        // cannot fit. No permission changes or user files are involved.
        let active = directory.join(format!("{}.active", "x".repeat(248)));
        let original = b"tab=/synthetic/original\n";
        fs::write(&active, original).unwrap();
        let writable = AtomicBool::new(true);
        assert!(!preserve_incomplete_snapshot(&active, &writable));
        assert!(!writable.load(Ordering::Acquire));
        assert_eq!(fs::read(&active).unwrap(), original);
        let ordinary = directory.join("window-1-1.active");
        fs::write(&ordinary, original).unwrap();
        assert!(!preserve_incomplete_snapshot(&ordinary, &writable));
        assert_eq!(
            fs::read(&ordinary).unwrap(),
            original,
            "an existing prohibition is not reopened"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn partial_restore_missing_source_does_not_claim_a_backup() {
        let directory = temporary_state_dir("partial-restore-no-source");
        let active = directory.join("window-1-1.active");
        let writable = AtomicBool::new(true);
        assert!(preserve_incomplete_snapshot(&active, &writable));
        assert!(writable.load(Ordering::Acquire));
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn partial_ui_restore_is_reported_before_every_startup_autosave_hook() {
        let main = include_str!("main.rs")
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        let preserve = main
            .find("crate::state::preserve_incomplete_tabs_restore()")
            .unwrap();
        let aggregate = main
            .find("incomplete_restore |= ui.restore_pane_layout(layout, name).is_incomplete()")
            .unwrap();
        assert!(aggregate < preserve);
        for marker in [
            "ai_panel.set_persistence_callback(",
            "notebook.connect_page_added(",
            "notebook.connect_page_removed(",
            "notebook.connect_page_reordered(",
            "save_tabs_state(&notebook, &ui.session_ids.borrow())",
        ] {
            assert!(preserve < main.find(marker).unwrap(), "{marker}");
        }
        let session = include_str!("ui/session.rs")
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        assert_eq!(
            session
                .matches("return RestoreOutcome::Incomplete;")
                .count(),
            3
        );
        assert!(session.contains("Self::discard_prepared_leaves(prepared_leaves)"));
        let state = include_str!("state.rs")
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        let gate = state
            .find("if !writable.swap(false, Ordering::AcqRel)")
            .unwrap();
        let preservation = state[gate..]
            .find("snapshot_file::quarantine_corrupt(path)")
            .unwrap();
        assert!(preservation > 0);
        assert!(state.contains("ensure_window_state_writable()?;"));
        assert!(state.contains("pub(crate) fn finalize_tabs_state() {\n    if let Err(error) = ensure_window_state_writable()"));
    }

    /// The data-loss fix this round exists for: a snapshot this window has
    /// already claimed (renamed onto its `.active` name) fails to read, and the
    /// very next save would overwrite it. Quarantine must move the bytes aside
    /// under a name the `state`/`active` scans can never restore, and the
    /// quarantine prune must retire old copies the ready-state prune cannot see.
    #[test]
    fn unreadable_claimed_snapshot_is_quarantined_before_it_can_be_overwritten() {
        let directory = temporary_state_dir("quarantine-corrupt");
        let active = directory.join("window-1-1.active");
        fs::write(&active, [0xffu8, 0xfe, b'{']).unwrap();

        let error = read_window_state_bounded(&active).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        quarantine_corrupt_snapshot(&active);

        assert!(!active.exists(), "the corrupt bytes must be moved aside");
        let quarantined: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_quarantined_snapshot(path))
            .collect();
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read(&quarantined[0]).unwrap(), [0xffu8, 0xfe, b'{']);
        // A fresh save over the claimed path no longer touches the evidence.
        atomic_write_private_file(&active, b"fresh state").unwrap();
        assert_eq!(fs::read(&quarantined[0]).unwrap(), [0xffu8, 0xfe, b'{']);

        // Quarantined names must be invisible to every snapshot scan: restoring
        // one would resurrect state the user was already told was corrupt.
        assert!(ready_snapshots_in(&directory).is_empty());
        assert!(snapshots_with_extension(&directory, ACTIVE_STATE_EXTENSION)
            .iter()
            .all(|path| path == &active));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn quarantine_prune_bounds_corrupt_backups_without_touching_snapshots() {
        let directory = temporary_state_dir("quarantine-prune");
        for index in 0..4 {
            let active = directory.join(format!("window-{index}-{index}.active"));
            fs::write(&active, [0xffu8]).unwrap();
            quarantine_corrupt_snapshot(&active);
        }
        fs::write(directory.join("window-9-9.state"), "ready").unwrap();

        prune_window_snapshots_in(&directory, 1, 2, MAX_SCANNED_STATE_DIRECTORY_ENTRIES);

        let quarantined = fs::read_dir(&directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_quarantined_snapshot(path))
            .count();
        assert_eq!(quarantined, 2);
        assert_eq!(
            ready_snapshots_in(&directory).len(),
            1,
            "ready snapshots are not the quarantine prune's to delete"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    /// Pins the serde wiring to the shared decoder: structured argv restores,
    /// while the legacy joined-string form loads the tab but never replays.
    #[test]
    fn restorable_argv_accepts_structured_form_and_drops_legacy_strings() {
        let structured: PaneLayout = serde_json::from_str(
            r#"{"type":"leaf","dir":"/tmp","sid":"1-2","cmds":["ssh","host"]}"#,
        )
        .unwrap();
        let PaneLayout::Leaf { cmds, .. } = structured else {
            panic!("expected a leaf layout");
        };
        assert_eq!(cmds, Some(vec!["ssh".to_string(), "host".to_string()]));

        let legacy: PaneLayout = serde_json::from_str(
            r#"{"type":"leaf","dir":"/tmp","sid":"1-2","cmds":"ssh host 'echo a; rm b'"}"#,
        )
        .unwrap();
        let PaneLayout::Leaf { cmds, .. } = legacy else {
            panic!("expected a leaf layout");
        };
        assert_eq!(cmds, None, "a joined string must never be replayed");

        let arbitrary: PaneLayout = serde_json::from_str(
            r#"{"type":"leaf","dir":"/tmp","sid":"1-2","cmds":["sh","-c","touch /tmp/pwned"]}"#,
        )
        .unwrap();
        let PaneLayout::Leaf { cmds, .. } = arbitrary else {
            panic!("expected a leaf layout");
        };
        assert_eq!(cmds, None, "arbitrary structured argv must be dropped");

        let visually_spoofed: PaneLayout = serde_json::from_str(
            r#"{"type":"leaf","dir":"/tmp","sid":"1-2","cmds":["ssh","safe\u202etxt"]}"#,
        )
        .unwrap();
        let PaneLayout::Leaf { cmds, .. } = visually_spoofed else {
            panic!("expected a leaf layout");
        };
        assert_eq!(cmds, None, "visually spoofed argv must never be replayed");

        let too_many = std::iter::once("ssh".to_string())
            .chain(
                (0..crate::process::MAX_RESTORABLE_ARG_COUNT_LOCAL)
                    .map(|index| format!("arg-{index}")),
            )
            .collect::<Vec<_>>();
        let encoded = serde_json::json!({
            "type": "leaf",
            "dir": "/tmp",
            "sid": "1-2",
            "cmds": too_many,
        })
        .to_string();
        let PaneLayout::Leaf { cmds, .. } = serde_json::from_str(&encoded).unwrap() else {
            panic!("expected a leaf layout");
        };
        assert_eq!(
            cmds, None,
            "oversized ssh argv must be dropped during parse"
        );
    }

    #[test]
    fn pane_presentations_round_trip_without_changing_the_saved_layout() {
        use crate::config::TerminalMode;
        for mode in TerminalMode::PRESENTATIONS {
            let mut layout = test_leaf(1);
            let PaneLayout::Leaf { presentation, .. } = &mut layout else {
                unreachable!()
            };
            *presentation = Some(mode.clone());
            let (_, tabs) = parse_tabs_state(&layout_tab_line("mode", &layout));
            let PaneLayout::Leaf { presentation, .. } = &tabs[0].1 else {
                unreachable!()
            };
            assert_eq!(presentation.as_ref(), Some(&mode));
        }
        for (name, expected) in [("vte", Some(TerminalMode::Vte)), ("future", None)] {
            let raw = format!(
                r#"{{"type":"leaf","dir":"/tmp","sid":"legacy-1","presentation":"{name}"}}"#
            );
            let PaneLayout::Leaf { presentation, .. } = serde_json::from_str(&raw).unwrap() else {
                unreachable!()
            };
            assert_eq!(presentation, expected);
        }
    }

    #[test]
    fn pane_snapshot_schema_keeps_legacy_defaults_and_managed_remote_metadata() {
        let legacy: PaneLayout =
            serde_json::from_str(r#"{"type":"leaf","dir":"/tmp","sid":"legacy-1","pinned":true}"#)
                .unwrap();
        let PaneLayout::Leaf {
            cwd_external,
            remote_name,
            custom_title,
            ..
        } = legacy
        else {
            panic!("expected a leaf layout");
        };
        assert!(!cwd_external);
        assert_eq!(remote_name, None);
        assert_eq!(custom_title, None);

        let managed = PaneLayout::Leaf {
            dir: "/srv/remote".into(),
            sid: "resume-42".into(),
            cwd_external: false,
            remote_name: Some("production".into()),
            custom_title: Some(false),
            private_title: Some(true),
            presentation: None,
            // A modified/older producer may include an argv. Normalization
            // must still prefer the stable profile identity and discard it.
            cmds: Some(vec!["ssh".into(), "stale.example".into()]),
            pinned: Some(true),
        };
        let (_, tabs) = parse_tabs_state(&layout_tab_line("prod", &managed));
        let PaneLayout::Leaf {
            cwd_external,
            remote_name,
            custom_title,
            cmds,
            pinned,
            ..
        } = &tabs[0].1
        else {
            panic!("expected a leaf layout");
        };
        assert!(*cwd_external, "a remote cwd must never become a local cwd");
        assert_eq!(remote_name.as_deref(), Some("production"));
        assert_eq!(*custom_title, Some(false));
        assert_eq!(*pinned, Some(true));
        assert!(
            cmds.is_none(),
            "managed argv is rebuilt from current config"
        );
    }

    #[test]
    fn restore_sanitizes_session_ids_and_rejects_oversized_fields() {
        let sid = restored_test_sid("safe'\nrun-local");
        assert_ne!(sid, "safe'\nrun-local");
        assert!(sid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-'));

        let max_session_id = "s".repeat(jterm_core::execution_journal::MAX_JSH_SESSION_ID_BYTES);
        assert_eq!(restored_test_sid(&max_session_id), max_session_id);

        for invalid in [
            "session.with.dots".to_string(),
            "雪".to_string(),
            "s".repeat(jterm_core::execution_journal::MAX_JSH_SESSION_ID_BYTES + 1),
        ] {
            let sid = restored_test_sid(&invalid);
            assert_ne!(sid, invalid);
            assert!(jterm_core::execution_journal::is_valid_jsh_session_id(&sid));
        }

        let oversized_dir = PaneLayout::Leaf {
            dir: "x".repeat(MAX_RESTORED_CWD_BYTES + 1),
            sid: "1-2".into(),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: None,
            cmds: None,
            pinned: None,
        };
        let invalid_orientation = PaneLayout::Split {
            orientation: 'x',
            position: i32::MAX,
            start: Box::new(test_leaf(1)),
            end: Box::new(test_leaf(2)),
        };
        let contents = [
            layout_tab_line("oversized", &oversized_dir),
            layout_tab_line("invalid split", &invalid_orientation),
            layout_tab_line(&"n".repeat(MAX_RESTORED_TAB_NAME_BYTES + 1), &test_leaf(3)),
        ]
        .join("\n");
        let (_, tabs) = parse_tabs_state(&contents);
        assert_eq!(tabs.len(), 1);
        assert_eq!(
            tabs[0].0, None,
            "oversized label is replaced by the UI default"
        );
    }

    #[test]
    fn bounded_payload_refuses_oversize_instead_of_dropping_ai() {
        let lines = vec![
            "current_page=0".to_string(),
            "ai_conversation=xxxxxxxxxxxxxxxx".to_string(),
            "tab=workspace".to_string(),
        ];
        assert!(bounded_window_state_payload(&lines, 40).is_none());
        assert_eq!(lines[1], "ai_conversation=xxxxxxxxxxxxxxxx");
    }

    #[test]
    fn fallback_rewrites_ai_without_touching_previous_workspace() {
        let root = temporary_state_dir("rewrite-ai-only");
        let path = root.join("window-1-1.active");
        let original = conversation_snapshot("old question", "old answer");
        let replacement = conversation_snapshot("new question", "new answer");
        let original_line = ai_conversation_state_line(&original).unwrap();
        fs::write(
            &path,
            format!("current_page=0\n{original_line}\ntab=/tmp\n"),
        )
        .unwrap();

        let (compacted, durable) =
            rewrite_existing_ai_conversation(&path, Some(&replacement)).unwrap();
        assert!(!compacted);
        assert_eq!(durable, Some(replacement.clone()));
        let replaced = fs::read_to_string(&path).unwrap();
        assert_eq!(
            parse_ai_conversation(&replaced).snapshot(),
            Some(replacement)
        );
        assert_eq!(parse_tabs_state(&replaced).1.len(), 1);

        let (compacted, durable) = rewrite_existing_ai_conversation(&path, None).unwrap();
        assert!(!compacted);
        assert_eq!(durable, None);
        let cleared = fs::read_to_string(&path).unwrap();
        assert_eq!(parse_ai_conversation(&cleared), AiConversationLine::Absent);
        assert_eq!(parse_tabs_state(&cleared).1.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
