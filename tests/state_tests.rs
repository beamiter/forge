mod common;

use forge::config::TerminalMode;

use forge::state::{escape_tab_state, parse_tabs_state, unescape_tab_state, PaneLayout};

#[test]
fn test_escape_unescape_roundtrip() {
    let inputs = vec![
        "hello world",
        "line\nbreak",
        "tab\there",
        "back\\slash",
        "mixed\t\n\\all",
    ];

    for input in inputs {
        let escaped = escape_tab_state(input);
        let unescaped = unescape_tab_state(&escaped);
        assert_eq!(input, unescaped, "Roundtrip failed for: {}", input);
    }
}

#[test]
fn test_pane_layout_leaf_serialization() {
    let layout = PaneLayout::Leaf {
        dir: "/tmp".to_string(),
        sid: "123-456".to_string(),
        cwd_external: false,
        remote_name: None,
        custom_title: None,
        private_title: Some(true),
        presentation: Some(TerminalMode::Vte),
        cmds: None,
        pinned: None,
    };

    let json = serde_json::to_string(&layout).expect("Serialization failed");
    let deserialized: PaneLayout = serde_json::from_str(&json).expect("Deserialization failed");

    match deserialized {
        PaneLayout::Leaf {
            dir,
            sid,
            cmds,
            private_title,
            presentation,
            ..
        } => {
            assert_eq!(dir, "/tmp");
            assert_eq!(sid, "123-456");
            assert_eq!(cmds, None);
            assert_eq!(private_title, Some(true));
            assert_eq!(presentation, Some(TerminalMode::Vte));
        }
        _ => panic!("Expected Leaf layout"),
    }
}

#[test]
fn test_pane_layout_leaf_with_commands() {
    let layout = PaneLayout::Leaf {
        dir: "/home".to_string(),
        sid: "789-012".to_string(),
        cwd_external: false,
        remote_name: None,
        custom_title: None,
        private_title: None,
        presentation: None,
        cmds: Some(vec!["nix".to_string(), "develop".to_string()]),
        pinned: None,
    };

    let json = serde_json::to_string(&layout).expect("Serialization failed");
    let deserialized: PaneLayout = serde_json::from_str(&json).expect("Deserialization failed");

    match deserialized {
        PaneLayout::Leaf { dir, sid, cmds, .. } => {
            assert_eq!(dir, "/home");
            assert_eq!(sid, "789-012");
            assert_eq!(cmds, Some(vec!["nix".to_string(), "develop".to_string()]));
        }
        _ => panic!("Expected Leaf layout"),
    }
}

#[test]
fn restorable_command_argv_round_trips_without_losing_boundaries() {
    // A ';' inside one remote argument must stay inside that argument; a
    // joined-string format would let it become a second local command.
    let argv = vec![
        "ssh".to_string(),
        "example.test".to_string(),
        "printf '%s, %s'; touch /tmp/stays-remote".to_string(),
    ];
    let layout = PaneLayout::Leaf {
        dir: "/tmp".to_string(),
        sid: "123-456".to_string(),
        cwd_external: false,
        remote_name: None,
        custom_title: None,
        private_title: None,
        presentation: None,
        cmds: Some(argv.clone()),
        pinned: None,
    };

    let encoded = serde_json::to_string(&layout).expect("Serialization failed");
    let decoded: PaneLayout = serde_json::from_str(&encoded).expect("Deserialization failed");
    match decoded {
        PaneLayout::Leaf { cmds, .. } => assert_eq!(cmds, Some(argv)),
        _ => panic!("Expected Leaf layout"),
    }
}

#[test]
fn legacy_joined_restore_command_is_loaded_but_not_replayed() {
    let legacy: PaneLayout = serde_json::from_str(
        r#"{"type":"leaf","dir":"/tmp","sid":"1-2","cmds":"ssh host; touch /tmp/local"}"#,
    )
    .expect("legacy snapshot must still load");
    match legacy {
        PaneLayout::Leaf {
            dir,
            sid,
            cwd_external,
            remote_name,
            custom_title,
            cmds,
            ..
        } => {
            assert_eq!(dir, "/tmp");
            assert_eq!(sid, "1-2");
            assert!(!cwd_external);
            assert_eq!(remote_name, None);
            assert_eq!(custom_title, None);
            assert_eq!(cmds, None, "joined command strings must never replay");
        }
        _ => panic!("Expected Leaf layout"),
    }
}

