//! User-initiated CLI tabs. Never evaluate palette text, shell profiles or OSC paths.
use crate::keybindings::Action;
use jterm_core::{host, process, review_input};
use std::{ffi::OsStr, path::Path};

const LOCAL: &str = "Open a visible, non-private local terminal with a verified directory first.";

// Only label the four interactive launches. Preserve existing titles for
// specific session IDs, prompts, wrappers and batch subcommands.
pub(crate) fn title(argv: &[String]) -> Option<&'static str> {
    let (program, args) = argv.split_first()?;
    match (Path::new(program).file_name()?.to_str()?, args) {
        ("codex", []) => Some("Codex CLI"),
        ("agy", []) => Some("agy CLI"),
        ("codex", [resume, last]) if resume == "resume" && last == "--last" => {
            Some("Codex CLI · Resume")
        }
        ("agy", [flag]) if flag == "--continue" => Some("agy CLI · Resume"),
        _ => None,
    }
}

// JVide's read-only viewer sets its own OSC title. The marker belongs
// to Vim's startup arguments, never to the file name or a shell string.
// This affects only the default label, without inspecting the file.
pub(crate) fn is_jvide_view(argv: &[String]) -> bool {
    argv.len() >= 10
        && Path::new(&argv[0]).is_absolute()
        && Path::new(&argv[0]).file_name() == Some(OsStr::new("vim"))
        && argv[1..3] == ["-N", "-u"]
        && Path::new(&argv[3]).is_absolute()
        && Path::new(&argv[3]).file_name() == Some(OsStr::new(".vimrc"))
        && argv[4..10]
            == [
                "-R",
                "-n",
                "-i",
                "NONE",
                "--cmd",
                "let g:jvide_terminal_view = 1",
            ]
}

pub(crate) fn prepare(
    action: Action,
    safe_mode: bool,
    child: Option<i32>,
) -> Result<(String, Vec<String>), &'static str> {
    if safe_mode {
        return Err("Starting an agent CLI is disabled in safe mode.");
    }
    let child = child.filter(|pid| *pid > 1).ok_or(LOCAL)?;
    let cwd = local_directory(child).ok_or(LOCAL)?;
    plan(action, cwd, std::env::var_os("PATH").as_deref())
}

// The shared GTK runtime owns the PTY fd. Check both its child and the
// foreground process chain via procfs, including a manually started SSH job.
fn local_directory(child: i32) -> Option<String> {
    let foreground = process::foreground_pgid_via_stat(child)?;
    let mut pid = foreground;
    for _ in 0..16 {
        let argv = process::read_proc_cmdline(pid)?;
        if process::command_uses_external_cwd(&argv) || host::is_host_wrapper_argv(&argv) {
            return None;
        }
        if pid == child {
            let cwd = process::process_cwd(child)?;
            return (process::foreground_pgid_via_stat(child) == Some(foreground)).then_some(cwd);
        }
        pid = process::read_ppid(pid).filter(|pid| *pid > 1)?;
    }
    None
}

