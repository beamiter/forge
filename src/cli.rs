//! Dependency-light command-line contract.  Parsing and utility commands run
//! before GTK initialisation so they also work over SSH and in CI.

use gtk4::glib;
use serde::Serialize;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::config::{
    choose_shell_argv, config_file_path, load_config, validate_config_contents, ConfigIssue,
    ConfigIssueLevel,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Block,
    Chat,
    Vte,
    Unified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportFormat {
    Human,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowListFormat {
    Human,
    Json,
    Ids,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InspectionFormat {
    Human,
    Json { layouts: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchOptions {
    pub(crate) working_directory: Option<PathBuf>,
    pub(crate) execute: Option<Vec<String>>,
    pub(crate) no_restore: bool,
    pub(crate) restore_window: Option<crate::state::SavedWindowId>,
    pub(crate) restore_tab: Option<NonZeroU32>,
    pub(crate) safe_mode: bool,
    pub(crate) mode: Option<Mode>,
    /// Open the native Vim9 workbench instead of restoring terminal tabs.
    pub(crate) ide: bool,
    /// Launch a fresh Shell window with ordinary in-terminal Vim.
    pub(crate) terminal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellIntegration {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EarlyCommand {
    Help,
    Version,
    CheckConfig(Option<PathBuf>, ReportFormat),
    Doctor(ReportFormat),
    ListWindows(WindowListFormat),
    InspectWindow(crate::state::SavedWindowId, InspectionFormat),
    RestoreConfigBackup,
    ConfigPath,
    InitConfig,
    PrintDefaultConfig,
    PrintShellIntegration(ShellIntegration),
    PrintCompletion(ShellIntegration),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ParsedArgs {
    config: Option<PathBuf>,
    command: Option<EarlyCommand>,
    launch: LaunchOptions,
}

static LAUNCH_OPTIONS: OnceLock<LaunchOptions> = OnceLock::new();

pub(crate) fn launch_options() -> &'static LaunchOptions {
    LAUNCH_OPTIONS.get_or_init(LaunchOptions::default)
}

pub(crate) const HELP: &str = r#"forge — a session-aware GTK4 terminal workspace

Usage:
  forge [OPTIONS] [DIRECTORY]
  forge --ide [--] [DIRECTORY|FILE]
  forge --terminal [--] [DIRECTORY]
  forge [OPTIONS] --execute COMMAND [ARG...]

Launch options:
  -c, --config PATH           Use an alternate config file
  -d, --working-directory PATH
                              Start in PATH (directory, or file with --ide)
  -e, --execute COMMAND ...   Run a command instead of the configured shell
      --ide                  Open the native Vim9 IDE for a directory or file
      --terminal             Start a fresh Shell with Vim in the terminal
      --mode shell|block|unified|chat
                              Override the terminal backend for this window
      --no-restore            Start a fresh workspace
      --restore-window ID     Restore only the saved window selected by ID
      --restore-tab N         Start on tab N (1-based) of that window, keeping all tabs
      --safe-mode             Use isolated VTE defaults without restore or persistence

Utilities:
      --doctor [--json]       Run headless environment diagnostics
      --list-windows [--json | --ids]
                              List saved windows, newest first
                              Use --ids for one window ID per line
      --inspect-window ID [--json [--layouts]]
                              Check saved tabs and panes without restoring
                              Add --layouts for anonymous split trees in JSON
      --check-config [PATH] [--json]
                              Validate syntax, values, and keybindings
      --restore-config-backup Restore the newest valid rotating config backup
      --config-path           Print the effective config path
      --init-config           Create a documented config without overwriting one
      --print-default-config  Print the bundled example configuration
      --shell-integration SH  Print integration for bash, zsh, fish, or pwsh
      --generate-completion SH
                              Print CLI completion for bash, zsh, fish, or pwsh
  -h, --help                  Print help
  -V, --version               Print version

Examples:
  forge ~/project
  forge --ide ~/project
  forge --terminal ~/project
  forge --ide ~/project/src/main.rs
  forge --mode block --no-restore
  forge --safe-mode
  forge -d /tmp -e bash -lc 'printf "hello\\n"'
  source <(forge --shell-integration bash)
  source <(forge --generate-completion bash)

Environment overrides include FORGE_CONFIG, FORGE_MODE, FORGE_THEME,
FORGE_FONT, FORGE_OPACITY, and FORGE_LOG.
"#;

fn set_command(parsed: &mut ParsedArgs, command: EarlyCommand) -> Result<(), String> {
    if parsed.command.is_some() {
        return Err("only one utility command may be used at a time".to_string());
    }
    parsed.command = Some(command);
    Ok(())
}

fn parse_shell(value: &str) -> Result<ShellIntegration, String> {
    match value.to_ascii_lowercase().as_str() {
        "bash" => Ok(ShellIntegration::Bash),
        "zsh" => Ok(ShellIntegration::Zsh),
        "fish" => Ok(ShellIntegration::Fish),
        "powershell" | "pwsh" | "ps1" => Ok(ShellIntegration::PowerShell),
        _ => Err(format!(
            "unsupported shell '{value}' (use bash, zsh, fish, or pwsh)"
        )),
    }
}

fn parse_mode(value: &str) -> Result<Mode, String> {
    match value.to_ascii_lowercase().as_str() {
        "block" => Ok(Mode::Block),
        "chat" => Ok(Mode::Chat),
        "shell" | "vte" => Ok(Mode::Vte),
        "unified" => Ok(Mode::Unified),
        _ => Err(format!(
            "invalid terminal presentation '{value}' (use shell, block, unified or chat)"
        )),
    }
}

fn os_to_string(value: OsString, what: &str) -> Result<String, String> {
    value
        .into_string()
        .map_err(|_| format!("{what} must be valid UTF-8"))
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<ParsedArgs, String> {
    let args: Vec<OsString> = args.into_iter().collect();
    let mut parsed = ParsedArgs::default();
    // Only standalone --ide and --terminal launches can quote a literal
    // path with --. Elsewhere -- still starts the child command.
    if let [flag, separator, path] = args.as_slice() {
        if flag == "--ide" && separator == "--" && !path.is_empty() {
            parsed.launch.ide = true;
            parsed.launch.working_directory = Some(path.into());
            return Ok(parsed);
        }
    }
    if args.first().is_some_and(|flag| flag == "--terminal") {
        let directory = match &args[1..] {
            [] => PathBuf::from("."),
            [path] if !path.is_empty() && !path.as_encoded_bytes().starts_with(b"-") => path.into(),
            [separator, path] if separator == "--" && !path.is_empty() => path.into(),
            _ => return Err("Use --terminal [--] [DIRECTORY] without other options.".into()),
        };
        parsed.launch.working_directory = Some(directory);
        parsed.launch.terminal = true;
        parsed.launch.mode = Some(Mode::Vte);
        parsed.launch.no_restore = true;
        return Ok(parsed);
    }
    let mut report_json = false;
    let mut layouts = false;
    let mut ids_only = false;
    let mut index = 0;

    while index < args.len() {
        let arg = args[index]
            .to_str()
            .ok_or_else(|| "options must be valid UTF-8".to_string())?;
        match arg {
            "-h" | "--help" => set_command(&mut parsed, EarlyCommand::Help)?,
            "-V" | "--version" => set_command(&mut parsed, EarlyCommand::Version)?,
            "--doctor" => set_command(&mut parsed, EarlyCommand::Doctor(ReportFormat::Human))?,
            "--list-windows" => set_command(
                &mut parsed,
                EarlyCommand::ListWindows(WindowListFormat::Human),
            )?,
            _ if matches!(
                arg.split_once('=').map_or(arg, |(key, _)| key),
                "--restore-window" | "--inspect-window" | "--restore-tab"
            ) =>
            {
                let (key, value) = match arg.split_once('=') {
                    Some((key, id)) => (key, Some(id)),
                    None => {
                        index += 1;
                        (arg, args.get(index).and_then(|id| id.to_str()))
                    }
                };
                if key == "--restore-tab" {
                    let tab = value
                        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|s| s.parse::<NonZeroU32>().ok())
                        .ok_or("--restore-tab requires a tab number starting at 1")?;
                    if parsed.launch.restore_tab.replace(tab).is_some() {
                        return Err("only one starting tab can be selected".into());
                    }
                } else {
                    let id = value
                        .and_then(crate::state::SavedWindowId::parse)
                        .ok_or_else(|| format!("{key} requires an ID from forge --list-windows"))?;
                    if key == "--inspect-window" {
                        set_command(
                            &mut parsed,
                            EarlyCommand::InspectWindow(id, InspectionFormat::Human),
                        )?;
                    } else if parsed.launch.restore_window.replace(id).is_some() {
                        return Err("only one saved window can be selected".into());
                    }
                }
            }
            "--restore-config-backup" => {
                set_command(&mut parsed, EarlyCommand::RestoreConfigBackup)?
            }
            "--config-path" | "--print-config-path" => {
                set_command(&mut parsed, EarlyCommand::ConfigPath)?
            }
            "--init-config" => set_command(&mut parsed, EarlyCommand::InitConfig)?,
            "--print-default-config" => set_command(&mut parsed, EarlyCommand::PrintDefaultConfig)?,
            "--json" => report_json = true,
            "--layouts" => layouts = true,
            "--ids" => ids_only = true,
            "-c" | "--config" => {
                index += 1;
                let path = args
                    .get(index)
                    .ok_or_else(|| format!("{arg} requires a path"))?;
                if path.to_string_lossy().starts_with('-') {
                    return Err(format!("{arg} requires a path"));
                }
                parsed.config = Some(PathBuf::from(path));
            }
            "--check-config" => {
                let path = args.get(index + 1).and_then(|next| {
                    (!next.to_string_lossy().starts_with('-')).then(|| PathBuf::from(next))
                });
                if path.is_some() {
                    index += 1;
                }
                set_command(
                    &mut parsed,
                    EarlyCommand::CheckConfig(path, ReportFormat::Human),
                )?;
            }
            "--shell-integration" => {
                index += 1;
                let shell = args
                    .get(index)
                    .ok_or_else(|| "--shell-integration requires a shell".to_string())?
                    .to_str()
                    .ok_or_else(|| "shell name must be valid UTF-8".to_string())?;
                set_command(
                    &mut parsed,
                    EarlyCommand::PrintShellIntegration(parse_shell(shell)?),
                )?;
            }
            "--generate-completion" | "--completion" => {
                index += 1;
                let shell = args
                    .get(index)
                    .ok_or_else(|| format!("{arg} requires a shell"))?
                    .to_str()
                    .ok_or_else(|| "shell name must be valid UTF-8".to_string())?;
                set_command(
                    &mut parsed,
                    EarlyCommand::PrintCompletion(parse_shell(shell)?),
                )?;
            }
            "--no-restore" => parsed.launch.no_restore = true,
            "--ide" => parsed.launch.ide = true,
            "--safe-mode" => {
                parsed.launch.safe_mode = true;
                parsed.launch.no_restore = true;
            }
            "-d" | "--working-directory" => {
                index += 1;
                let path = args
                    .get(index)
                    .ok_or_else(|| format!("{arg} requires a path"))?;
                parsed.launch.working_directory = Some(PathBuf::from(path));
            }
            "--mode" => {
                index += 1;
                let value = args
                    .get(index)
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| "--mode requires shell, block, unified or chat".to_string())?;
                parsed.launch.mode = Some(parse_mode(value)?);
            }
            "-e" | "--execute" | "--" => {
                let command = args[index + 1..]
                    .iter()
                    .cloned()
                    .map(|value| os_to_string(value, "command arguments"))
                    .collect::<Result<Vec<_>, _>>()?;
                if command.is_empty() {
                    return Err(format!("{arg} requires a command"));
                }
                parsed.launch.execute = Some(command);
                break;
            }
            _ if arg.starts_with("--config=") => {
                let value = arg.trim_start_matches("--config=");
                if value.is_empty() {
                    return Err("--config requires a path".to_string());
                }
                parsed.config = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--check-config=") => {
                let value = arg.trim_start_matches("--check-config=");
                if value.is_empty() {
                    return Err("--check-config requires a non-empty path".to_string());
                }
                set_command(
                    &mut parsed,
                    EarlyCommand::CheckConfig(Some(PathBuf::from(value)), ReportFormat::Human),
                )?;
            }
            _ if arg.starts_with("--shell-integration=") => {
                let value = arg.trim_start_matches("--shell-integration=");
                set_command(
                    &mut parsed,
                    EarlyCommand::PrintShellIntegration(parse_shell(value)?),
                )?;
            }
            _ if arg.starts_with("--generate-completion=") => {
                let value = arg.trim_start_matches("--generate-completion=");
                set_command(
                    &mut parsed,
                    EarlyCommand::PrintCompletion(parse_shell(value)?),
                )?;
            }
            _ if arg.starts_with("--completion=") => {
                let value = arg.trim_start_matches("--completion=");
                set_command(
                    &mut parsed,
                    EarlyCommand::PrintCompletion(parse_shell(value)?),
                )?;
            }
            _ if arg.starts_with("--mode=") => {
                parsed.launch.mode = Some(parse_mode(arg.trim_start_matches("--mode="))?);
            }
            _ if arg.starts_with("--working-directory=") => {
                let value = arg.trim_start_matches("--working-directory=");
                if value.is_empty() {
                    return Err("--working-directory requires a path".to_string());
                }
                parsed.launch.working_directory = Some(PathBuf::from(value));
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option: {arg}")),
            _ => {
                if parsed.launch.working_directory.is_some() {
                    return Err("only one working directory may be specified".to_string());
                }
                parsed.launch.working_directory = Some(PathBuf::from(&args[index]));
            }
        }
        index += 1;
    }

    // A config-check path may appear after `--json`, or before the utility
    // itself. Until we know that the selected utility is `--check-config`, the
    // general parser has to retain such a positional argument as a possible
    // GUI working directory. Reclassify that one otherwise-unused positional
    // value now so argument order does not change the command's meaning.
    if let Some(EarlyCommand::CheckConfig(path @ None, _)) = parsed.command.as_mut() {
        if parsed.launch.execute.is_none()
            && !parsed.launch.no_restore
            && !parsed.launch.safe_mode
            && parsed.launch.mode.is_none()
        {
            *path = parsed.launch.working_directory.take();
        }
    }

    if layouts && !(report_json && matches!(parsed.command, Some(EarlyCommand::InspectWindow(..))))
    {
        return Err("--layouts requires --inspect-window ID --json".into());
    }
    if ids_only {
        if report_json {
            return Err("--ids and --json cannot be combined".into());
        }
        let Some(EarlyCommand::ListWindows(format)) = &mut parsed.command else {
            return Err("--ids requires --list-windows".into());
        };
        *format = WindowListFormat::Ids;
    }
    if report_json {
        parsed.command = match parsed.command.take() {
            Some(EarlyCommand::Doctor(_)) => Some(EarlyCommand::Doctor(ReportFormat::Json)),
            Some(EarlyCommand::ListWindows(_)) => {
                Some(EarlyCommand::ListWindows(WindowListFormat::Json))
            }
            Some(EarlyCommand::InspectWindow(id, _)) => Some(EarlyCommand::InspectWindow(
                id,
                InspectionFormat::Json { layouts },
            )),
            Some(EarlyCommand::CheckConfig(path, _)) => {
                Some(EarlyCommand::CheckConfig(path, ReportFormat::Json))
            }
            Some(other) => {
                parsed.command = Some(other);
                return Err(
                    "--json is only valid with --doctor, --list-windows, --inspect-window or --check-config"
                        .to_string(),
                );
            }
            None => {
                return Err(
                    "--json requires --doctor, --list-windows, --inspect-window or --check-config"
                        .to_string(),
                )
            }
        };
    }

    if parsed.command.is_some() && parsed.launch != LaunchOptions::default() {
        return Err("launch options cannot be combined with a utility command".to_string());
    }
    if parsed.launch.restore_tab.is_some() && parsed.launch.restore_window.is_none() {
        return Err("--restore-tab requires --restore-window ID".into());
    }
    if parsed.launch.restore_window.is_some()
        && (parsed.launch.working_directory.is_some()
            || parsed.launch.no_restore
            || parsed.launch.execute.is_some()
            || parsed.launch.ide)
    {
        return Err("--restore-window cannot be combined with a directory, --no-restore, --safe-mode, --execute or --ide".into());
    }
    if parsed.launch.safe_mode {
        if parsed.launch.mode.is_some() {
            return Err("--safe-mode cannot be combined with --mode".to_string());
        }
        if parsed.launch.execute.is_some() {
            return Err("--safe-mode cannot be combined with --execute".to_string());
        }
    }
    if parsed.launch.ide
        && (parsed.launch.execute.is_some()
            || parsed.launch.mode.is_some()
            || parsed.launch.safe_mode)
    {
        return Err("--ide cannot be combined with --execute, --mode, or --safe-mode".into());
    }
    Ok(parsed)
}

fn print_issues(issues: &[ConfigIssue]) {
    for issue in issues {
        eprintln!("{issue}");
    }
}

#[derive(Serialize)]
struct JsonIssue<'a> {
    level: &'static str,
    severity: &'static str,
    path: &'a str,
    key: &'a str,
    message: &'a str,
}

fn json_issue(issue: &ConfigIssue) -> JsonIssue<'_> {
    let level = match issue.level {
        ConfigIssueLevel::Warning => "warning",
        ConfigIssueLevel::Error => "error",
    };
    JsonIssue {
        level,
        severity: level,
        path: &issue.path,
        key: &issue.path,
        message: &issue.message,
    }
}

#[derive(Serialize)]
struct ConfigReport<'a> {
    path: String,
    exists: bool,
    valid: bool,
    errors: usize,
    warnings: usize,
    issues: Vec<JsonIssue<'a>>,
}

fn unavailable_config_report(error: &std::io::Error) -> serde_json::Value {
    serde_json::json!({
        "path": null,
        "exists": null,
        "valid": false,
        "errors": 1,
        "warnings": 0,
        "issues": [{
            "level": "error", "severity": "error",
            "path": "$", "key": "$", "message": error.to_string()
        }]
    })
}

fn check_config(path: &Path, format: ReportFormat) -> bool {
    let contents = match crate::config_store::read_config_text(path) {
        Ok(Some(contents)) => contents,
        Ok(None) => {
            let err = std::io::Error::new(std::io::ErrorKind::NotFound, "file does not exist");
            if format == ReportFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({
                        "path": path.display().to_string(),
                        "exists": false,
                        "valid": false,
                        "errors": 1,
                        "warnings": 0,
                        "issues": [{
                            "level":"error", "severity":"error",
                            "path":"$", "key":"$", "message":err.to_string()
                        }]
                    })
                );
            } else {
                eprintln!("error: {}: {err}", path.display());
            }
            return false;
        }
        Err(err) => {
            if format == ReportFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({
                        "path": path.display().to_string(),
                        "exists": path.try_exists().unwrap_or(false),
                        "valid": false,
                        "errors": 1,
                        "warnings": 0,
                        "issues": [{
                            "level":"error", "severity":"error",
                            "path":"$", "key":"$", "message":err.to_string()
                        }]
                    })
                );
            } else {
                eprintln!("error: {}: {err}", path.display());
            }
            return false;
        }
    };
    match validate_config_contents(&contents) {
        Ok(issues) => {
            let errors = issues.iter().filter(|issue| issue.is_error()).count();
            let warnings = issues.len() - errors;
            if format == ReportFormat::Json {
                let json_issues = issues.iter().map(json_issue).collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&ConfigReport {
                        path: path.display().to_string(),
                        exists: true,
                        valid: errors == 0,
                        errors,
                        warnings,
                        issues: json_issues,
                    })
                    .expect("config report is serializable")
                );
            } else {
                print_issues(&issues);
                if errors == 0 {
                    println!(
                        "OK: {} ({} warning{})",
                        path.display(),
                        warnings,
                        if warnings == 1 { "" } else { "s" }
                    );
                } else {
                    eprintln!(
                        "FAILED: {} ({} error{}, {} warning{})",
                        path.display(),
                        errors,
                        if errors == 1 { "" } else { "s" },
                        warnings,
                        if warnings == 1 { "" } else { "s" }
                    );
                }
            }
            errors == 0
        }
        Err(error) => {
            let diagnostic = crate::config::config_syntax_diagnostic(&contents, &error);
            if format == ReportFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({
                        "path": path.display().to_string(),
                        "exists": true,
                        "valid": false,
                        "errors": 1,
                        "warnings": 0,
                        "issues": [{
                            "level":"error", "severity":"error",
                            "path":"$", "key":"$",
                            "line":diagnostic.line,
                            "column":diagnostic.column,
                            "message":diagnostic.message
                        }]
                    })
                );
            } else {
                // `config_syntax_diagnostic` deliberately omits TOML's source
                // excerpt so a copied diagnostic cannot disclose config values.
                match (diagnostic.line, diagnostic.column) {
                    (Some(line), Some(column)) => eprintln!(
                        "error: {}:{line}:{column}: {}",
                        path.display(),
                        diagnostic.message
                    ),
                    _ => eprintln!("error: {}: {}", path.display(), diagnostic.message),
                }
            }
            false
        }
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    crate::host::find_executable_in_path(name)
}