#[test]
fn test_pane_layout_split_serialization() {
    let layout = PaneLayout::Split {
        orientation: 'h',
        position: 500,
        start: Box::new(PaneLayout::Leaf {
            dir: "/tmp".to_string(),
            sid: "123-456".to_string(),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: Some(TerminalMode::Chat),
            cmds: None,
            pinned: None,
        }),
        end: Box::new(PaneLayout::Leaf {
            dir: "/home".to_string(),
            sid: "789-012".to_string(),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: Some(TerminalMode::Unified),
            cmds: Some(vec!["nix".to_string(), "develop".to_string()]),
            pinned: None,
        }),
    };

    let json = serde_json::to_string(&layout).expect("Serialization failed");
    let deserialized: PaneLayout = serde_json::from_str(&json).expect("Deserialization failed");

    match deserialized {
        PaneLayout::Split {
            orientation,
            position,
            start,
            end,
        } => {
            assert_eq!(orientation, 'h');
            assert_eq!(position, 500);

            match *start {
                PaneLayout::Leaf {
                    ref dir,
                    ref sid,
                    presentation,
                    ..
                } => {
                    assert_eq!(dir, "/tmp");
                    assert_eq!(sid, "123-456");
                    assert_eq!(presentation, Some(TerminalMode::Chat));
                }
                _ => panic!("Expected Leaf in start"),
            }

            match *end {
                PaneLayout::Leaf {
                    ref dir,
                    ref sid,
                    ref cmds,
                    presentation,
                    ..
                } => {
                    assert_eq!(dir, "/home");
                    assert_eq!(sid, "789-012");
                    assert_eq!(presentation, Some(TerminalMode::Unified));
                    assert_eq!(cmds, &Some(vec!["nix".to_string(), "develop".to_string()]));
                }
                _ => panic!("Expected Leaf in end"),
            }
        }
        _ => panic!("Expected Split layout"),
    }
}

#[test]
fn test_pane_layout_nested_splits() {
    let layout = PaneLayout::Split {
        orientation: 'h',
        position: 500,
        start: Box::new(PaneLayout::Leaf {
            dir: "/tmp".to_string(),
            sid: "123-456".to_string(),
            cwd_external: false,
            remote_name: None,
            custom_title: None,
            private_title: None,
            presentation: None,
            cmds: None,
            pinned: None,
        }),
        end: Box::new(PaneLayout::Split {
            orientation: 'v',
            position: 300,
            start: Box::new(PaneLayout::Leaf {
                dir: "/home".to_string(),
                sid: "789-012".to_string(),
                cwd_external: false,
                remote_name: None,
                custom_title: None,
                private_title: None,
                presentation: None,
                cmds: None,
                pinned: None,
            }),
            end: Box::new(PaneLayout::Leaf {
                dir: "/var".to_string(),
                sid: "345-678".to_string(),
                cwd_external: false,
                remote_name: None,
                custom_title: None,
                private_title: None,
                presentation: None,
                cmds: None,
                pinned: None,
            }),
        }),
    };

    let json = serde_json::to_string(&layout).expect("Serialization failed");
    let deserialized: PaneLayout = serde_json::from_str(&json).expect("Deserialization failed");

    // Verify structure is preserved
    match deserialized {
        PaneLayout::Split { orientation, .. } => {
            assert_eq!(orientation, 'h');
        }
        _ => panic!("Expected outer Split"),
    }
}

