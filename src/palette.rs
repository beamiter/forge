//! Pure fuzzy-ranking layer for the unified command palette.
//!
//! Prefixes narrow the source: `>` actions, `@` persisted history, `:`
//! workflows and `?` natural-language command generation.

#[path = "../vendor/history_age.rs"]
pub(crate) mod history_age;
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use std::cmp::Reverse;
use std::path::PathBuf;
use std::sync::Arc;

use crate::block_view::BlockOutcome;
use crate::keybindings::{Action, KeybindingMap};
use crate::welcome_scene::WelcomeTheme;
use crate::workflows::Workflow;

const FUZZY_SCORE_WEIGHT: i64 = 10_000;

const MAX_AI_QUERY_BYTES: usize = 64 * 1024;
const MAX_AI_QUERY_LABEL_CHARS: usize = 512;
pub(crate) const MAX_PALETTE_QUERY_CHARS: i32 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaletteMode {
    All,
    Commands,
    History,
    Ai,
    Workflows,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) mode: PaletteMode,
    pub(crate) text: String,
}

impl Query {
    /// Check the editor text before stripping a prefix or whitespace. A paste
    /// clipped by GtkEntryBuffer may have lost a trailing exclusion.
    pub(crate) fn from_editor(raw: &str, default_mode: PaletteMode) -> Option<Self> {
        if raw.len() > 65_530
            || (raw.len() > MAX_PALETTE_QUERY_CHARS as usize
                && raw.chars().nth(MAX_PALETTE_QUERY_CHARS as usize).is_some())
        {
            return None;
        }
        Some(Self::parse(raw, default_mode))
    }

    pub(crate) fn parse(raw: &str, default_mode: PaletteMode) -> Self {
        let trimmed = raw.trim_start();
        for (prefix, mode) in [
            ('>', PaletteMode::Commands),
            ('@', PaletteMode::History),
            ('?', PaletteMode::Ai),
            (':', PaletteMode::Workflows),
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                return Self {
                    mode,
                    text: rest.trim_start().to_string(),
                };
            }
        }
        Self {
            mode: default_mode,
            text: trimmed.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Accept {
    Action(Action),
    SetWallpaper(WelcomeTheme),
    TypeCommand(Arc<str>),
    AskAi(String),
    PrepareWorkflow(PathBuf),
    Unavailable,
}

impl Accept {
    pub(crate) fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

/// One immutable history row captured when the palette opens. Keeping this
/// separate from the JSONL wire record lets live Block history represent an
/// unreported status without inventing a successful exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    command: Arc<str>,
    cwd: Option<Arc<str>>,
    exit_code: Option<i32>,
    detail: Arc<str>,
    ended_at: Option<u64>,
    // A live occurrence and the newest timed occurrence of the same command
    // can have different outcomes and directories. Never join their fields.
    saved_run: Option<Arc<Self>>,
}

impl HistoryEntry {
    // Validate once, before the row enters either snapshot. Neither matching
    // nor a clipped preview can broaden what is allowed back into the shell.
    pub(crate) fn new(command: &str, cwd: Option<&str>, exit_code: Option<i32>) -> Option<Self> {
        jterm_core::review_input::validate(command).ok()?;
        let cwd = cwd.filter(|path| {
            !path.is_empty()
                && path.len() <= 16 * 1024
                && !path.chars().any(char::is_control)
                && !jterm_core::review_input::contains_visual_spoofing(path)
        });
        let mut detail = match BlockOutcome::classify_foreground(exit_code) {
            BlockOutcome::Success => "success".to_string(),
            BlockOutcome::Failure(code) => format!("exit {code}"),
            BlockOutcome::Interrupted(code) if jterm_core::exit_status::is_job_stop(code) => {
                format!("exit {code} · suspended")
            }
            BlockOutcome::Interrupted(code) => format!("exit {code} · interrupted"),
            BlockOutcome::Unknown | BlockOutcome::Background => "status unreported".to_string(),
        };
        if let Some(path) = cwd {
            detail.push_str(" · ");
            detail.push_str(&bounded_label(path, 256));
        }
        Some(Self {
            command: command.into(),
            cwd: cwd.map(Arc::from),
            exit_code,
            detail: detail.into(),
            ended_at: None,
            saved_run: None,
        })
    }

    pub(crate) fn from_record(
        record: jterm_core::command_history::CommandHistoryRecord,
    ) -> Option<Self> {
        let mut entry = Self::new(
            &record.command,
            record.cwd.as_deref(),
            Some(record.exit_code),
        )?;
        entry.ended_at = record.end_time_ms;
        Some(entry)
    }

    pub(crate) fn attach_recorded(
        &mut self,
        record: jterm_core::command_history::CommandHistoryRecord,
    ) {
        if record.end_time_ms.is_none() || self.command.as_ref() != record.command {
            return;
        }
        if self.exit_code == Some(record.exit_code) && self.cwd.as_deref() == record.cwd.as_deref()
        {
            self.ended_at = record.end_time_ms;
        } else {
            self.saved_run = Self::from_record(record).map(Arc::new);
        }
    }

    fn occurrence(&self, timed: bool) -> &Self {
        if timed {
            self.saved_run.as_deref().unwrap_or(self)
        } else {
            self
        }
    }

    pub(crate) fn directory_for_copy<'a>(rows: &'a [Self], accept: &Accept) -> Option<&'a str> {
        let Accept::TypeCommand(command) = accept else {
            return None;
        };
        rows.iter()
            .flat_map(|row| std::iter::once(row).chain(row.saved_run.as_deref()))
            .find(|row| Arc::ptr_eq(&row.command, command))?
            .cwd
            .as_deref()
            .filter(|cwd| history_age::copyable_directory(cwd))
    }

    pub(crate) fn command(&self) -> &Arc<str> {
        &self.command
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Failed,
    Interrupted,
    Exit(i32),
    Unknown,
}

// Bound repeated substring scans when a long query is pasted into the entry.
const MAX_HISTORY_TEXT_FILTERS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryField {
    Command,
    DirectoryFragment,
    ExactDirectory,
    DirectoryTree,
}

struct HistoryLiteral<'a> {
    field: HistoryField,
    text: &'a str,
    exclude: bool,
}

impl HistoryLiteral<'_> {
    fn matches(&self, row: &HistoryEntry) -> bool {
        // A missing cwd cannot satisfy a positive directory condition, but
        // it also provides no evidence for excluding the command.
        let found = match self.field {
            HistoryField::Command => row.command.contains(self.text),
            HistoryField::DirectoryFragment => row
                .cwd
                .as_deref()
                .is_some_and(|cwd| cwd.contains(self.text)),
            HistoryField::ExactDirectory | HistoryField::DirectoryTree => {
                row.cwd.as_deref().is_some_and(|cwd| {
                    directory_matches(cwd, self.text, self.field == HistoryField::DirectoryTree)
                })
            }
        };
        found != self.exclude
    }
}

/// Compare the spelling recorded by the shell, which can be remote. Only
/// drive-rooted and UNC paths treat backslashes as directory separators.
fn directory_matches(cwd: &str, directory: &str, descendants: bool) -> bool {
    fn windows_path(path: &str) -> bool {
        matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
            || path.starts_with(r"\\")
            || path.starts_with("//")
    }
    let windows = windows_path(directory);
    if windows != windows_path(cwd) {
        return false;
    }
    let separator = |ch: char| ch == '/' || (windows && ch == '\\');
    let directory = directory.trim_end_matches(separator);
    let cwd = cwd.trim_end_matches(separator);
    let Some((prefix, rest)) = cwd.split_at_checked(directory.len()) else {
        return false;
    };
    (rest.is_empty() || (descendants && rest.starts_with(separator)))
        && (prefix == directory
            || (windows && prefix.split(separator).eq(directory.split(separator))))
}

#[derive(Default)]
struct HistoryFilter<'a> {
    outcome: Option<Outcome>,
    literals: Vec<HistoryLiteral<'a>>,
    age: history_age::Window,
}