fn env_presence(name: &str) -> &'static str {
    if std::env::var_os(name).is_some_and(|value| !value.is_empty()) {
        "set"
    } else {
        "not set"
    }
}

/// Support-bundle mode keeps the checks useful while suppressing local paths
/// and user-authored values. It is intentionally environment-only and is not
/// advertised as a general CLI switch.
fn diagnostics_redacted() -> bool {
    std::env::var_os("FORGE_DIAGNOSTICS_REDACT")
        .is_some_and(|value| !value.is_empty() && value != "0")
}

fn diagnostic_path(path: &Path) -> String {
    if diagnostics_redacted() {
        "<config-file>".to_string()
    } else {
        path.display().to_string()
    }
}

fn command_available(name: &str, flatpak: bool) -> bool {
    if flatpak {
        crate::host::command_available(name)
    } else {
        find_on_path(name).is_some()
    }
}

fn executable_available(executable: &str, flatpak: bool) -> bool {
    let path = Path::new(executable);
    if path.components().count() <= 1 {
        return command_available(executable, flatpak);
    }
    if flatpak {
        let Ok(mut command) = crate::host::helper_command("test") else {
            return false;
        };
        command.args(["-x", executable]);
        return jterm_core::helper::bounded_command_output(
            &mut command,
            4 * 1024,
            4 * 1024,
            std::time::Duration::from_millis(500),
        )
        .is_ok_and(|output| output.status.success());
    }
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Doctor's view of the workflow library: how many load, how many search
/// locations are readable, and how many candidate files were refused.
///
/// The walk is the loader's own (`workflow_files_in` plus `load_one`), not a
/// second copy of it: the extension predicate and the per-directory caps used
/// to be re-derived here, and a second implementation of an on-disk contract
/// inside one app is how the next divergence starts.
fn workflow_discovery() -> (usize, usize, usize, usize) {
    let dirs = crate::workflows::workflow_dirs();
    let mut existing_dirs = 0;
    let mut candidate_files = 0;
    let mut parsed_files = 0;
    for dir in &dirs {
        if std::fs::read_dir(dir).is_err() {
            continue;
        }
        existing_dirs += 1;
        let candidates = crate::workflows::workflow_files_in(dir);
        candidate_files += candidates.len();
        parsed_files += candidates
            .iter()
            .filter(|path| crate::workflows::load_one(path).is_ok())
            .count();
    }
    (
        crate::workflows::load_all().len(),
        existing_dirs,
        dirs.len(),
        candidate_files.saturating_sub(parsed_files),
    )
}

fn config_backup_health() -> Result<(usize, usize, usize), crate::config_store::ConfigWriteError> {
    let mut present = 0;
    let mut valid = 0;
    let mut invalid_or_unreadable = 0;
    for path in crate::config_store::backup_paths()? {
        match crate::config_store::read_config_text(&path) {
            Ok(Some(contents)) => {
                present += 1;
                match validate_config_contents(&contents) {
                    Ok(issues) if !issues.iter().any(ConfigIssue::is_error) => valid += 1,
                    Ok(_) | Err(_) => invalid_or_unreadable += 1,
                }
            }
            Ok(None) => {}
            Err(_) => {
                present += 1;
                invalid_or_unreadable += 1;
            }
        }
    }
    Ok((present, valid, invalid_or_unreadable))
}

#[derive(Serialize)]
struct DoctorCheck {
    name: &'static str,
    status: &'static str,
    detail: String,
}

fn list_windows(format: WindowListFormat) -> bool {
    let windows = match crate::state::saved_windows() {
        Ok(windows) => windows,
        Err(error) => {
            if format == WindowListFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({"windows": null, "error": error.to_string()})
                );
            } else {
                eprintln!("forge: cannot list saved windows: {error}");
            }
            return false;
        }
    };
    if format == WindowListFormat::Ids {
        // Enumerate successfully before writing any IDs. Shell completion
        // must not offer a partial inventory if the scan fails.
        let mut out = std::io::stdout().lock();
        for window in windows {
            if let Err(error) = writeln!(out, "{}", window.id.as_str()) {
                return error.kind() == std::io::ErrorKind::BrokenPipe;
            }
        }
    } else if format == WindowListFormat::Json {
        println!("{}", serde_json::json!({"windows": windows}));
    } else if windows.is_empty() {
        println!("No saved windows available.");
    } else {
        println!("Saved (UTC)             Bytes  Window ID");
        for window in windows {
            let saved = glib::DateTime::from_unix_utc(window.modified_unix_seconds)
                .ok()
                .and_then(|date| date.format("%Y-%m-%d %H:%M:%S").ok())
                .map_or_else(
                    || window.modified_unix_seconds.to_string(),
                    |date| date.to_string(),
                );
            println!(
                "{saved:19}  {:>8}  {}",
                window.size_bytes,
                window.id.as_str()
            );
        }
        println!("Check a window with forge --inspect-window ID");
        println!("Restore one window with forge --restore-window ID");
    }
    true
}