#[test]
fn test_parse_tabs_state_legacy_format() {
    let contents = r#"current_page=0
tab=Terminal 1	/tmp	123-456	nix develop
tab=Terminal 2	/home	789-012"#;

    let (current, tabs) = parse_tabs_state(contents);

    assert_eq!(current, Some(0));
    assert_eq!(tabs.len(), 2);

    // First tab: the legacy 4-field format stored a joined command string
    // whose argv boundaries cannot be recovered, so it loads without replay.
    match &tabs[0].1 {
        PaneLayout::Leaf { dir, sid, cmds, .. } => {
            assert_eq!(dir, "/tmp");
            assert_eq!(sid, "123-456");
            assert_eq!(cmds, &None);
        }
        _ => panic!("Expected Leaf"),
    }

    // Second tab
    match &tabs[1].1 {
        PaneLayout::Leaf { dir, sid, cmds, .. } => {
            assert_eq!(dir, "/home");
            assert_eq!(sid, "789-012");
            assert_eq!(cmds, &None);
        }
        _ => panic!("Expected Leaf"),
    }
}

#[test]
fn test_parse_tabs_state_new_json_format() {
    let leaf_json = serde_json::json!({
        "type": "leaf",
        "dir": "/tmp",
        "sid": "123-456",
        "cmds": ["nix", "develop"]
    });

    let contents = format!(
        r#"current_page=0
tab=Terminal 1	{}"#,
        leaf_json
    );

    let (current, tabs) = parse_tabs_state(&contents);

    assert_eq!(current, Some(0));
    assert_eq!(tabs.len(), 1);

    match &tabs[0].1 {
        PaneLayout::Leaf { dir, sid, cmds, .. } => {
            assert_eq!(dir, "/tmp");
            assert_eq!(sid, "123-456");
            assert_eq!(cmds, &Some(vec!["nix".to_string(), "develop".to_string()]));
        }
        _ => panic!("Expected Leaf"),
    }
}

#[test]
fn test_parse_tabs_state_legacy_joined_cmds_in_layout_json_loads_without_replay() {
    let leaf_json = serde_json::json!({
        "type": "leaf",
        "dir": "/tmp",
        "sid": "123-456",
        "cmds": "ssh host; touch /tmp/local"
    });

    let contents = format!("current_page=0\ntab=Terminal 1\t{}", leaf_json);
    let (_, tabs) = parse_tabs_state(&contents);

    assert_eq!(tabs.len(), 1);
    match &tabs[0].1 {
        PaneLayout::Leaf { dir, cmds, .. } => {
            assert_eq!(dir, "/tmp");
            assert_eq!(cmds, &None, "joined command strings must never replay");
        }
        _ => panic!("Expected Leaf"),
    }
}

#[test]
fn test_parse_tabs_state_empty() {
    let contents = "";
    let (current, tabs) = parse_tabs_state(contents);

    assert_eq!(current, None);
    assert_eq!(tabs.len(), 0);
}

#[test]
fn test_parse_tabs_state_only_current_page() {
    let contents = "current_page=2";
    let (current, tabs) = parse_tabs_state(contents);

    assert_eq!(current, Some(2));
    assert_eq!(tabs.len(), 0);
}

#[test]
fn restored_active_tab_tracks_its_surviving_layout() {
    let invalid = serde_json::json!({"type":"leaf","dir":"","sid":"invalid"});
    let contents = format!(
        "current_page=1\ntab=Rejected\t{invalid}\ntab=Selected\t/tmp/selected\tselected\ntab=Later\t/tmp/later\tlater\n"
    );
    let (current, tabs) = parse_tabs_state(&contents);
    assert_eq!(tabs.len(), 2);
    assert_eq!(current, Some(0));
    assert_eq!(
        tabs[current.unwrap() as usize].0.as_deref(),
        Some("Selected")
    );
}

#[test]
fn rejected_active_tab_uses_the_closest_surviving_predecessor() {
    let invalid = serde_json::json!({"type":"leaf","dir":"","sid":"invalid"});
    let contents = format!(
        "current_page=2\ntab=First\t/tmp/first\tfirst\ntab=Rejected\t{invalid}\ntab=Selected-invalid\t{invalid}\ntab=Later\t/tmp/later\tlater\n"
    );
    let (current, tabs) = parse_tabs_state(&contents);
    assert_eq!(tabs.len(), 2);
    assert_eq!(current, Some(0));
    assert_eq!(tabs[current.unwrap() as usize].0.as_deref(), Some("First"));
}