impl<'a> HistoryFilter<'a> {
    fn add_literal(
        &mut self,
        field: HistoryField,
        exclude: bool,
        text: &'a str,
        value: &'a str,
        rest: &'a str,
    ) -> Result<&'a str, &'static str> {
        let (part, tail) = if value.starts_with(['"', '“']) {
            let (open, close) = if value.starts_with('"') {
                ('"', '"')
            } else {
                ('“', '”')
            };
            let (part, tail) = text
                .split_once(open)
                .and_then(|(_, quoted)| quoted.split_once(close))
                .ok_or("Close the quoted command or directory")?;
            if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
                return Err("Add a space after the closing quote");
            }
            (part, tail)
        } else {
            (value, rest)
        };
        if self.literals.len() >= MAX_HISTORY_TEXT_FILTERS {
            return Err("Use at most 8 command and directory filters");
        }
        if part.trim().is_empty() {
            return Err(match field {
                HistoryField::Command => r#"Enter command text, e.g. cmd:"cargo test""#,
                HistoryField::DirectoryFragment => "Enter a directory, e.g. cwd:/project",
                HistoryField::ExactDirectory => "Enter an exact directory, e.g. dir:/project",
                HistoryField::DirectoryTree => "Enter a directory tree, e.g. tree:/project",
            });
        }
        if field != HistoryField::Command
            && !exclude
            && self
                .literals
                .iter()
                .any(|term| term.field != HistoryField::Command && !term.exclude)
        {
            return Err("Use one positive directory filter (cwd:, dir: or tree:)");
        }
        self.literals.push(HistoryLiteral {
            field,
            text: part,
            exclude,
        });
        Ok(tail.trim_start())
    }

    /// Only leading tokens in History mode are special. Keep the rest intact,
    /// including spaces inside a pasted command. "--" escapes a literal prefix.
    fn parse(mut text: &'a str) -> Result<(Self, &'a str), &'static str> {
        let mut filter = Self::default();
        loop {
            let (token, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
            if token == "--" {
                return Ok((filter, rest.trim_start()));
            }
            let Some((key, value)) = token.split_once([':', '：']) else {
                break;
            };
            if history_age::is_key(key) {
                if !filter.age.add(key, value) {
                    return Err(history_age::HINT);
                }
                text = rest.trim_start();
                continue;
            }
            let outcome = match key {
                "status" | "状态" => {
                    match value {
                        "ok" | "success" | "成功" => Outcome::Exit(0),
                        "failed" | "失败" => Outcome::Failed,
                        "interrupted" | "中断" => Outcome::Interrupted,
                        "unknown" | "未知" => Outcome::Unknown,
                        _ => return Err(
                            "Use status:ok, status:failed, status:interrupted or status:unknown",
                        ),
                    }
                }
                "exit" | "退出码" => Outcome::Exit(
                    value
                        .parse()
                        .map_err(|_| "Enter an exit code, e.g. exit:127")?,
                ),
                _ => {
                    let field = match key.strip_prefix('-').unwrap_or(key) {
                        "cmd" | "命令" => HistoryField::Command,
                        "cwd" | "目录" => HistoryField::DirectoryFragment,
                        "dir" | "精确目录" => HistoryField::ExactDirectory,
                        "tree" | "目录树" => HistoryField::DirectoryTree,
                        _ => break,
                    };
                    text = filter.add_literal(field, key.starts_with('-'), text, value, rest)?;
                    continue;
                }
            };
            if filter.outcome.replace(outcome).is_some() {
                return Err("Use one status: or exit: filter");
            }
            text = rest.trim_start();
        }
        Ok((filter, text))
    }

    fn matches_at(&self, row: &HistoryEntry, opened_at: Option<u64>) -> bool {
        let status_matches = match self.outcome {
            None => true,
            Some(Outcome::Failed) => BlockOutcome::classify_foreground(row.exit_code).is_failure(),
            Some(Outcome::Interrupted) => matches!(
                BlockOutcome::classify_foreground(row.exit_code),
                BlockOutcome::Interrupted(_)
            ),
            Some(Outcome::Exit(code)) => row.exit_code == Some(code),
            Some(Outcome::Unknown) => row.exit_code.is_none(),
        };
        status_matches
            && self.age.matches(opened_at, row.ended_at)
            && self.literals.iter().all(|term| term.matches(row))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) tier: u8,
    pub(crate) score: i64,
    pub(crate) label: String,
    pub(crate) sublabel: Option<String>,
    pub(crate) right: Option<String>,
    pub(crate) accept: Accept,
}

// Only complete phrases promote an existing command. Name the visible
// split layout, since toolkit axis names differ across the terminal family.
fn chinese_terminal_action(query: &str) -> Option<Action> {
    if query.is_ascii() {
        return None;
    }
    let text = query.replace([' ', '　'], "");
    match text.as_str() {
        "复制当前目录" | "复制工作目录" | "复制目录" => {
            Some(Action::CopyCurrentDirectory)
        }
        "切换壁纸" => Some(Action::ToggleWorkspaceWallpaper),
        "显示壁纸" => Some(Action::ShowWorkspaceWallpaper),
        "隐藏壁纸" => Some(Action::HideWorkspaceWallpaper),
        "切换壁纸动画" | "壁纸动画" => Some(Action::ToggleWallpaperAnimation),
        "下一张壁纸" | "下一个壁纸" => Some(Action::NextWallpaper),
        "上一张壁纸" | "上一个壁纸" => Some(Action::PreviousWallpaper),
        "快速选择" | "快速提取" | "提取路径" | "复制路径" => {
            Some(Action::QuickSelect)
        }
        "查找文本" | "查找终端" | "搜索终端" | "终端查找" | "终端搜索" => {
            Some(Action::ToggleSearch)
        }
        "跨块搜索" | "跨块查找" | "搜索命令块" | "查找命令块" => {
            Some(Action::CrossBlockSearch)
        }
        "命令历史" | "历史命令" | "搜索命令历史" | "查找历史命令" => {
            Some(Action::HistoryPalette)
        }
        "新建标签" | "新建标签页" | "新标签页" => Some(Action::NewTab),
        "上一个标签" | "上一个标签页" | "上一标签页" => Some(Action::PrevTab),
        "下一个标签" | "下一个标签页" | "下一标签页" => Some(Action::NextTab),
        "最近标签" | "最近标签页" | "切回标签页" => Some(Action::SwitchToLastUsedTab),
        "左右分屏" | "左右拆分" | "左右分栏" => Some(Action::SplitHorizontal),
        "上下分屏" | "上下拆分" | "上下分栏" => Some(Action::SplitVertical),
        "缩放窗格" | "缩放分屏" | "最大化窗格" => Some(Action::TogglePaneZoom),
        "放大字体" | "增大字号" | "字体放大" => Some(Action::FontIncrease),
        "缩小字体" | "减小字号" | "字体缩小" => Some(Action::FontDecrease),
        "重置字体" | "重置字号" | "恢复字号" => Some(Action::FontReset),
        "设置" | "打开设置" | "终端设置" => Some(Action::ToggleSettings),
        "已保存窗口" | "已保存的窗口" | "恢复窗口" => Some(Action::SavedWindows),
        _ => None,
    }
}

// Recognize complete action names independently of the word order in a
// translated label or description. Select existing actions only. Never treat
// arbitrary arguments, session IDs or prompts as a request to launch.
fn preferred_agent_action(query: &str) -> Option<Action> {
    if query.chars().any(char::is_control) {
        return None;
    }
    let lower = query.to_ascii_lowercase();
    // A Chinese verb can touch either end of the product name. Move only
    // one verb to the front so the exact grammar still rejects extra words.
    let text = lower.trim_matches(' ');
    let (verb, rest) = [
        ("打开", "open"),
        ("新建", "new"),
        ("恢复", "resume"),
        ("继续", "resume"),
    ]
    .into_iter()
    .find_map(|(word, verb)| {
        text.strip_prefix(word)
            .or_else(|| text.strip_suffix(word))
            .map(|rest| (Some(verb), rest))
    })
    .unwrap_or((None, text));
    let mut words = verb.into_iter().chain(rest.split_ascii_whitespace());
    let first = words.next()?;
    let second = words.next().unwrap_or("");
    let third = words.next();
    if words.next().is_some() {
        return None;
    }
    let (provider, verb) = match (first, second, third) {
        ("codex", "resume", Some("--last")) => return Some(Action::ResumeCodexCli),
        ("codex", "ide", None) | ("open", "codex", Some("ide")) => {
            return Some(Action::OpenCodexIde)
        }
        ("new" | "open" | "resume" | "continue", provider, None | Some("cli")) => (provider, first),
        (provider, "cli", verb) => (provider, verb.unwrap_or("")),
        (provider, verb, None) => (provider, verb),
        _ => return None,
    };
    match (provider, verb) {
        ("codex", "" | "sidebar") => Some(Action::OpenCodexSessions),
        ("codex", "new" | "open") => Some(Action::OpenCodexCli),
        ("codex", "resume" | "continue" | "--last") => Some(Action::ResumeCodexCli),
        ("agy" | "antigravity", "" | "new" | "open") => Some(Action::OpenAgyCli),
        ("agy" | "antigravity", "resume" | "continue" | "--continue") => Some(Action::ResumeAgyCli),
        _ => None,
    }
}

/// Keep only scores and indices for a search. Indices refer to the
/// immutable history snapshot and must be rebuilt when it is replaced.
#[derive(Default)]
pub(crate) struct HistoryMatches {
    ranked: Vec<(Reverse<i64>, usize)>,
    hint: Option<&'static str>,
    opened_at: Option<u64>,
    timed: bool,
}

impl HistoryMatches {
    #[cfg(test)]
    pub(crate) fn search(text: &str, history: &[HistoryEntry]) -> Self {
        Self::search_at(text, history, history_age::now_ms())
    }