fn inspect_window(id: &crate::state::SavedWindowId, format: InspectionFormat) -> bool {
    let report = match crate::state::inspect_saved_window(id) {
        Ok(report) => report,
        Err(error) => {
            // Bounded read errors can contain the full storage path. Keep
            // both command-line formats free of paths and payload contents.
            let reason = error.kind().to_string();
            if matches!(format, InspectionFormat::Json { .. }) {
                println!(
                    "{}",
                    serde_json::json!({"id":id, "window":null, "error":reason})
                );
            } else {
                eprintln!(
                    "forge: cannot inspect saved window {} ({reason})",
                    id.as_str()
                );
            }
            return false;
        }
    };
    if let InspectionFormat::Json { layouts } = format {
        let mut response = serde_json::json!({"id":id, "window":report});
        if layouts {
            // Use only the already validated anonymous shapes in surviving
            // tab order. The ordinary JSON report remains counts-only.
            response["window"]["layouts"] = serde_json::json!(report.tabs);
        }
        println!("{response}");
    } else {
        let panes: usize = report.tabs.iter().map(crate::state::PaneShape::count).sum();
        println!(
            "Window {} · Tabs {} · Panes {panes}",
            id.as_str(),
            report.tabs.len()
        );
        for (index, shape) in report.tabs.iter().enumerate() {
            let tab = index + 1;
            let selected = if report.selected_tab == Some(tab as u32) {
                " (selected)"
            } else {
                ""
            };
            match shape.count() {
                1 => println!("  Tab {tab}{selected} · 1 pane"),
                count => println!("  Tab {tab}{selected} · {count} panes · {shape}"),
            }
        }
        println!("Conversation data  {}", report.conversation);
        if report.omitted_layouts {
            println!("Some tab layouts cannot be restored.");
        }
        if report.restorable {
            println!("Restore with forge --restore-window {}", id.as_str());
            if report.tabs.len() > 1 {
                println!("Add --restore-tab N to start on a different tab and keep all tabs.");
            }
        } else {
            println!("No restorable tabs or conversation.");
        }
    }
    report.restorable
}