fn plan(
    action: Action,
    cwd: String,
    path: Option<&OsStr>,
) -> Result<(String, Vec<String>), &'static str> {
    let (program, missing) = match action {
        Action::OpenCodexCli | Action::ResumeCodexCli => (
            "codex",
            "Install codex or add its bin directory to the desktop PATH.",
        ),
        Action::OpenAgyCli | Action::ResumeAgyCli => (
            "agy",
            "Install agy or add its bin directory to the desktop PATH.",
        ),
        _ => return Err("Choose a CLI launch action."),
    };
    let directory = Path::new(&cwd);
    if !directory.is_absolute() || review_input::validate(&cwd).is_err() || !directory.is_dir() {
        return Err(LOCAL);
    }
    // Ignore empty and relative PATH entries. Preserve the absolute launcher
    // name so npm links and the terminal's CLI mode detection keep working.
    let executable = host::find_executable_in(program, path).ok_or(missing)?;
    let executable = executable
        .to_str()
        .and_then(|s| review_input::validate(s).ok())
        .ok_or(missing)?;
    let mut argv = vec![executable.to_owned()];
    match action {
        Action::ResumeCodexCli => argv.extend(["resume".into(), "--last".into()]),
        Action::ResumeAgyCli => argv.push("--continue".into()),
        _ => {}
    }
    Ok((cwd, argv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_actions_accept_shared_and_gtk_bindings_without_reserving_keys() {
        use crate::keybindings::KeybindingMap;
        let defaults = KeybindingMap::from_defaults();
        let chord = jterm_core::keybindings::parse("F10").unwrap();
        for (action, names) in [
            (
                Action::OpenCodexCli,
                ["open_codex_cli", "agent:launch:codex"],
            ),
            (Action::OpenAgyCli, ["open_agy_cli", "agent:launch:agy"]),
            (
                Action::ResumeCodexCli,
                ["resume_codex_cli", "agent:resume:codex"],
            ),
            (Action::ResumeAgyCli, ["resume_agy_cli", "agent:resume:agy"]),
        ] {
            assert!(defaults.binding_display(&action).is_empty());
            for name in names {
                let table = format!("'{name}' = 'F10'").parse::<toml::Table>().unwrap();
                let custom = KeybindingMap::from_user_overrides(&table).unwrap();
                assert_eq!(custom.lookup(&chord), Some(action));
            }
        }
    }

    #[test]
    fn resume_titles_require_the_exact_interactive_command() {
        let label =
            |args: &[&str]| title(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!(
            label(&["/opt/tools/codex", "resume", "--last"]),
            Some("Codex CLI · Resume")
        );
        assert_eq!(
            label(&["/opt/tools/agy", "--continue"]),
            Some("agy CLI · Resume")
        );
        for args in [
            &["codex", "resume"][..],
            &["codex", "resume", "session"],
            &["codex", "resume", "--last", "prompt"],
            &["codex", "--continue"],
            &["agy", "resume", "--last"],
            &["agy", "--continue", "prompt"],
            &["agy-helper", "--continue"],
        ] {
            assert_eq!(label(args), None, "{args:?}");
        }
    }

    #[test]
    fn only_the_viewer_startup_marker_uses_the_panes_own_title() {
        let mut args = [
            "/opt/bin/vim",
            "-N",
            "-u",
            "/opt/JVide/.vimrc",
            "-R",
            "-n",
            "-i",
            "NONE",
            "--cmd",
            "let g:jvide_terminal_view = 1",
            "+setlocal readonly nomodifiable noswapfile",
            "--",
            "/tmp/订单 #.rs",
        ]
        .map(str::to_owned)
        .to_vec();
        assert!(is_jvide_view(&args));
        args.insert(11, "+call cursor(2, 4)".into());
        assert!(is_jvide_view(&args));
        for end in 0..10 {
            assert!(!is_jvide_view(&args[..end]));
        }
        for (at, value) in [
            (0, "/opt/bin/nvim"),
            (0, "vim"),
            (2, "-U"),
            (3, "/etc/vimrc"),
            (4, "-m"),
            (7, "other"),
            (8, "--"),
            (9, "let g:jvide_terminal_view = 0"),
        ] {
            let mut other = args.clone();
            other[at] = value.into();
            assert!(!is_jvide_view(&other), "{other:?}");
        }
        args.drain(8..10);
        assert!(!is_jvide_view(&args));
    }

    #[test]
    fn launch_requires_a_known_local_child_and_an_explicit_action() {
        assert_eq!(title(&[]), None);
        assert_eq!(title(&["/bin/codex".into(), "exec".into()]), None);
        assert_eq!(title(&["/bin/agy-helper".into()]), None);
        for action in [
            Action::OpenCodexCli,
            Action::OpenAgyCli,
            Action::ResumeCodexCli,
            Action::ResumeAgyCli,
        ] {
            assert!(prepare(action, true, Some(42))
                .unwrap_err()
                .contains("safe mode"));
            for child in [None, Some(0), Some(-1), Some(1)] {
                assert_eq!(prepare(action, false, child), Err(LOCAL));
            }
            for cwd in ["", ".", "/", "/invalid\nproject"] {
                let result = plan(action, cwd.into(), Some(OsStr::new(".:bin:")));
                assert!(result.is_err());
            }
        }
        for action in [
            Action::OpenCodexSessions,
            Action::OpenCodexIde,
            Action::NewTab,
        ] {
            assert!(plan(action, "/".into(), None).is_err());
        }
    }

    #[test]
    fn cli_argv_is_only_the_resolved_executable_and_keeps_the_project_separate() {
        let dir = std::env::temp_dir().join(format!("jterm-cli-{} 中文", std::process::id()));
        let bin = dir.join("tools");
        let cwd = dir.join("project $name");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&cwd).unwrap();
        let cwd = cwd.to_str().unwrap().to_owned();
        for (action, name) in [(Action::OpenCodexCli, "codex"), (Action::OpenAgyCli, "agy")] {
            let path = bin.join(name);
            let search = Some(bin.as_os_str());
            assert!(plan(action, cwd.clone(), search)
                .unwrap_err()
                .contains(name));
            std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &path).unwrap();
            let (project, argv) = plan(action, cwd.clone(), search).unwrap();
            assert_eq!(project, cwd);
            assert_eq!(argv, [path.to_str().unwrap()]);
            let (resume, flags): (_, &[&str]) = if name == "codex" {
                (Action::ResumeCodexCli, &["resume", "--last"])
            } else {
                (Action::ResumeAgyCli, &["--continue"])
            };
            let (directory, continued) = plan(resume, cwd.clone(), search).unwrap();
            assert_eq!(directory, cwd);
            assert_eq!(continued[0], argv[0]);
            assert_eq!(&continued[1..], flags);
            assert_eq!(
                title(&argv),
                Some(if name == "codex" {
                    "Codex CLI"
                } else {
                    "agy CLI"
                })
            );
            assert_eq!(plan(action, ".".into(), search), Err(LOCAL));
            assert_eq!(
                plan(action, path.to_str().unwrap().into(), search),
                Err(LOCAL)
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