    pub(crate) fn search_at(text: &str, history: &[HistoryEntry], opened_at: Option<u64>) -> Self {
        match HistoryFilter::parse(text) {
            Ok((filter, needle)) => Self::rank(
                &matcher_for(needle),
                &filter,
                needle,
                history,
                history.len(),
                opened_at,
            ),
            Err(hint) => Self {
                ranked: vec![],
                hint: Some(hint),
                opened_at,
                timed: false,
            },
        }
    }

    fn rank(
        matcher: &SkimMatcherV2,
        filter: &HistoryFilter<'_>,
        needle: &str,
        history: &[HistoryEntry],
        limit: usize,
        opened_at: Option<u64>,
    ) -> Self {
        let mut ranked = Vec::new();
        let timed = filter.age.active();
        for (index, item) in history.iter().enumerate() {
            let item = item.occurrence(timed);
            if !filter.matches_at(item, opened_at) {
                continue;
            }
            let recency = (history.len() - index) as i64;
            let Some(score) =
                match_score(matcher, needle, &item.command, Some(&item.detail), recency)
            else {
                continue;
            };
            ranked.push((Reverse(score), index));
            if needle.is_empty() && ranked.len() == limit {
                break; // Already newest first.
            }
        }
        // Partition small (score, index) pairs. Index preserves the previous
        // stable ordering on ties. Only displayed rows need a clipped label.
        if ranked.len() > limit {
            ranked.select_nth_unstable(limit);
            ranked.truncate(limit);
        }
        if !needle.is_empty() {
            ranked.sort_unstable();
        }
        Self {
            ranked,
            hint: None,
            opened_at,
            timed,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.ranked.len()
    }

    pub(crate) fn position(&self, history: &[HistoryEntry], selected: &Accept) -> Option<usize> {
        let Accept::TypeCommand(command) = selected else {
            return None;
        };
        self.ranked
            .iter()
            .position(|&(_, index)| history[index].command() == command)
    }

    pub(crate) fn page(&self, history: &[HistoryEntry], start: usize, limit: usize) -> Vec<Entry> {
        if limit == 0 {
            return Vec::new();
        }
        if let Some(hint) = self.hint.filter(|_| start == 0) {
            return vec![Entry {
                tier: 2,
                score: 0,
                label: hint.into(),
                sublabel: Some("Start with -- to search for literal filter text".into()),
                right: None,
                accept: Accept::Unavailable,
            }];
        }
        self.ranked
            .iter()
            .skip(start)
            .take(limit)
            .map(|&(Reverse(score), index)| {
                let item = history[index].occurrence(self.timed);
                Entry {
                    tier: 2,
                    score,
                    label: bounded_label(&item.command, 512),
                    sublabel: Some(
                        match history_age::age_label(self.opened_at, item.ended_at) {
                            Some(age) => format!("{} · {age}", item.detail),
                            None => item.detail.to_string(),
                        },
                    ),
                    right: None,
                    accept: Accept::TypeCommand(item.command.clone()),
                }
            })
            .collect()
    }
}

fn matcher_for(needle: &str) -> SkimMatcherV2 {
    // Skim's score-only matrix has two rows regardless of query length.
    // Scale its column limit by the query too, bounding quadratic scoring work
    // while its linear fallback still finds matches in the complete command.
    let max_columns = (64 * 1024 / needle.len().max(1)).max(1);
    SkimMatcherV2::default()
        .smart_case()
        .element_limit(max_columns * 2)
}

#[cfg(test)]
pub(crate) fn gather(
    query: &Query,
    keybindings: &KeybindingMap,
    history: &[HistoryEntry],
    workflows: &[Workflow],
    limit: usize,
) -> Vec<Entry> {
    gather_at(
        query,
        keybindings,
        history,
        workflows,
        limit,
        history_age::now_ms(),
    )
}

/// Wallpaper requests are scoped to built-in commands. Unknown prefixed
/// names return an inert row and cannot fall through to shell history or AI.
fn wallpaper_entries(query: &str, kbmap: &KeybindingMap, limit: usize) -> Option<Vec<Entry>> {
    let action = WelcomeTheme::visibility_query(query)
        .map(|show| {
            if show {
                Action::ShowWorkspaceWallpaper
            } else {
                Action::HideWorkspaceWallpaper
            }
        })
        .or_else(|| {
            let (field, value) = query.trim().split_once([':', '：'])?;
            if !(field.eq_ignore_ascii_case("wallpaper") || field == "壁纸") {
                return None;
            }
            match value.trim().to_ascii_lowercase().as_str() {
                "toggle" => Some(Action::ToggleWorkspaceWallpaper),
                "motion" => Some(Action::ToggleWallpaperAnimation),
                "next" => Some(Action::NextWallpaper),
                "previous" => Some(Action::PreviousWallpaper),
                _ => None,
            }
        });
    if let Some(action) = action {
        let binding = kbmap.binding_display(&action);
        return Some(vec![Entry {
            tier: 0,
            score: i64::MAX,
            label: action.name().into(),
            sublabel: None,
            right: (!binding.is_empty()).then_some(binding),
            accept: Accept::Action(action),
        }]);
    }
    let needle = WelcomeTheme::palette_query(query)?;
    let exact = WelcomeTheme::from_name(needle);
    let mut themes: Vec<_> = WelcomeTheme::ALL
        .into_iter()
        .filter(|theme| theme.matches_query(needle))
        .collect();
    themes.sort_by_key(|theme| Some(*theme) != exact);
    let mut entries: Vec<_> = themes
        .into_iter()
        .take(limit)
        .map(|theme| Entry {
            tier: 0,
            score: i64::MAX,
            label: theme.command_label().into(),
            sublabel: Some(theme.command_id().into()),
            right: None,
            accept: Accept::SetWallpaper(theme),
        })
        .collect();
    if entries.is_empty() {
        entries.push(Entry {
            tier: 0,
            score: 0,
            label: "No wallpaper matches".into(),
            sublabel: Some("Use wallpaper: to list all 12 wallpapers".into()),
            right: None,
            accept: Accept::Unavailable,
        });
    }
    Some(entries)
}

pub(crate) fn mark_current_wallpaper(entries: &mut [Entry], current: WelcomeTheme) {
    for entry in entries {
        if let Accept::SetWallpaper(theme) = entry.accept {
            entry.right = (theme == current).then(|| "Current".into());
        }
    }
}

pub(crate) fn gather_at(
    query: &Query,
    keybindings: &KeybindingMap,
    history: &[HistoryEntry],
    workflows: &[Workflow],
    limit: usize,
    opened_at: Option<u64>,
) -> Vec<Entry> {
    if limit == 0 {
        return Vec::new();
    }
    if matches!(query.mode, PaletteMode::All | PaletteMode::Commands) {
        if let Some(entries) = wallpaper_entries(&query.text, keybindings, limit) {
            return entries;
        }
    }
    if query.mode == PaletteMode::History {
        return HistoryMatches::search_at(&query.text, history, opened_at).page(history, 0, limit);
    }
    let matcher = matcher_for(&query.text);
    let mut entries = Vec::new();

    if matches!(query.mode, PaletteMode::All | PaletteMode::Commands) {
        let preferred =
            chinese_terminal_action(&query.text).or_else(|| preferred_agent_action(&query.text));
        for (action, binding) in keybindings.all_bound_actions() {
            // Launch only from a search. Skim gives the shorter launch label a
            // one-point edge for "codex cli". Prefer browsing on near ties.
            let launch = matches!(
                action,
                Action::OpenCodexCli
                    | Action::OpenAgyCli
                    | Action::ResumeCodexCli
                    | Action::ResumeAgyCli
            );
            if launch && query.text.is_empty() {
                continue;
            }
            let mut entry = Entry {
                tier: 0,
                score: if launch { -2 * FUZZY_SCORE_WEIGHT } else { 0 },
                label: action.name().to_string(),
                sublabel: match action {
                    Action::SavedWindows => {
                        Some("Inspect a snapshot and restore it in a separate window".into())
                    }
                    Action::OpenCodexSessions => {
                        Some("Codex sidebar · Search without starting a session".into())
                    }
                    Action::OpenCodexIde => {
                        Some("Choose a local project before starting a conversation".into())
                    }
                    Action::OpenCodexCli => {
                        Some("Start a new session in the active local directory".into())
                    }
                    Action::ResumeCodexCli => {
                        Some("Latest conversation · codex resume --last".into())
                    }
                    Action::ResumeAgyCli => Some("Latest conversation · agy --continue".into()),
                    Action::OpenAgyCli => {
                        Some("Start Antigravity in the active local directory".into())
                    }
                    _ => None,
                },
                right: (!binding.is_empty()).then_some(binding),
                accept: Accept::Action(action),
            };
            if preferred == Some(action) {
                entry.score = i64::MAX;
                entries.push(entry);
            } else {
                push_if_match(&matcher, &query.text, entry, &mut entries);
            }
        }
    }

    if matches!(query.mode, PaletteMode::All | PaletteMode::Workflows) {
        for workflow in workflows {
            // A row is addressed by the file it came from, because the library
            // can be rebuilt between listing and activation. A workflow built
            // in memory carries no path and therefore cannot be listed here —
            // every workflow the loader returns does.
            let Some(source_path) = workflow.source_path.clone() else {
                continue;
            };
            let tag_text = workflow.tags.join(",");
            let searchable = if tag_text.is_empty() {
                workflow.description.clone()
            } else if workflow.description.is_empty() {
                tag_text.clone()
            } else {
                format!("{} · {tag_text}", workflow.description)
            };
            push_if_match(
                &matcher,
                &query.text,
                Entry {
                    tier: 1,
                    score: 0,
                    label: format!("⚙ {}", workflow.name),
                    sublabel: Some(if searchable.is_empty() {
                        workflow.command.clone()
                    } else {
                        searchable
                    }),
                    right: (!tag_text.is_empty()).then(|| format!(":{tag_text}")),
                    accept: Accept::PrepareWorkflow(source_path),
                },
                &mut entries,
            );
        }
    }

    if query.mode == PaletteMode::Ai {
        let text = query.text.trim();
        let too_large = text.len() > MAX_AI_QUERY_BYTES;
        let display_text = bounded_label(
            &jterm_core::review_input::safe_inline_display(text, 16 * 1024),
            MAX_AI_QUERY_LABEL_CHARS,
        );
        entries.push(Entry {
            tier: 0,
            score: i64::MAX,
            label: if text.is_empty() {
                "Type a natural-language request after ?".to_string()
            } else if too_large {
                "AI request is too large (64 KiB limit)".to_string()
            } else {
                format!("Ask AI: {display_text}")
            },
            sublabel: Some(if text.is_empty() {
                "e.g. ? find files modified today".to_string()
            } else if too_large {
                "Shorten the request before generating a command".to_string()
            } else {
                "Generates a shell command for review before running".to_string()
            }),
            right: Some("?".to_string()),
            accept: if text.is_empty() || too_large {
                Accept::Unavailable
            } else {
                Accept::AskAi(text.to_string())
            },
        });
        return entries;
    }

    // Actions and workflows always outrank history. Avoid scanning the
    // snapshot at all when the first two tiers fill the list.
    entries.sort_by(|a, b| a.tier.cmp(&b.tier).then(b.score.cmp(&a.score)));
    entries.truncate(limit);
    let remaining = limit - entries.len();
    if remaining > 0 && query.mode == PaletteMode::All {
        let matches = HistoryMatches::rank(
            &matcher,
            &HistoryFilter::default(),
            &query.text,
            history,
            remaining,
            opened_at,
        );
        entries.extend(matches.page(history, 0, remaining));
    }
    entries
}

fn bounded_label(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let mut bounded: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        bounded.push('…');
    }
    bounded
}