fn doctor(format: ReportFormat) -> bool {
    let mut checks = Vec::new();
    match config_file_path() {
        Err(error) => checks.push(DoctorCheck {
            name: "config",
            status: "error",
            detail: error.to_string(),
        }),
        Ok(path) => {
            match crate::config_store::read_config_text(&path) {
                Ok(Some(contents)) => match validate_config_contents(&contents) {
                    Ok(issues) => {
                        let errors = issues.iter().filter(|issue| issue.is_error()).count();
                        let warnings = issues.len() - errors;
                        checks.push(DoctorCheck {
                            name: "config",
                            status: if errors > 0 {
                                "error"
                            } else if warnings > 0 {
                                "warning"
                            } else {
                                "ok"
                            },
                            detail: format!(
                                "{} ({} errors, {} warnings)",
                                diagnostic_path(&path),
                                errors,
                                warnings
                            ),
                        });
                    }
                    Err(_err) => {
                        checks.push(DoctorCheck {
                            name: "config",
                            status: "error",
                            // `toml::de::Error` can embed the offending source
                            // line. Doctor reports must never echo configuration
                            // contents; the explicit check command is the local,
                            // user-requested detailed view.
                            detail: format!(
                                "{}: invalid TOML; run --check-config locally",
                                diagnostic_path(&path)
                            ),
                        });
                    }
                },
                Ok(None) => {
                    checks.push(DoctorCheck {
                        name: "config",
                        status: "warning",
                        detail: format!(
                            "{} does not exist (built-in defaults)",
                            diagnostic_path(&path)
                        ),
                    });
                }
                Err(err) => {
                    checks.push(DoctorCheck {
                        name: "config",
                        status: "error",
                        detail: if diagnostics_redacted() {
                            "<config-file>: unreadable".to_string()
                        } else {
                            format!("{}: {err}", path.display())
                        },
                    });
                }
            }

            #[cfg(unix)]
            if let Ok(metadata) = std::fs::symlink_metadata(&path) {
                use std::os::unix::fs::PermissionsExt;
                let mode = metadata.permissions().mode() & 0o777;
                checks.push(DoctorCheck {
                    name: "config permissions",
                    status: if mode & 0o077 == 0 { "ok" } else { "warning" },
                    detail: if mode & 0o077 == 0 {
                        format!("{mode:04o} (owner-only)")
                    } else {
                        format!("{mode:04o} (recommended: 0600)")
                    },
                });
            }
        }
    }

    match config_backup_health() {
        Err(error) => checks.push(DoctorCheck {
            name: "config backups",
            status: "error",
            detail: format!("unknown: {error}"),
        }),
        Ok((present_backups, valid_backups, bad_backups)) => checks.push(DoctorCheck {
            name: "config backups",
            status: if bad_backups > 0 || valid_backups == 0 {
                "warning"
            } else {
                "ok"
            },
            detail: if present_backups == 0 {
                "none yet; rotating backups are created after in-app saves".to_string()
            } else {
                format!("{valid_backups} valid, {bad_backups} invalid or unreadable")
            },
        }),
    }

    let (lock_status, lock_detail) = match crate::config_store::lock_status() {
        crate::config_store::ConfigLockStatus::Clear => ("ok", "clear"),
        crate::config_store::ConfigLockStatus::Active => {
            ("warning", "another process may currently be saving")
        }
        crate::config_store::ConfigLockStatus::Unavailable => {
            ("warning", "status could not be inspected")
        }
    };
    checks.push(DoctorCheck {
        name: "config write lock",
        status: lock_status,
        detail: lock_detail.to_string(),
    });

    let flatpak = crate::host::is_flatpak();
    let bridge_ok = crate::host::bridge_available();
    checks.push(DoctorCheck {
        name: "runtime",
        status: if !flatpak || bridge_ok { "ok" } else { "error" },
        detail: if flatpak {
            format!(
                "flatpak; host bridge {}",
                if bridge_ok { "available" } else { "missing" }
            )
        } else {
            "native".to_string()
        },
    });

    checks.push(match crate::state::session_snapshot_counts() {
        Ok((ready, active)) => DoctorCheck {
            name: "session snapshots",
            status: "ok",
            detail: format!("{ready} ready, {active} active"),
        },
        Err(error) => DoctorCheck {
            name: "session snapshots",
            status: "error",
            detail: format!("unknown: {error}"),
        },
    });
    let (config, _, _) = load_config();
    let shell_argv = choose_shell_argv(config.shell.as_deref());
    let shell = shell_argv.first().map(String::as_str).unwrap_or_default();
    let shell_available = executable_available(shell, flatpak);
    checks.push(DoctorCheck {
        name: "shell",
        status: if shell_available { "ok" } else { "error" },
        detail: if !shell_available && diagnostics_redacted() {
            "configured shell is not executable".to_string()
        } else if !shell_available {
            format!("not executable: {shell}")
        } else if diagnostics_redacted() {
            shell_argv
                .first()
                .and_then(|shell| Path::new(shell).file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("available")
                .to_string()
        } else {
            shell_argv.join(" ")
        },
    });

    let display = if env_presence("WAYLAND_DISPLAY") == "set" {
        Some("Wayland display is available")
    } else if env_presence("DISPLAY") == "set" {
        Some("X11 display is available")
    } else {
        None
    };
    checks.push(DoctorCheck {
        name: "display",
        status: if display.is_some() { "ok" } else { "warning" },
        detail: display
            .unwrap_or("DISPLAY and WAYLAND_DISPLAY are unset")
            .to_string(),
    });

    let curl_available = command_available("curl", flatpak);
    for (name, purpose) in [
        ("git", "repository status"),
        ("ssh", "remote sessions"),
        ("curl", "AI panel"),
        ("notify-send", "long-command notifications"),
    ] {
        let available = command_available(name, flatpak);
        checks.push(DoctorCheck {
            name,
            status: if available { "ok" } else { "warning" },
            detail: if available {
                format!("available ({purpose})")
            } else {
                format!("not found ({purpose} unavailable)")
            },
        });
    }

    if config.command_history_enabled {
        checks.push(DoctorCheck {
            name: "command history",
            status: if config.command_history_path.is_some() {
                "ok"
            } else {
                "warning"
            },
            detail: if config.command_history_path.is_some() {
                "enabled; metadata only".to_string()
            } else {
                "enabled but no path is available".to_string()
            },
        });
    } else {
        checks.push(DoctorCheck {
            name: "command history",
            status: "warning",
            detail: "disabled by configuration".to_string(),
        });
    }

    let (workflow_count, workflow_dirs, workflow_search_dirs, rejected_workflows) =
        workflow_discovery();
    checks.push(DoctorCheck {
        name: "workflows",
        status: if workflow_count == 0 || rejected_workflows > 0 {
            "warning"
        } else {
            "ok"
        },
        detail: format!(
            "{workflow_count} available; {workflow_dirs}/{workflow_search_dirs} search locations readable; {rejected_workflows} invalid or unreadable file(s)"
        ),
    });

    let welcome_notebook = crate::workflows::welcome_notebook_path();
    checks.push(DoctorCheck {
        name: "welcome notebook",
        status: if welcome_notebook.is_some() {
            "ok"
        } else {
            "warning"
        },
        detail: if welcome_notebook.is_some() {
            "available in configured/user/system/source assets".to_string()
        } else {
            "not found in configured/user/system/source assets".to_string()
        },
    });

    if !config.ai_enabled {
        checks.push(DoctorCheck {
            name: "AI provider",
            status: "warning",
            detail: "disabled by configuration".to_string(),
        });
    } else {
        match crate::ai::client_from_config(&config) {
            Ok(client) => checks.push(DoctorCheck {
                name: "AI provider",
                status: if curl_available { "ok" } else { "warning" },
                detail: format!(
                    "{} configured; API key {}; curl {}",
                    client.provider.display_name(),
                    if client.api_key.is_some() {
                        "present"
                    } else {
                        "not set (optional for OpenAI-compatible and Ollama endpoints)"
                    },
                    if curl_available {
                        "available"
                    } else {
                        "missing"
                    }
                ),
            }),
            Err(error) => checks.push(DoctorCheck {
                name: "AI provider",
                status: "warning",
                detail: if diagnostics_redacted() {
                    "provider configuration or credentials are incomplete".to_string()
                } else {
                    error.to_string()
                },
            }),
        }
    }

    // "none configured" is only true when the file was read. With the config
    // rejected, `config` here is the built-in default and every host in the
    // file is invisible — reporting that as an untroubled zero is how a
    // permission problem on the directory stays hidden.
    let config_was_read = crate::config::load_error().is_none();
    let containers = config
        .remote_hosts
        .iter()
        .filter(|host| host.docker)
        .count();
    let over_ssh = config.remote_hosts.len() - containers;
    // Each transport is only needed by the hosts that use it.
    let ssh_available = over_ssh == 0 || command_available("ssh", flatpak);
    let docker_available = containers == 0 || command_available("docker", flatpak);
    checks.push(DoctorCheck {
        name: "remote hosts",
        status: if !config_was_read {
            "warning"
        } else if ssh_available && docker_available {
            "ok"
        } else {
            "error"
        },
        detail: if !config_was_read {
            "unknown: the configuration file was not loaded".to_string()
        } else if config.remote_hosts.is_empty() {
            "none configured".to_string()
        } else {
            let mut detail = format!("{} configured", config.remote_hosts.len());
            if over_ssh > 0 {
                detail.push_str(&format!(
                    "; {over_ssh} over ssh, which is {}",
                    if ssh_available {
                        "available"
                    } else {
                        "missing"
                    }
                ));
            }
            if containers > 0 {
                detail.push_str(&format!(
                    "; {containers} in containers, and docker is {}",
                    if docker_available {
                        "available"
                    } else {
                        "missing"
                    }
                ));
            }
            detail
        },
    });

    checks.push(DoctorCheck {
        name: "terminal mode",
        status: "ok",
        detail: config.terminal_mode.as_str().to_string(),
    });

    let errors = checks
        .iter()
        .filter(|check| check.status == "error")
        .count();
    let warnings = checks
        .iter()
        .filter(|check| check.status == "warning")
        .count();
    let healthy = errors == 0;
    if format == ReportFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "healthy": healthy,
                "errors": errors,
                "warnings": warnings,
                "checks": checks,
            }))
            .expect("doctor report is serializable")
        );
    } else {
        println!("forge {} doctor", env!("CARGO_PKG_VERSION"));
        println!("application id: {}", crate::host::APP_ID);
        for check in &checks {
            println!("{}: {} ({})", check.name, check.detail, check.status);
        }
        println!("summary: {errors} error(s), {warnings} warning(s)");
        println!("GTK_IM_MODULE: {}", env_presence("GTK_IM_MODULE"));
    }
    healthy
}