#[test]
fn restored_active_tab_mapping_ignores_metadata_and_blank_lines() {
    let invalid = serde_json::json!({"type":"leaf","dir":"","sid":"invalid"});
    let contents = format!(
        "\nai_conversation={{not-json}}\ntab=Rejected\t{invalid}\n\ntab=Selected\t/tmp/selected\tselected\ntab=Later\t/tmp/later\tlater\ncurrent_page=1\n"
    );
    let (current, tabs) = parse_tabs_state(&contents);
    assert_eq!(current, Some(0));
    assert_eq!(
        tabs[current.unwrap() as usize].0.as_deref(),
        Some("Selected")
    );
}

#[test]
fn restore_cap_keeps_selection_metadata_after_the_tab_lines() {
    let mut contents = (0..40)
        .map(|index| format!("tab=Tab-{index}\t/tmp/tab-{index}\tsid-{index}\n"))
        .collect::<String>();
    contents.push_str("current_page=5\n");
    let (current, tabs) = parse_tabs_state(&contents);
    assert_eq!(tabs.len(), 32);
    assert_eq!(current, Some(5));
    assert_eq!(tabs[current.unwrap() as usize].0.as_deref(), Some("Tab-5"));
}

#[test]
fn active_tab_mapping_preserves_legacy_paths_and_empty_snapshot_contract() {
    let (current, tabs) = parse_tabs_state("current_page=1\n/tmp/first\n/tmp/second\n");
    assert_eq!(current, Some(1));
    assert_eq!(tabs.len(), 2);
    assert_eq!(parse_tabs_state("current_page=2\n").0, Some(2));
    let invalid = serde_json::json!({"type":"leaf","dir":"","sid":"invalid"});
    let (current, tabs) = parse_tabs_state(&format!(
        "current_page=0\ntab=Rejected\t{invalid}\ntab=First\t/tmp/first\tfirst\n"
    ));
    assert_eq!(current, Some(0));
    assert_eq!(tabs.len(), 1);
}