fn push_if_match(
    matcher: &SkimMatcherV2,
    needle: &str,
    mut entry: Entry,
    entries: &mut Vec<Entry>,
) {
    if let Some(score) = match_score(
        matcher,
        needle,
        &entry.label,
        entry.sublabel.as_deref(),
        entry.score,
    ) {
        entry.score = score;
        entries.push(entry);
    }
}

fn match_score(
    matcher: &SkimMatcherV2,
    needle: &str,
    label: &str,
    detail: Option<&str>,
    base: i64,
) -> Option<i64> {
    if needle.is_empty() {
        return Some(base);
    }
    // Skim expands both strings to char buffers even on misses. Its smart
    // case comparison folds ASCII only, so every match must also be a byte
    // subsequence under that fold. Let Skim check case and UTF-8 boundaries
    // and score surviving candidates, including matches in the detail alone.
    let score = |text: &str| {
        let mut bytes = text.bytes();
        if needle.len() > text.len()
            || !needle
                .bytes()
                .all(|wanted| bytes.any(|byte| byte.eq_ignore_ascii_case(&wanted)))
        {
            return None;
        }
        matcher.fuzzy_match(text, needle)
    };
    let primary = score(label);
    let secondary = detail.and_then(score).map(|score| score / 2);
    primary
        .max(secondary)
        .map(|score| base.saturating_add(score.saturating_mul(FUZZY_SCORE_WEIGHT)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_names_stay_in_command_modes_and_preserve_the_gallery() {
        let keys = KeybindingMap::from_defaults();
        for mode in [PaletteMode::All, PaletteMode::Commands] {
            for text in ["wallpaper:", "壁纸："] {
                let mut rows = gather(&Query::parse(text, mode), &keys, &[], &[], 40);
                assert_eq!(rows.len(), WelcomeTheme::ALL.len());
                for (row, theme) in rows.iter().zip(WelcomeTheme::ALL) {
                    assert_eq!(row.accept, Accept::SetWallpaper(theme));
                    assert_eq!(row.label, theme.command_label());
                }
                mark_current_wallpaper(&mut rows, WelcomeTheme::Aurora);
                assert_eq!(
                    rows.iter()
                        .filter(|row| row.right.as_deref() == Some("Current"))
                        .count(),
                    1
                );
                assert_eq!(
                    rows.iter()
                        .find(|row| row.right.as_deref() == Some("Current"))
                        .unwrap()
                        .accept,
                    Accept::SetWallpaper(WelcomeTheme::Aurora)
                );
            }
            for theme in WelcomeTheme::ALL {
                for text in [
                    theme.as_str().to_uppercase(),
                    format!("wallpaper:{}", theme.as_str()),
                    format!("壁纸：{}", theme.chinese_name()),
                    theme.chinese_name().into(),
                ] {
                    let rows = gather(&Query::parse(&text, mode), &keys, &[], &[], 40);
                    assert_eq!(rows[0].accept, Accept::SetWallpaper(theme), "{text}");
                }
            }
        }
        for raw in ["wallpaper:not-a-scene", "壁纸：不存在的场景"] {
            let rows = gather(&Query::parse(raw, PaletteMode::All), &keys, &[], &[], 40);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].accept, Accept::Unavailable);
            assert!(!rows[0].accept.is_available());
        }
        assert!(gather(
            &Query::parse("wallpaper:", PaletteMode::All),
            &keys,
            &[],
            &[],
            0
        )
        .is_empty());
        for raw in ["@wallpaper:aurora", ":wallpaper:aurora"] {
            assert!(
                !gather(&Query::parse(raw, PaletteMode::All), &keys, &[], &[], 40)
                    .iter()
                    .any(|row| matches!(row.accept, Accept::SetWallpaper(_)))
            );
        }
        let ai = gather(
            &Query::parse("?wallpaper:aurora", PaletteMode::All),
            &keys,
            &[],
            &[],
            40,
        );
        assert!(ai
            .iter()
            .any(|row| matches!(&row.accept,Accept::AskAi(value) if value=="wallpaper:aurora")));
    }

    #[test]
    fn wallpaper_visibility_is_explicit_and_reserved_operations_keep_their_actions() {
        let keys = KeybindingMap::from_defaults();
        for (text, action) in [
            ("wallpaper:show", Action::ShowWorkspaceWallpaper),
            ("Show wallpaper", Action::ShowWorkspaceWallpaper),
            ("显示壁纸", Action::ShowWorkspaceWallpaper),
            ("wallpaper:hide", Action::HideWorkspaceWallpaper),
            ("Hide wallpaper", Action::HideWorkspaceWallpaper),
            ("隐藏壁纸", Action::HideWorkspaceWallpaper),
            ("wallpaper:toggle", Action::ToggleWorkspaceWallpaper),
            ("wallpaper:motion", Action::ToggleWallpaperAnimation),
            ("wallpaper:next", Action::NextWallpaper),
            ("wallpaper:previous", Action::PreviousWallpaper),
        ] {
            let rows = gather(&Query::parse(text, PaletteMode::All), &keys, &[], &[], 40);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].accept, Accept::Action(action), "{text}");
        }
        for action in [
            Action::ShowWorkspaceWallpaper,
            Action::HideWorkspaceWallpaper,
        ] {
            assert!(keys.binding_display(&action).is_empty());
            assert_eq!(
                Action::from_config_key(action.config_key().unwrap()),
                Some(action)
            );
            assert!(!action.available_in_safe_mode());
        }
    }

    #[test]
    fn editor_overflow_cannot_authorize_a_valid_history_prefix() {
        let limit = MAX_PALETTE_QUERY_CHARS as usize;
        let mode = PaletteMode::History;
        let input = "within:7d older:24h";
        let padded = format!("{input:limit$}");
        assert_eq!(Query::from_editor(&padded, mode).unwrap().text, padded);
        for suffix in [" ", " o", " older:0d"] {
            assert!(Query::from_editor(&format!("{padded}{suffix}"), mode).is_none());
        }
        assert!(Query::from_editor(&"界".repeat(limit), mode).is_some());
        assert!(Query::from_editor(&"🌎".repeat(limit), mode).is_none());
    }

    #[test]
    fn timed_duplicate_uses_the_saved_run_for_the_whole_row() {
        let mut row = HistoryEntry::new("cargo test", Some("/newer"), Some(101)).unwrap();
        row.attach_recorded(jterm_core::command_history::CommandHistoryRecord {
            command: "cargo test".into(),
            cwd: Some("/repo".into()),
            exit_code: 0,
            end_time_ms: Some(20),
        });
        let history = [row];
        let matches =
            |query| HistoryMatches::search_at(query, &history, Some(60_020)).page(&history, 0, 10);
        for (query, expected) in [
            ("within:1m exit:0 dir:/repo", "/repo"),
            ("exit:101 dir:/newer", "/newer"),
        ] {
            let results = matches(query);
            assert_eq!(results.len(), 1);
            let selected = &results[0];
            assert!(selected.sublabel.as_deref().unwrap().contains(expected));
            assert_eq!(
                HistoryEntry::directory_for_copy(&history, &selected.accept),
                Some(expected)
            );
        }
        assert!(matches("within:1m exit:101").is_empty());
        assert!(matches("within:1m dir:/newer").is_empty());
        assert!(matches("older:1m").is_empty());
    }

    #[test]
    fn age_filters_intersect_and_preserve_the_recorded_directory_and_row_identity() {
        let now = 10 * 86_400_000;
        let make = |command: &str, ended_at| {
            HistoryEntry::from_record(jterm_core::command_history::CommandHistoryRecord {
                command: command.into(),
                cwd: Some("/work/项目 folder".into()),
                exit_code: 1,
                end_time_ms: ended_at,
            })
            .unwrap()
        };
        let rows = vec![
            make("recent", Some(now - 3_600_000)),
            make("week", Some(now - 7 * 86_400_000)),
            make("unknown", None),
            make("future", Some(now + 1)),
        ];
        for (query, expected) in [
            ("within:24h", vec!["recent"]),
            ("近：8天 older:1d", vec!["week"]),
            ("within:2d within:24h status:failed", vec!["recent"]),
        ] {
            let matches = HistoryMatches::search_at(query, &rows, Some(now)).page(&rows, 0, 20);
            assert_eq!(
                matches
                    .iter()
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{query}"
            );
            assert_eq!(
                HistoryEntry::directory_for_copy(&rows, &matches[0].accept),
                Some("/work/项目 folder")
            );
        }
        for query in [
            "within:",
            "older:0d",
            "within:1q",
            "-within:1d",
            "within:1dgarbage",
        ] {
            let matches = HistoryMatches::search_at(query, &rows, Some(now)).page(&rows, 0, 20);
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].accept, Accept::Unavailable);
            assert_eq!(matches[0].label, history_age::HINT);
        }
        assert_eq!(
            HistoryEntry::directory_for_copy(&rows, &Accept::TypeCommand(Arc::from("recent"))),
            None
        );
        let escaped = HistoryFilter::parse("-- within:24h").unwrap();
        assert!(!escaped.0.age.active());
        assert_eq!(escaped.1, "within:24h");
    }

    #[test]
    fn workspace_actions_are_discoverable_without_reserving_terminal_keys() {
        let map = KeybindingMap::from_defaults();
        for (query, action) in [
            ("复制当前目录", Action::CopyCurrentDirectory),
            ("复制工作目录", Action::CopyCurrentDirectory),
            ("切换壁纸", Action::ToggleWorkspaceWallpaper),
            ("切换壁纸动画", Action::ToggleWallpaperAnimation),
            ("壁纸动画", Action::ToggleWallpaperAnimation),
            ("下一张壁纸", Action::NextWallpaper),
            ("上一张壁纸", Action::PreviousWallpaper),
        ] {
            assert_eq!(chinese_terminal_action(query), Some(action));
            for query in [query, action.name()] {
                let results = gather(&Query::parse(query, PaletteMode::All), &map, &[], &[], 12);
                assert_eq!(
                    results.first().map(|entry| &entry.accept),
                    Some(&Accept::Action(action)),
                    "{query}"
                );
            }
            assert!(map.binding_display(&action).is_empty());
            assert_eq!(
                Action::from_config_key(action.config_key().unwrap()),
                Some(action)
            );
        }
    }

    #[test]
    fn codex_cli_command_filters_without_launching() {
        let action = Action::OpenCodexSessions;
        assert_eq!(Action::from_config_key("open_codex_sessions"), Some(action));
        for text in ["codex", "codex cli", "codex sidebar", ">Codex CLI", "Codex"] {
            let results = gather(
                &Query::parse(text, PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &[],
                &[],
                12,
            );
            assert_eq!(
                results.first().map(|entry| &entry.accept),
                Some(&Accept::Action(action))
            );
        }
    }

    #[test]
    fn codex_ide_opens_the_project_chooser_separately_from_cli_search() {
        let action = Action::OpenCodexIde;
        assert_eq!(Action::from_config_key("open_codex_ide"), Some(action));
        let defaults = KeybindingMap::from_defaults();
        assert!(defaults.binding_display(&action).is_empty());
        for text in ["codex ide", ">Codex IDE"] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                12,
            );
            assert_eq!(
                entries.first().map(|entry| &entry.accept),
                Some(&Accept::Action(action))
            );
        }
    }

    #[test]
    fn chinese_terminal_phrases_select_existing_actions_by_layout() {
        let defaults = KeybindingMap::from_defaults();
        for (text, action) in [
            ("快速提取", Action::QuickSelect),
            ("查找文本", Action::ToggleSearch),
            ("跨块 搜索", Action::CrossBlockSearch),
            ("命令历史", Action::HistoryPalette),
            ("新建标签页", Action::NewTab),
            ("上一个标签页", Action::PrevTab),
            ("下一个标签", Action::NextTab),
            ("最近标签", Action::SwitchToLastUsedTab),
            ("左右分屏", Action::SplitHorizontal),
            ("上下　分屏", Action::SplitVertical),
            ("缩放窗格", Action::TogglePaneZoom),
            ("放大字体", Action::FontIncrease),
            ("减小字号", Action::FontDecrease),
            ("重置字号", Action::FontReset),
            ("打开设置", Action::ToggleSettings),
            ("已保存窗口", Action::SavedWindows),
            ("恢复窗口", Action::SavedWindows),
            ("> 快速选择", Action::QuickSelect),
        ] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                1,
            );
            assert_eq!(
                entries.first().map(|e| &e.accept),
                Some(&Accept::Action(action)),
                "{text}"
            );
        }
        for raw in ["@左右分屏", ":左右分屏", "?左右分屏"] {
            let entries = gather(&Query::parse(raw, PaletteMode::All), &defaults, &[], &[], 8);
            assert!(!entries
                .iter()
                .any(|e| matches!(e.accept, Accept::Action(_))));
        }
        for text in [
            "分屏",
            "左右分屏 1",
            "打开设置项",
            "查找\n文本",
            "跨块\u{200B}搜索",
            "关闭标签页",
            "?快速提取",
            "@快速提取",
            ":快速提取",
        ] {
            assert_eq!(chinese_terminal_action(text), None, "{text:?}");
        }
    }

    #[test]
    fn agent_queries_prefer_the_requested_action_in_either_word_order() {
        let defaults = KeybindingMap::from_defaults();
        for (text, action) in [
            ("新建Codex CLI", Action::OpenCodexCli),
            ("恢复 Codex", Action::ResumeCodexCli),
            ("打开 AGY", Action::OpenAgyCli),
            ("继续Antigravity CLI", Action::ResumeAgyCli),
            ("打开Codex IDE", Action::OpenCodexIde),
            ("Codex CLI新建", Action::OpenCodexCli),
            ("AGY 打开", Action::OpenAgyCli),
            ("Codex继续", Action::ResumeCodexCli),
            ("Antigravity CLI 恢复", Action::ResumeAgyCli),
            ("Codex IDE打开", Action::OpenCodexIde),
            ("continue codex", Action::ResumeCodexCli),
            ("codex cli continue", Action::ResumeCodexCli),
            ("new codex", Action::OpenCodexCli),
            (">Codex  Open", Action::OpenCodexCli),
            ("codex cli resume", Action::ResumeCodexCli),
            ("codex resume --last", Action::ResumeCodexCli),
            ("codex --last", Action::ResumeCodexCli),
            ("agy resume", Action::ResumeAgyCli),
            ("agy --continue", Action::ResumeAgyCli),
            ("continue Antigravity", Action::ResumeAgyCli),
            ("Open Antigravity CLI", Action::OpenAgyCli),
            ("new agy", Action::OpenAgyCli),
            ("codex cli", Action::OpenCodexSessions),
            ("open codex ide", Action::OpenCodexIde),
        ] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                1,
            );
            assert_eq!(
                entries.first().map(|e| &e.accept),
                Some(&Accept::Action(action)),
                "{text}"
            );
        }
    }

    #[test]
    fn exact_agent_queries_never_infer_arguments_or_override_other_sources() {
        for text in [
            "新建",
            "新建Codex继续",
            "Codex IDE恢复",
            "Codex --continue",
            "agy --continue打开",
            "Codex\n新建",
            "Codex CLI 新建 项目",
            "打开 Codex IDE extra",
            "继续 agy --continue",
            "恢复codex 项目",
            "恢复\ncodex",
            "codex resume uuid",
            "codex resume --last prompt",
            "agy --continue extra",
            "new\ncodex",
            "codex\u{202e} ide",
            "resume c",
            "codex ide new",
        ] {
            assert_eq!(preferred_agent_action(text), None, "{text:?}");
        }
        let defaults = KeybindingMap::from_defaults();
        for prefix in ["@", "?", ":"] {
            let q = Query::parse(&format!("{prefix}new codex"), PaletteMode::All);
            let entries = gather(&q, &defaults, &[], &[], 12);
            assert!(!entries
                .iter()
                .any(|e| matches!(e.accept, Accept::Action(_))));
        }
    }

    #[test]
    fn saved_windows_is_searchable_without_reserving_a_key_or_bypassing_safe_mode() {
        let action = Action::SavedWindows;
        let defaults = KeybindingMap::from_defaults();
        assert_eq!(Action::from_config_key("saved_windows"), Some(action));
        assert!(defaults.binding_display(&action).is_empty());
        assert!(!action.available_in_safe_mode());
        let entries = gather(
            &Query::parse("Saved windows", PaletteMode::All),
            &defaults,
            &[],
            &[],
            1,
        );
        assert_eq!(entries[0].accept, Accept::Action(action));
    }

    #[test]
    fn native_cli_launch_is_explicit_chordless_and_separate_from_browsing() {
        let defaults = KeybindingMap::from_defaults();
        for (action, key, queries) in [
            (
                Action::OpenCodexCli,
                "open_codex_cli",
                ["open codex", "open codex cli"],
            ),
            (Action::OpenAgyCli, "open_agy_cli", ["agy", "antigravity"]),
            (
                Action::ResumeCodexCli,
                "resume_codex_cli",
                ["resume codex", "resume codex cli"],
            ),
            (
                Action::ResumeAgyCli,
                "resume_agy_cli",
                ["resume agy", "resume agy cli"],
            ),
        ] {
            assert_eq!(Action::from_config_key(key), Some(action));
            assert!(defaults.binding_display(&action).is_empty());
            assert!(!action.available_in_safe_mode());
            for text in [action.name(), queries[0], queries[1]] {
                let entries = gather(
                    &Query::parse(text, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    12,
                );
                assert_eq!(entries[0].accept, Accept::Action(action));
            }
            for text in ["", "> "] {
                let entries = gather(
                    &Query::parse(text, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    256,
                );
                assert!(!entries
                    .iter()
                    .any(|entry| entry.accept == Accept::Action(action)));
            }
        }
    }

    #[test]
    fn new_tab_mode_palette_contract() {
        use crate::config::TerminalMode;
        let defaults = KeybindingMap::from_defaults();
        for (action, label, mode) in [
            (Action::NewShellTab, "New Shell tab", TerminalMode::Vte),
            (Action::NewBlockTab, "New Block tab", TerminalMode::Block),
            (
                Action::NewUnifiedTab,
                "New Unified tab",
                TerminalMode::Unified,
            ),
            (Action::NewChatTab, "New Chat tab", TerminalMode::Chat),
        ] {
            assert_eq!(action.name(), label);
            assert_eq!(action.new_tab_mode(), Some(mode));
            assert!(!action.available_in_safe_mode());
            for query in [label.to_string(), format!("> {label}")] {
                let entries = gather(
                    &Query::parse(&query, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    100,
                );
                assert!(
                    matches!(entries.first().map(|entry| &entry.accept), Some(Accept::Action(found)) if *found == action)
                );
            }
        }
        assert_eq!(Action::NewTab.new_tab_mode(), None);
        assert!(Action::NewTab.available_in_safe_mode());
    }

    #[test]
    fn block_recovery_and_failed_navigation_actions_reach_palette_dispatch() {
        let bindings = KeybindingMap::from_defaults();
        for action in [
            Action::UndoClearBlocks,
            Action::JumpToPrevFailed,
            Action::JumpToNextFailed,
            // Folding is only reachable per card, by its chevron. These are how
            // a keyboard user triages a long session at all.
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::CollapseSelectedBlocks,
            Action::ExpandSelectedBlocks,
            Action::ToggleBlockCollapsed,
        ] {
            let entries = gather(
                &Query {
                    mode: PaletteMode::Commands,
                    text: action.name().to_string(),
                },
                &bindings,
                &[],
                &[],
                100,
            );
            assert!(entries
                .iter()
                .any(|entry| matches!(&entry.accept, Accept::Action(found) if *found == action)));
        }
    }

    #[test]
    fn indexed_remote_actions_are_visible_in_the_command_palette() {
        let bindings = KeybindingMap::from_defaults();
        for action in [Action::ConnectRemote(0), Action::ConnectRemote(8)] {
            let entries = gather(
                &Query {
                    mode: PaletteMode::Commands,
                    text: action.name().to_string(),
                },
                &bindings,
                &[],
                &[],
                100,
            );
            assert!(entries
                .iter()
                .any(|entry| matches!(&entry.accept, Accept::Action(found) if *found == action)));
        }
    }

    #[test]
    fn remote_desktop_search_ranks_the_native_viewer_action_first() {
        for query in ["Remote desktop", ">Remote desktop"] {
            let results = gather(
                &Query::parse(query, PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &[],
                &[],
                12,
            );
            assert_eq!(
                results.first().map(|entry| &entry.accept),
                Some(&Accept::Action(Action::ShowRemoteDesktop))
            );
        }
    }

    #[test]
    fn prefixes_select_sources() {
        assert_eq!(
            Query::parse("  @ cargo", PaletteMode::All),
            Query {
                mode: PaletteMode::History,
                text: "cargo".into()
            }
        );
        assert_eq!(
            Query::parse(":deploy", PaletteMode::All).mode,
            PaletteMode::Workflows
        );
        assert_eq!(
            Query::parse("? explain", PaletteMode::All).mode,
            PaletteMode::Ai
        );
        assert_eq!(
            Query::parse("> close", PaletteMode::All).mode,
            PaletteMode::Commands
        );
    }

    #[test]
    fn fuzzy_actions_are_ranked_and_limited() {
        let entries = gather(
            &Query::parse("> newtab", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &[],
            &[],
            5,
        );
        assert!(!entries.is_empty());
        assert!(entries[0].label.to_ascii_lowercase().contains("new tab"));
        assert!(entries.len() <= 5);
    }

    #[test]
    fn ai_query_never_auto_executes() {
        let entries = gather(
            &Query::parse("? list large files", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &[],
            &[],
            10,
        );
        assert!(matches!(&entries[0].accept, Accept::AskAi(text) if text == "list large files"));
    }

    #[test]
    fn ai_query_labels_are_safe_but_the_model_request_stays_exact() {
        let request = "list\n\u{202e}\u{fff0}\u{e0080}files";
        let entries = gather(
            &Query::parse(&format!("? {request}"), PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &[],
            &[],
            10,
        );

        assert_eq!(entries[0].label, "Ask AI: list����files");
        assert!(matches!(&entries[0].accept, Accept::AskAi(text) if text == request));
    }

    #[test]
    fn ai_guidance_is_not_activatable() {
        for (text, guidance) in [
            (String::new(), "Type a natural-language request"),
            ("x".repeat(MAX_AI_QUERY_BYTES + 1), "too large"),
        ] {
            let query = Query {
                mode: PaletteMode::Ai,
                text,
            };
            let entries = gather(&query, &KeybindingMap::from_defaults(), &[], &[], 10);

            assert!(entries[0].label.contains(guidance));
            assert!(!entries[0].accept.is_available());
        }
    }

    /// A workflow row is addressed by the file it came from, not by its index
    /// in a list that a rescan can reorder — and a workflow the loader did not
    /// stamp with a path (one built in memory) has no address, so it is not
    /// offered at all.
    #[test]
    fn a_workflow_row_is_addressed_by_the_file_it_came_from() {
        let listed = Workflow {
            name: "Deploy".to_string(),
            description: "Ship a service".to_string(),
            command: "deploy {{service}}".to_string(),
            tags: vec!["ops".to_string()],
            shell: None,
            args: Vec::new(),
            source_path: Some(PathBuf::from("/w/deploy.toml")),
        };
        let pathless = Workflow {
            name: "In memory".to_string(),
            source_path: None,
            ..listed.clone()
        };

        let entries = gather(
            &Query::parse(":", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &[],
            &[listed, pathless],
            10,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "\u{2699} Deploy");
        assert_eq!(entries[0].right.as_deref(), Some(":ops"));
        assert!(
            matches!(&entries[0].accept, Accept::PrepareWorkflow(path) if path == std::path::Path::new("/w/deploy.toml"))
        );
    }

    #[test]
    fn history_palette_rejects_visual_spoofing_and_bounds_labels() {
        let path = std::env::temp_dir().join(format!(
            "forge-palette-history-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let safe = "x".repeat(600);
        let contents = format!(
            "{}\n{}\n",
            serde_json::json!({"command": safe, "exit_code": 0}),
            serde_json::json!({"command": "echo safe\u{202e}txt", "exit_code": 0})
        );
        std::fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let history: Vec<HistoryEntry> = jterm_core::command_history::read_recent(&path, 10)
            .unwrap()
            .into_iter()
            .filter_map(HistoryEntry::from_record)
            .collect();
        let entries = gather(
            &Query::parse("@", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &history,
            &[],
            10,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label.chars().count(), 513);
        assert!(entries[0].label.ends_with('…'));
        assert!(matches!(&entries[0].accept, Accept::TypeCommand(command) if command.len() == 600));
        let _ = std::fs::remove_file(path);
    }

    fn history_rows(command: &str) -> Vec<Entry> {
        gather(
            &Query::parse("@", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &HistoryEntry::new(command, None, None)
                .into_iter()
                .collect::<Vec<_>>(),
            &[],
            10,
        )
    }

    #[test]
    fn history_palette_excludes_multiline_commands_from_recall() {
        assert!(history_rows("printf one\nprintf two").is_empty());
    }

    #[test]
    fn history_palette_clips_only_the_label_at_a_character_boundary() {
        let label = "界".repeat(512);
        let command = format!("{label}🙂");
        let entries = history_rows(&command);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, format!("{label}…"));
        assert_eq!(entries[0].accept, Accept::TypeCommand(command.into()));
    }

    #[test]
    fn workflow_palette_filters_the_full_library_before_limiting_rows() {
        let workflows: Vec<_> = (0..120)
            .map(|id| Workflow {
                name: format!("workflow-{id}"),
                description: String::new(),
                command: if id == 119 { "lsof" } else { "echo" }.into(),
                tags: vec![],
                shell: None,
                args: vec![],
                source_path: Some(format!("/w/{id}.toml").into()),
            })
            .collect();
        let bindings = KeybindingMap::from_defaults();
        let rows = |query| {
            gather(
                &Query::parse(query, PaletteMode::Workflows),
                &bindings,
                &[],
                &workflows,
                100,
            )
        };
        assert_eq!(rows("").len(), 100);
        let filtered = rows("lsof");
        assert_eq!(filtered.len(), 1);
        assert_eq!(
            filtered[0].accept,
            Accept::PrepareWorkflow("/w/119.toml".into())
        );
        assert!(rows("missing").is_empty());
    }

    #[test]
    fn history_filters_combine_metadata_with_full_command_search() {
        let history = [
            HistoryEntry::new("cargo fmt", Some("/work/应用 tests"), Some(0)).unwrap(),
            HistoryEntry::new("  cargo test --lib  ", Some("/work/应用 tests"), Some(101)).unwrap(),
            HistoryEntry::new("cargo test --doc", None, None).unwrap(),
            HistoryEntry::new("printf 'success'", Some("/work/other"), Some(2)).unwrap(),
        ];
        let bindings = KeybindingMap::from_defaults();
        let commands = |query| {
            gather(
                &Query::parse(query, PaletteMode::History),
                &bindings,
                &history,
                &[],
                10,
            )
            .into_iter()
            .map(|entry| entry.accept)
            .collect::<Vec<_>>()
        };
        let command = |i: usize| Accept::TypeCommand(history[i].command.clone());
        assert_eq!(commands("@status:failed"), [command(1), command(3)]);
        assert_eq!(
            commands("状态：失败 目录：\"应用 tests\" --lib"),
            [command(1)]
        );
        assert_eq!(commands("@cwd:/work exit:101 cargo"), [command(1)]);
        assert_eq!(commands("退出码：0"), [command(0)]);
        assert_eq!(commands("status:ok"), [command(0)]);
        assert_eq!(commands("status:unknown"), [command(2)]);
        assert!(commands("status:unknown cwd:work").is_empty());
        assert!(commands("exit:101 cwd:/Work").is_empty());
    }

    #[test]
    fn history_literals_match_only_the_requested_field_and_preserve_insertion() {
        let exact = format!("  cargo test --lib {}验证  ", "界".repeat(600));
        let history = [
            HistoryEntry::new(&exact, Some("/项目/应用 tests"), Some(101)).unwrap(),
            HistoryEntry::new("cargo test --doc", Some("/项目/缓存"), Some(101)).unwrap(),
            HistoryEntry::new("Cargo test --lib", None, None).unwrap(),
            HistoryEntry::new("cargo  test --lib", Some("/cargo test"), Some(0)).unwrap(),
            HistoryEntry::new("cargo test --lib", None, Some(0)).unwrap(),
        ];
        let bindings = KeybindingMap::from_defaults();
        let search = |text| {
            gather(
                &Query::parse(text, PaletteMode::History),
                &bindings,
                &history,
                &[],
                10,
            )
            .into_iter()
            .map(|entry| entry.accept)
            .collect::<Vec<_>>()
        };
        let item = |i: usize| Accept::TypeCommand(history[i].command.clone());
        assert_eq!(search(r#"cmd:"cargo test""#), [item(0), item(1), item(4)]);
        assert_eq!(
            search(r#"@命令：“cargo test” -命令：--doc 命令:验证"#),
            [item(0)]
        );
        assert_eq!(search(r#"cmd:"cargo  test""#), [item(3)]);
        assert_eq!(
            search(r#"@cmd:"  cargo" cmd:"验证  ""#),
            [Accept::TypeCommand(exact.into())]
        );
        assert_eq!(
            search(r#"@status:failed -cwd:缓存 cwd:"应用 tests" cmd:cargo -cmd:doc 验证"#),
            [item(0)]
        );
        assert_eq!(
            search(r#"@-目录：“应用 tests” -cwd:缓存 -cmd:"cargo  test""#),
            [item(2), item(4)]
        );
        assert!(search("cmd:success").is_empty());
        assert!(search("cmd:cargo -cmd:cargo").is_empty());
    }

    #[test]
    fn history_directory_scopes_match_whole_paths_and_compose_with_exclusions() {
        let exact = format!("  cargo test --lib {}  ", "验".repeat(600));
        let rows = [
            (exact.as_str(), Some("/work/应用 tests/"), 101),
            ("cargo src", Some("/work/应用 tests/src"), 0),
            ("cargo tmp", Some("/work/应用 tests/tmp/build"), 101),
            ("cargo similar", Some("/work/应用 tests-old"), 0),
            ("cargo nested", Some("/other/work/应用 tests"), 0),
            ("echo /work/应用 tests", None, 0),
        ]
        .map(|(cmd, cwd, code)| HistoryEntry::new(cmd, cwd, Some(code)).unwrap());
        let selected = |query| {
            let query = Query::parse(query, PaletteMode::History);
            HistoryMatches::search(&query.text, &rows)
                .page(&rows, 0, 100)
                .into_iter()
                .map(|row| row.accept)
                .collect::<Vec<_>>()
        };
        let cmd = |i: usize| Accept::TypeCommand(rows[i].command().clone());
        assert_eq!(selected(r#"@dir:"/work/应用 tests""#), [cmd(0)]);
        assert_eq!(selected("精确目录：“/work/应用 tests/”"), [cmd(0)]);
        assert_eq!(
            selected(r#"tree:"/work/应用 tests/""#),
            [cmd(0), cmd(1), cmd(2)]
        );
        assert_eq!(
            selected("目录树：“/work/应用 tests” -精确目录：“/work/应用 tests” -目录树：“/work/应用 tests/tmp”"),
            [cmd(1)]
        );
        assert_eq!(
            selected(r#"@status:failed tree:/work -tree:"/work/应用 tests/tmp" cmd:cargo --lib"#),
            [Accept::TypeCommand(exact.into())]
        );
        assert_eq!(selected(r#"-dir:"/work/应用 tests" -cwd:应用"#), [cmd(5)]);
        assert_eq!(selected("-tree:/"), [cmd(5)]);
        assert_eq!(selected(r#"cwd:"/work/应用 tests""#).len(), 5);
    }

    #[test]
    fn history_directory_boundaries_are_lexical_and_platform_independent() {
        for (cwd, directory, exact, tree) in [
            ("/", "/", true, true),
            ("/app", "/", false, true),
            ("app", "/", false, false),
            ("/app/", "/app", true, true),
            ("/app/lib", "/app/", false, true),
            ("/apple", "/app", false, false),
            ("/App", "/app", false, false),
            ("/应用", "/ab", false, false),
            (r"/app\lib", "/app", false, false),
            (r"C:\app\", "C:/app", true, true),
            (r"C:\app\lib", "C:/app/", false, true),
            (r"C:\apple", r"C:\app", false, false),
            (r"C:\app", "C:/", false, true),
            (r"D:\app", "C:/", false, false),
            (r"C:app", "C:/", false, false),
            (r"\\host\share\lib", "//host/share", false, true),
            (r"\\host\share2", "//host/share", false, false),
        ] {
            assert_eq!(
                directory_matches(cwd, directory, false),
                exact,
                "{cwd} {directory}"
            );
            assert_eq!(
                directory_matches(cwd, directory, true),
                tree,
                "{cwd} {directory}"
            );
        }
    }

    #[test]
    fn history_literals_are_bounded_and_end_at_the_first_free_token() {
        let repeated = "cmd:ok ".repeat(MAX_HISTORY_TEXT_FILTERS);
        assert!(HistoryFilter::parse(&repeated).is_ok());
        assert!(HistoryFilter::parse(&format!("{repeated}-cwd:tmp")).is_err());
        assert!(HistoryFilter::parse(&format!("{repeated}-tree:/tmp")).is_err());
        for (text, remaining) in [
            ("cmd:ok -- -cmd:fail", "-cmd:fail"),
            ("-- dir:/app", "dir:/app"),
            ("echo tree:/app", "echo tree:/app"),
            ("-- cmd:ok", "cmd:ok"),
            ("git -cmd:fail", "git -cmd:fail"),
            ("-命令：失败 部署   目录：项目", "部署   目录：项目"),
        ] {
            assert_eq!(HistoryFilter::parse(text).unwrap().1, remaining);
        }
    }

    #[test]
    fn history_outcomes_follow_block_failure_and_stop_rules() {
        let history = [130, 141, 143, 147, 148, 149, 150, 137]
            .map(|code| HistoryEntry::new(&format!("exit {code}"), None, Some(code)).unwrap());
        let bindings = KeybindingMap::from_defaults();
        let search = |text| {
            gather(
                &Query::parse(text, PaletteMode::History),
                &bindings,
                &history,
                &[],
                10,
            )
        };
        assert_eq!(search("status:interrupted").len(), 7);
        assert_eq!(search("状态：中断").len(), 7);
        let failures = search("status:failed");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].label, "exit 137");
        assert_eq!(search("exit:130")[0].label, "exit 130");
    }

    #[test]
    fn invalid_history_filters_are_inert_and_escapable() {
        let bindings = KeybindingMap::from_defaults();
        let history = [HistoryEntry::new("status:broken", None, Some(1)).unwrap()];
        let search = |query| {
            gather(
                &Query::parse(query, PaletteMode::All),
                &bindings,
                &history,
                &[],
                10,
            )
        };
        for query in [
            "@status:",
            "@status:broken",
            "@cwd:",
            "@cmd:",
            "@-命令：",
            "@-cwd:",
            r#"@cmd:"   ""#,
            r#"@-cmd:"missing"#,
            "@目录：“未闭合",
            "@-命令：“有 空格”粘连",
            "@exit:not-a-code",
            "@status:ok exit:1",
            "@cwd:a cwd:b",
            "@tree:/work dir:/work",
            "@精确目录：/tmp cwd:/tmp",
            "@dir:",
            "@-tree:",
            "@-精确目录：“ ”",
            "@目录树：“未闭合",
            "@cwd:\"unclosed",
            "@cwd:\"a\"b",
            "@exit:2147483648",
        ] {
            let rows = search(query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].accept, Accept::Unavailable, "{query}");
        }
        let literal = Accept::TypeCommand("status:broken".into());
        assert_eq!(search("@-- status:broken")[0].accept, literal);
        assert!(search("status:broken")
            .iter()
            .any(|item| item.accept == literal));
        assert_eq!(
            search("? status:broken")[0].accept,
            Accept::AskAi("status:broken".into())
        );
    }

    #[test]
    fn history_directory_filter_uses_only_safe_unclipped_metadata() {
        let long = format!("/{}藏在末尾", "路".repeat(300));
        let huge = format!("/{}藏在末尾", "x".repeat(16384));
        let history = [long.as_str(), &huge, "/藏在末尾\u{202e}", "/藏在末尾\n"]
            .map(|cwd| HistoryEntry::new("echo hi", Some(cwd), None).unwrap());
        let results = gather(
            &Query::parse("@cwd:藏在末尾", PaletteMode::All),
            &KeybindingMap::from_defaults(),
            &history,
            &[],
            5,
        );
        assert_eq!(results.len(), 1);
        assert!(results[0].sublabel.as_ref().unwrap().ends_with('…'));
        assert_eq!(
            HistoryMatches::search(&format!("dir:{long}"), &history).len(),
            1
        );
        assert_eq!(HistoryMatches::search("tree:/", &history).len(), 1);
        assert_eq!(HistoryMatches::search("-tree:/", &history).len(), 3);
    }

    #[test]
    fn ranked_history_limit_matches_a_full_stable_sort() {
        let mut history: Vec<_> = (0..2000)
            .map(|i| HistoryEntry::new(&format!("cargo run {i} --test"), None, Some(1)).unwrap())
            .collect();
        history.push(HistoryEntry::new("cargo test", None, Some(1)).unwrap());
        let bindings = KeybindingMap::from_defaults();
        for text in ["@", "@status:failed", "@cargo test", "@exit:1 ct"] {
            let query = Query::parse(text, PaletteMode::All);
            let rows = |limit| gather(&query, &bindings, &history, &[], limit);
            let all = rows(history.len());
            assert_eq!(all.len(), history.len());
            assert!(all.windows(2).all(|pair| pair[0].score >= pair[1].score));
            if text == "@cargo test" {
                assert_eq!(all[0].label, "cargo test");
                assert!(matches!(&all[0].accept, Accept::TypeCommand(command)
                    if Arc::ptr_eq(command, history.last().unwrap().command())));
            }
            for limit in [0, 1, 100] {
                assert_eq!(rows(limit), all[..limit]);
            }
        }
    }

    #[test]
    fn history_search_reaches_past_clipped_labels_without_changing_inserted_text() {
        for prefix in ["x".repeat(8192), "界".repeat(4096), "x".repeat(40_000)] {
            let command = format!("echo {prefix} --needle-after-preview");
            let history = vec![HistoryEntry::new(&command, None, Some(0)).unwrap()];
            let entries = gather(
                &Query::parse("@needle-after-preview", PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert_eq!(entries.len(), 1);
            assert!(!entries[0].label.contains("needle-after-preview"));
            assert!(
                matches!(&entries[0].accept, Accept::TypeCommand(value) if value.as_ref() == command)
            );
            // A pasted full command must also avoid a quadratic score pass.
            let exact = gather(
                &Query {
                    mode: PaletteMode::History,
                    text: command.clone(),
                },
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert_eq!(exact.len(), 1);
            let missing = gather(
                &Query::parse("@definitely-absent", PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert!(missing.is_empty());
        }
    }

    #[test]
    fn palette_prefilter_preserves_skim_scores_and_detail_only_matches() {
        for needle in [
            "", "gt", "GT", "gT", "g g", "部署", "Ê", "🚀", "あ", "bogus",
        ] {
            let matcher = matcher_for(needle);
            // "ぁア" includes the bytes of "あ" in order across two scalars.
            for label in ["", "GIT", "Git Tag", "go get", "部署 🚀", "Être", "ぁア"] {
                for detail in [None, Some("success · /GIT/部署"), Some("🚀 Go Test")] {
                    let expected = matcher
                        .fuzzy_match(label, needle)
                        .max(
                            detail
                                .and_then(|s| matcher.fuzzy_match(s, needle))
                                .map(|n| n / 2),
                        )
                        .map(|n| 42 + n * FUZZY_SCORE_WEIGHT);
                    assert_eq!(
                        match_score(&matcher, needle, label, detail, 42),
                        expected,
                        "{needle:?} in {label:?} / {detail:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn bounded_matcher_preserves_short_query_scores() {
        let original = SkimMatcherV2::default().smart_case();
        for needle in ["nt", "cargo", "ct", "部署", "missing", ""] {
            let max_columns = (64 * 1024 / needle.len().max(1)).max(1);
            let bounded = SkimMatcherV2::default()
                .smart_case()
                .element_limit(max_columns * 2);
            for text in ["New tab", "cargo test --release", "cargo build", "部署检查"] {
                assert_eq!(
                    bounded.fuzzy_match(text, needle),
                    original.fuzzy_match(text, needle)
                );
            }
        }
    }
}