fn init_config_file() -> Result<(), String> {
    let path = config_file_path().map_err(|error| error.to_string())?;
    crate::config_store::ensure_config_parent(&path).map_err(|error| error.to_string())?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    }
    let mut file = options.open(&path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{} already exists; it was not overwritten", path.display())
        } else {
            format!("cannot create {}: {err}", path.display())
        }
    })?;
    file.write_all(include_str!("../config.toml.example").as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    crate::config_store::sync_config_parent(&path).map_err(|error| error.to_string())?;
    println!("Created {}", path.display());
    Ok(())
}

fn print_shell_integration(shell: ShellIntegration) {
    let script = match shell {
        ShellIntegration::Bash => include_str!("../scripts/shell-integration/forge.bash"),
        ShellIntegration::Zsh => include_str!("../scripts/shell-integration/forge.zsh"),
        ShellIntegration::Fish => include_str!("../scripts/shell-integration/forge.fish"),
        ShellIntegration::PowerShell => {
            include_str!("../scripts/shell-integration/forge.ps1")
        }
    };
    print!("{script}");
}

fn print_completion(shell: ShellIntegration) {
    let script = match shell {
        ShellIntegration::Bash => include_str!("../scripts/completions/forge.bash"),
        ShellIntegration::Zsh => include_str!("../scripts/completions/_forge"),
        ShellIntegration::Fish => include_str!("../scripts/completions/forge.fish"),
        ShellIntegration::PowerShell => include_str!("../scripts/completions/forge.ps1"),
    };
    print!("{script}");
}