#[test]
fn saved_window_cli_lists_metadata_without_a_display_or_a_restore() {
    use std::fs;
    use std::process::Command;

    let root = std::env::temp_dir().join(format!("forge-list-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_forge"))
            .args(args)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("FORGE_CONFIG")
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_STATE_HOME", &root)
            .env("XDG_CACHE_HOME", &root)
            .output()
            .unwrap()
    };
    let list = || {
        let output = run(&["--list-windows", "--json"]);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let ids = || {
        let output = run(&["--list-windows", "--ids"]);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let windows = root.join("forge/windows");
    assert_eq!(ids(), "");
    assert_eq!(list(), serde_json::json!({"windows":[]}));
    assert!(!windows.exists());
    fs::create_dir_all(&windows).unwrap();
    let source = windows.join("window-1-2-3.state");
    let private = "tab=/private/example";
    fs::write(&source, private).unwrap();
    fs::write(windows.join("window-2-3-4.active"), "running").unwrap();
    let modified = fs::metadata(&source)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        list(),
        serde_json::json!({"windows":[{
            "id":"1-2-3","size_bytes":private.len(),"modified_unix_seconds":modified
        }]})
    );
    let older = windows.join("window-4-5.state");
    fs::write(&older, [0xff]).unwrap();
    fs::File::open(&older)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(ids(), "1-2-3\n4-5\n");
    fs::remove_file(older).unwrap();
    for args in [
        vec!["--ids", "--json", "--list-windows"],
        vec!["--restore-window=../1-2-3"],
        vec!["--restore-window", "1-2-3", "--safe-mode"],
        vec!["--restore-tab=1"],
        vec!["--restore-window=1-2-3", "--restore-tab", "0"],
        vec!["--inspect-window", "1-2-3", "--restore-tab=1"],
        vec!["--inspect-window", "1-2-3", "--layouts"],
        vec!["--json", "--list-windows", "--layouts"],
    ] {
        assert_eq!(run(&args).status.code(), Some(2));
    }
    let inspect = |id: &str| {
        let result = run(&["--inspect-window", id, "--json"]);
        let json = serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap();
        assert!(result.stderr.is_empty(), "{result:?}");
        assert!(!json.to_string().contains("/private"));
        assert!(!json.to_string().contains(root.to_str().unwrap()));
        (result.status.code(), json)
    };
    let (rc, report) = inspect("1-2-3");
    assert_eq!(rc, Some(0));
    assert_eq!(
        report,
        serde_json::json!({
            "id":"1-2-3", "window":{"restorable":true,"panes_per_tab":[1],
            "selected_tab":null,"omitted_layouts":false,"conversation":"absent"}
        })
    );
    assert_eq!(fs::read_to_string(&source).unwrap(), private);

    // The text preview exposes only split axes. JSON clients still receive
    // the original field set with counts in surviving tab order.
    let leaf =
        serde_json::json!({"type":"leaf", "dir":"/private/location", "sid":"private-session"});
    let split = serde_json::json!({
        "type":"split", "orientation":"h", "position":321456,
        "start":leaf, "end":{
            "type":"split", "orientation":"v", "position":111222, "start":leaf, "end":leaf
        }
    });
    let nested =
        format!("current_page=2\ntab=/private\ntab=invalid\t{{}}\ntab=private-title\t{split}\n");
    fs::write(&source, &nested).unwrap();
    let preview = run(&["--inspect-window", "1-2-3"]);
    assert!(
        preview.status.success() && preview.stderr.is_empty(),
        "{preview:?}"
    );
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(
        text.contains("Tab 2 (selected) · 3 panes · columns(pane, rows(pane, pane))"),
        "{text}"
    );
    for hidden in ["private", "321456", "111222", "invalid"] {
        assert!(!text.contains(hidden), "{text}");
    }
    let (rc, report) = inspect("1-2-3");
    assert_eq!(rc, Some(0));
    assert_eq!(
        report,
        serde_json::json!({
            "id":"1-2-3", "window":{"restorable":true,"panes_per_tab":[1,3],
            "selected_tab":2,"omitted_layouts":true,"conversation":"absent"}
        })
    );
    assert_eq!(fs::read_to_string(&source).unwrap(), nested);

    let with_layouts = || {
        let result = run(&["--layouts", "--inspect-window=1-2-3", "--json"]);
        assert!(result.stderr.is_empty(), "{result:?}");
        let json = serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap();
        (result.status.code(), json)
    };
    let mut expected = report;
    expected["window"]["layouts"] = serde_json::json!([
        "pane", {"columns":["pane", {"rows":["pane", "pane"]}]}
    ]);
    assert_eq!(with_layouts(), (Some(0), expected));
    assert_eq!(fs::read_to_string(&source).unwrap(), nested);

    fs::write(&source, "current_page=0").unwrap();
    let (rc, report) = inspect("1-2-3");
    assert_eq!(rc, Some(1));
    assert_eq!(report["window"]["restorable"], false);
    let mut expected = report;
    expected["window"]["layouts"] = serde_json::json!([]);
    assert_eq!(with_layouts(), (Some(1), expected));
    fs::write(&source, [0xff]).unwrap();
    let (rc, report) = inspect("1-2-3");
    assert_eq!(rc, Some(1));
    assert!(report["window"].is_null());
    assert!(report["error"].is_string());
    assert_eq!(with_layouts(), (Some(1), report));
    assert_eq!(fs::read(&source).unwrap(), [0xff]);
    assert_eq!(fs::read_dir(&windows).unwrap().count(), 2);
    fs::write(&source, private).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&source, windows.join("window-3-4-5.state")).unwrap();
    assert_eq!(ids(), "1-2-3\n");
    for id in ["2-3-4", "3-4-5"] {
        let (rc, report) = inspect(id);
        assert_eq!(rc, Some(1));
        assert!(report["window"].is_null());
        assert!(report["error"].is_string());
    }
    fs::remove_dir_all(&windows).unwrap();
    fs::write(&windows, "not a directory").unwrap();
    let failure = run(&["--list-windows", "--ids"]);
    assert_eq!(failure.status.code(), Some(1));
    assert!(failure.stdout.is_empty());
    fs::remove_dir_all(root).unwrap();
}