fn validate_launch_options(options: &LaunchOptions) -> Result<(), String> {
    if options.ide {
        if let Some(target) = &options.working_directory {
            crate::launch_path::resolve(target, true)?;
        }
        return Ok(());
    }
    let requested_cwd = if let Some(directory) = &options.working_directory {
        let directory = directory.to_str().ok_or_else(|| {
            "working directory must be valid UTF-8 (the terminal backend cannot represent this path)"
                .to_string()
        })?;
        // Use the same namespace-aware probe as the terminal backend. A valid
        // host directory may not be stat-able from inside a Flatpak sandbox.
        if !crate::host::working_directory_available(directory) {
            return Err(format!(
                "working directory does not exist or is not a directory: {}",
                Path::new(directory).display()
            ));
        }
        Some(directory)
    } else {
        None
    };
    if let Some(argv) = &options.execute {
        let executable = argv.first().expect("parser rejects empty commands");
        let effective_cwd = requested_cwd
            .map(PathBuf::from)
            .or_else(|| {
                // VTE intentionally starts an unspecified cwd in HOME, while
                // the native Block PTY inherits the application cwd. Resolve a
                // relative executable against the backend that will actually
                // spawn it so early validation cannot approve a different path.
                let uses_vte = options.safe_mode
                    || matches!(options.mode, Some(Mode::Vte))
                    || (options.mode.is_none()
                        && matches!(
                            load_config().0.terminal_mode,
                            crate::config::TerminalMode::Vte
                        ));
                uses_vte.then(dirs::home_dir).flatten()
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let found = if crate::host::is_flatpak() {
            if executable.contains('/') {
                let base = if effective_cwd.is_absolute() {
                    effective_cwd
                } else {
                    std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("/"))
                        .join(effective_cwd)
                };
                let candidate = if Path::new(executable).is_absolute() {
                    PathBuf::from(executable)
                } else {
                    base.join(executable)
                };
                candidate
                    .to_str()
                    .is_some_and(|candidate| executable_available(candidate, true))
            } else {
                crate::host::command_available(executable)
            }
        } else {
            crate::host::resolve_executable(
                executable,
                std::env::var_os("PATH").as_deref(),
                effective_cwd.to_str(),
            )
            .is_ok()
        };
        if !found {
            return Err(format!("command not found or not executable: {executable}"));
        }
    }
    Ok(())
}

/// Handle the command-line before GTK starts. Returns `None` for a normal GUI
/// launch and stores its validated options for `app::run` to consume.
pub(crate) fn handle_early_args() -> Option<glib::ExitCode> {
    let parsed = match parse_args(std::env::args_os().skip(1)) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("forge: {err}\nTry 'forge --help' for usage.");
            return Some(glib::ExitCode::new(2));
        }
    };

    if let Some(path) = parsed.config {
        // SAFETY: this runs before GTK, worker threads, and any config reads.
        unsafe { std::env::set_var("FORGE_CONFIG", path) };
    }

    let Some(command) = parsed.command else {
        if let Err(err) = validate_launch_options(&parsed.launch) {
            eprintln!("forge: {err}");
            return Some(glib::ExitCode::new(2));
        }
        if parsed.launch.safe_mode {
            // SAFETY: consumed during single-threaded application startup.
            unsafe {
                std::env::set_var("FORGE_MODE", "vte");
                std::env::set_var("FORGE_SAFE_MODE", "1");
            }
        }
        let _ = LAUNCH_OPTIONS.set(parsed.launch);
        return None;
    };

    let success = match command {
        EarlyCommand::Help => {
            print!("{HELP}");
            true
        }
        EarlyCommand::Version => {
            println!("forge {}", env!("CARGO_PKG_VERSION"));
            true
        }
        EarlyCommand::ConfigPath => match config_file_path() {
            Ok(path) => {
                println!("{}", path.display());
                true
            }
            Err(error) => {
                eprintln!("forge: {error}");
                false
            }
        },
        EarlyCommand::PrintDefaultConfig => {
            print!("{}", include_str!("../config.toml.example"));
            true
        }
        EarlyCommand::CheckConfig(path, format) => {
            match path.map(Ok).unwrap_or_else(config_file_path) {
                Ok(path) => check_config(&path, format),
                Err(error) => {
                    if format == ReportFormat::Json {
                        println!("{}", unavailable_config_report(&error));
                    } else {
                        eprintln!("forge: {error}");
                    }
                    false
                }
            }
        }
        EarlyCommand::Doctor(format) => doctor(format),
        EarlyCommand::ListWindows(format) => list_windows(format),
        EarlyCommand::InspectWindow(id, format) => inspect_window(&id, format),
        EarlyCommand::InitConfig => match init_config_file() {
            Ok(()) => true,
            Err(err) => {
                eprintln!("forge: {err}");
                false
            }
        },
        EarlyCommand::PrintShellIntegration(shell) => {
            print_shell_integration(shell);
            true
        }
        EarlyCommand::PrintCompletion(shell) => {
            print_completion(shell);
            true
        }
        EarlyCommand::RestoreConfigBackup => match config_file_path()
            .map_err(|error| error.to_string())
            .and_then(|target| {
                crate::config_store::restore_backup()
                    .map(|(source, _revision)| (target, source))
                    .map_err(|error| error.to_string())
            }) {
            Ok((target, source)) => {
                println!("Restored {} from {}", target.display(), source.display());
                true
            }
            Err(err) => {
                eprintln!("forge: {err}");
                false
            }
        },
    };
    Some(if success {
        glib::ExitCode::SUCCESS
    } else {
        glib::ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_choices_accept_the_same_names_as_settings() {
        for (label, expected) in [
            ("Shell", Mode::Vte),
            ("Block", Mode::Block),
            ("Unified", Mode::Unified),
            ("Chat", Mode::Chat),
            ("vte", Mode::Vte),
        ] {
            assert_eq!(parse_mode(label).unwrap(), expected);
        }
    }

    #[test]
    fn unavailable_config_is_not_reported_as_a_missing_file() {
        let report = unavailable_config_report(&crate::config::config_root_unavailable());
        assert!(report["path"].is_null());
        assert!(report["exists"].is_null());
        assert_eq!(report["valid"], false);
        assert_eq!(report["errors"], 1);
        assert_eq!(report["warnings"], 0);
        assert_eq!(report["issues"][0]["severity"], "error");
        assert_eq!(report["issues"][0]["path"], "$");
    }

    fn parse(args: &[&str]) -> Result<ParsedArgs, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn no_args_launches_gui() {
        assert_eq!(parse(&[]).unwrap(), ParsedArgs::default());
    }

    #[test]
    fn terminal_launch_is_fresh_and_treats_the_target_as_a_directory() {
        for (args, directory) in [
            (vec!["--terminal"], Some(".")),
            (vec!["--terminal", "my project"], Some("my project")),
            (vec!["--terminal", "--", "-mydir"], Some("-mydir")),
        ] {
            let launch = parse(&args).unwrap().launch;
            assert!(launch.terminal && launch.no_restore);
            assert!(!launch.ide && !launch.safe_mode && launch.execute.is_none());
            assert_eq!(launch.mode, Some(Mode::Vte));
            assert_eq!(launch.working_directory, directory.map(PathBuf::from));
        }
        for args in [
            vec!["--terminal", "--ide"],
            vec!["--terminal", "--no-restore"],
            vec!["--terminal", "--terminal"],
            vec!["--terminal", ""],
            vec!["--mode=shell", "--terminal"],
            vec!["--terminal", "--safe-mode"],
            vec!["--terminal", "--doctor"],
            vec!["--terminal", "-e", "bash"],
            vec!["--terminal", "one", "two"],
            vec!["--terminal", "--"],
            vec!["--terminal", "--", "one", "two"],
        ] {
            assert!(parse(&args).is_err(), "accepted {args:?}");
        }
        // The ordinary command boundary still passes subsequent flags through.
        let launch = parse(&["--", "echo", "--terminal"]).unwrap().launch;
        assert!(!launch.terminal);
        assert_eq!(launch.execute.unwrap(), ["echo", "--terminal"]);
    }

    #[test]
    fn ide_can_open_a_filename_that_matches_a_launch_flag() {
        let launch = parse(&["--ide", "--", "--terminal"]).unwrap().launch;
        assert!(launch.ide && !launch.terminal);
        assert_eq!(launch.working_directory, Some("--terminal".into()));
        assert!(launch.execute.is_none());
    }

    #[test]
    fn vim9_ide_launch_preserves_project_path_and_rejects_shell_modes() {
        let parsed = parse(&["--ide", "project with spaces"]).unwrap();
        assert!(parsed.launch.ide);
        assert_eq!(
            parsed.launch.working_directory,
            Some(PathBuf::from("project with spaces"))
        );
        assert!(parsed.launch.execute.is_none());
        for args in [
            vec!["--ide", "--"],
            vec!["--ide", "--", "a", "b"],
            vec!["--ide", "--execute", "bash"],
            vec!["--ide", "--mode", "unified"],
            vec!["--ide", "--safe-mode"],
            vec!["--ide", "--doctor"],
        ] {
            assert!(
                parse(&args).is_err(),
                "accepted conflicting flags: {args:?}"
            );
        }
    }

    #[test]
    fn parses_launch_options_and_execute_remainder() {
        let parsed = parse(&[
            "--mode", "block", "-d", "/tmp", "-e", "bash", "-lc", "echo hi",
        ])
        .unwrap();
        assert_eq!(
            parsed.launch,
            LaunchOptions {
                working_directory: Some(PathBuf::from("/tmp")),
                execute: Some(vec!["bash".into(), "-lc".into(), "echo hi".into()]),
                no_restore: false,
                restore_window: None,
                restore_tab: None,
                safe_mode: false,
                mode: Some(Mode::Block),
                ide: false,
                terminal: false,
            }
        );
    }

    #[test]
    fn config_can_be_combined_with_check_and_json() {
        let parsed = parse(&["--config", "/tmp/custom.toml", "--check-config", "--json"]).unwrap();
        assert_eq!(parsed.config, Some(PathBuf::from("/tmp/custom.toml")));
        assert_eq!(
            parsed.command,
            Some(EarlyCommand::CheckConfig(None, ReportFormat::Json))
        );
    }

    #[test]
    fn config_check_path_is_order_independent_around_json() {
        for args in [
            ["--check-config", "/tmp/explicit.toml", "--json"],
            ["--check-config", "--json", "/tmp/explicit.toml"],
            ["/tmp/explicit.toml", "--check-config", "--json"],
        ] {
            let parsed = parse(&args).unwrap();
            assert_eq!(
                parsed.command,
                Some(EarlyCommand::CheckConfig(
                    Some(PathBuf::from("/tmp/explicit.toml")),
                    ReportFormat::Json
                ))
            );
            assert_eq!(parsed.launch, LaunchOptions::default());
        }
    }

    #[test]
    fn config_json_report_is_anvil_compatible_without_dropping_forge_fields() {
        let issue = ConfigIssue {
            level: ConfigIssueLevel::Warning,
            path: "tab_width".to_string(),
            message: "outside recommended range".to_string(),
        };
        let report = ConfigReport {
            path: "/tmp/config.toml".to_string(),
            exists: true,
            valid: true,
            errors: 0,
            warnings: 1,
            issues: vec![json_issue(&issue)],
        };
        let json = serde_json::to_value(report).unwrap();

        assert_eq!(json["exists"], true);
        assert_eq!(json["valid"], true);
        assert_eq!(json["errors"], 0);
        assert_eq!(json["warnings"], 1);
        assert_eq!(json["issues"][0]["level"], "warning");
        assert_eq!(json["issues"][0]["severity"], "warning");
        assert_eq!(json["issues"][0]["path"], "tab_width");
        assert_eq!(json["issues"][0]["key"], "tab_width");
        assert_eq!(json["issues"][0]["message"], "outside recommended range");
    }

    #[cfg(unix)]
    #[test]
    fn executable_probe_checks_explicit_shell_paths() {
        assert!(executable_available("/bin/sh", false));
        assert!(!executable_available("/etc/passwd", false));
        assert!(!executable_available(
            "/definitely/missing/forge-shell",
            false
        ));
    }

    #[cfg(unix)]
    #[test]
    fn launch_validation_checks_execute_bits_in_the_child_directory() {
        let valid = LaunchOptions {
            working_directory: Some(PathBuf::from("/bin")),
            execute: Some(vec!["./sh".into()]),
            ..LaunchOptions::default()
        };
        assert!(validate_launch_options(&valid).is_ok());

        let not_executable = LaunchOptions {
            working_directory: Some(PathBuf::from("/bin")),
            execute: Some(vec!["../etc/passwd".into()]),
            ..LaunchOptions::default()
        };
        assert!(validate_launch_options(&not_executable).is_err());
    }

    #[test]
    fn file_targets_are_valid_only_for_ide_launches() {
        let root = std::env::temp_dir().join(format!("forge-ide-target-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let existing = root.join("existing file.txt");
        let new_file = root.join("new file.txt");
        std::fs::write(&existing, "preserved\n").unwrap();
        for ide in [false, true] {
            for (target, accepted) in [
                (&root, true),
                (&existing, ide),
                (&new_file, ide),
                (&root.join("missing/new.txt"), false),
            ] {
                let options = LaunchOptions {
                    working_directory: Some(target.clone()),
                    ide,
                    ..LaunchOptions::default()
                };
                assert_eq!(validate_launch_options(&options).is_ok(), accepted);
            }
        }
        assert_eq!(std::fs::read_to_string(existing).unwrap(), "preserved\n");
        assert!(!new_file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn launch_validation_rejects_a_lossy_working_directory() {
        use std::os::unix::ffi::OsStringExt;

        let options = LaunchOptions {
            working_directory: Some(PathBuf::from(OsString::from_vec(vec![
                b'/', b't', b'm', b'p', b'/', 0xff,
            ]))),
            ..LaunchOptions::default()
        };
        let error = validate_launch_options(&options).unwrap_err();
        assert!(error.contains("valid UTF-8"), "{error}");
    }

    #[test]
    fn safe_mode_implies_fresh_workspace_and_rejects_overrides() {
        let parsed = parse(&["--safe-mode"]).unwrap();
        assert!(parsed.launch.safe_mode);
        assert!(parsed.launch.no_restore);
        assert!(parse(&["--safe-mode", "--mode", "block"]).is_err());
        assert!(parse(&["--safe-mode", "-e", "bash"]).is_err());
    }

    #[test]
    fn chat_is_an_explicit_mode_without_new_aliases() {
        assert_eq!(
            parse(&["--mode", "chat"]).unwrap().launch.mode,
            Some(Mode::Chat)
        );
        assert_eq!(
            parse(&["--mode=chat"]).unwrap().launch.mode,
            Some(Mode::Chat)
        );
        for unsupported in ["chatbot", "capsule", "ai"] {
            assert!(parse(&["--mode", unsupported]).is_err());
        }
    }

    #[test]
    fn parses_shell_alias_and_config_utilities() {
        assert_eq!(
            parse(&["--shell-integration", "pwsh"]).unwrap().command,
            Some(EarlyCommand::PrintShellIntegration(
                ShellIntegration::PowerShell
            ))
        );
        assert_eq!(
            parse(&["--restore-config-backup"]).unwrap().command,
            Some(EarlyCommand::RestoreConfigBackup)
        );
        assert_eq!(
            parse(&["--config-path"]).unwrap().command,
            Some(EarlyCommand::ConfigPath)
        );
        assert_eq!(
            parse(&["--generate-completion=fish"]).unwrap().command,
            Some(EarlyCommand::PrintCompletion(ShellIntegration::Fish))
        );
        assert_eq!(
            parse(&["--completion", "powershell"]).unwrap().command,
            Some(EarlyCommand::PrintCompletion(ShellIntegration::PowerShell))
        );
    }

    #[test]
    fn bundled_completions_cover_every_shell_and_core_option() {
        for (shell, registration) in [
            (ShellIntegration::Bash, "complete -o"),
            (ShellIntegration::Zsh, "#compdef forge"),
            (ShellIntegration::Fish, "complete -c forge"),
            (ShellIntegration::PowerShell, "Register-ArgumentCompleter"),
        ] {
            let script = match shell {
                ShellIntegration::Bash => include_str!("../scripts/completions/forge.bash"),
                ShellIntegration::Zsh => include_str!("../scripts/completions/_forge"),
                ShellIntegration::Fish => include_str!("../scripts/completions/forge.fish"),
                ShellIntegration::PowerShell => {
                    include_str!("../scripts/completions/forge.ps1")
                }
            };
            assert!(script.contains(registration));
            assert!(script.contains("doctor"));
            assert!(script.contains("--list-windows --ids"));
            assert!(script.contains("inspect-window"));
            assert!(script.contains("restore-window"));
            assert!(script.contains("restore-tab"));
            assert!(script.contains("layouts"));
            assert!(script.contains("generate-completion"));
            assert!(script.contains("--terminal") || script.contains("-l terminal"));
            assert!(script.ends_with('\n'));
        }
    }

    #[test]
    fn inspect_window_accepts_both_json_orders_and_never_launches_a_window() {
        for args in [
            vec!["--json", "--inspect-window", "12-34"],
            vec!["--inspect-window=12-34", "--json"],
        ] {
            let parsed = parse(&args).unwrap();
            assert_eq!(parsed.launch, LaunchOptions::default());
            assert_eq!(
                parsed.command,
                Some(EarlyCommand::InspectWindow(
                    crate::state::SavedWindowId::parse("12-34").unwrap(),
                    InspectionFormat::Json { layouts: false }
                ))
            );
        }
        for args in [
            vec!["--inspect-window"],
            vec!["--inspect-window="],
            vec!["--inspect-window=../12-34"],
            vec!["--inspect-window", "12-34.active"],
            vec!["--inspect-window=12-34", "--restore-window=12-34"],
            vec!["--inspect-window", "12-34", "--safe-mode"],
            vec!["--list-windows", "--inspect-window=12-34"],
            vec!["--inspect-window", "12-34", "--execute", "true"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn layout_trees_require_an_explicit_json_inspection() {
        for args in [
            vec!["--layouts", "--json", "--inspect-window=1-2"],
            vec!["--inspect-window", "1-2", "--json", "--layouts"],
        ] {
            let parsed = parse(&args).unwrap();
            assert_eq!(parsed.launch, LaunchOptions::default());
            assert!(matches!(
                parsed.command,
                Some(EarlyCommand::InspectWindow(
                    _,
                    InspectionFormat::Json { layouts: true }
                ))
            ));
        }
        for args in [
            vec!["--layouts"],
            vec!["--layouts", "--json"],
            vec!["--inspect-window=1-2", "--layouts"],
            vec!["--restore-window=1-2", "--json", "--layouts"],
            vec!["--inspect-window=1-2", "--json", "--layouts", "--ids"],
            vec!["--doctor", "--json", "--layouts"],
            vec!["--list-windows", "--json", "--layouts"],
            vec!["--check-config", "--json", "--layouts"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn bare_ids_apply_only_to_a_window_inventory() {
        for args in [["--ids", "--list-windows"], ["--list-windows", "--ids"]] {
            assert_eq!(
                parse(&args).unwrap().command,
                Some(EarlyCommand::ListWindows(WindowListFormat::Ids))
            );
        }
        for args in [
            vec!["--ids"],
            vec!["--doctor", "--ids"],
            vec!["--list-windows", "--json", "--ids"],
            vec!["--ids", "--list-windows", "--safe-mode"],
            vec!["--inspect-window=12-34", "--ids"],
            vec!["--restore-window", "12-34", "--ids"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn starting_tab_is_one_based_and_only_for_an_explicit_restore() {
        for args in [
            vec!["--restore-tab", "2", "--restore-window=1-2"],
            vec!["--restore-window", "1-2", "--restore-tab=2"],
        ] {
            assert_eq!(parse(&args).unwrap().launch.restore_tab, NonZeroU32::new(2));
        }
        for args in [
            vec!["--restore-tab=1"],
            vec!["--inspect-window=1-2", "--restore-tab=1"],
            vec!["--restore-window=1-2", "--restore-tab=1", "--restore-tab=2"],
            vec!["--restore-window=1-2", "--restore-tab"],
        ] {
            assert!(parse(&args).is_err());
        }
        for value in ["", "0", "-1", "+1", "1.5", "１", "4294967296"] {
            assert!(parse(&["--restore-window=1-2", "--restore-tab", value]).is_err());
        }
    }

    #[test]
    fn saved_windows_accept_only_one_explicit_id_and_compatible_launch_options() {
        for args in [["--json", "--list-windows"], ["--list-windows", "--json"]] {
            assert_eq!(
                parse(&args).unwrap().command,
                Some(EarlyCommand::ListWindows(WindowListFormat::Json))
            );
        }
        for args in [
            vec!["--restore-window", "12-34-56"],
            vec!["--mode", "block", "--restore-window=12-34-56"],
        ] {
            assert_eq!(
                parse(&args)
                    .unwrap()
                    .launch
                    .restore_window
                    .unwrap()
                    .as_str(),
                "12-34-56"
            );
        }
        for args in [
            vec!["--list-windows", "/tmp"],
            vec!["--list-windows", "--doctor"],
            vec!["--restore-window"],
            vec!["--restore-window="],
            vec!["--restore-window", "1-2", "--restore-window=1-3"],
            vec!["--restore-window", "1-2", "--no-restore"],
            vec!["--restore-window", "1-2", "--safe-mode"],
            vec!["--restore-window", "1-2", "--ide"],
            vec!["--restore-window", "1-2", "--execute", "true"],
            vec!["/tmp", "--restore-window=1-2"],
            vec!["--list-windows", "--restore-window=1-2"],
            vec!["--restore-window=1-2", "--json"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_unknown_conflicting_and_stray_json_options() {
        assert!(parse(&["--wat"]).is_err());
        assert!(parse(&["--doctor", "--version"]).is_err());
        assert!(parse(&["--json"]).is_err());
        assert!(parse(&["--doctor", "--mode", "block"]).is_err());
    }
}
