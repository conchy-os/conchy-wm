use std::fs;
use std::time::Duration;

use conchy_ipc::SizeChange;
use conchy_wm_config::{Action, WorkspaceReference};

use super::*;
use crate::session_layout::{
    capture_snapshot, lookup_desktop_exec_in, parse_restore_policy_from_kdl, read_proc_cmdline,
    RestorePolicyMode,
};

fn open_window(f: &mut Fixture, client_id: super::client::ClientId, app_id: &str, title: &str) {
    let win = f.client(client_id).create_window();
    let surface = win.surface.clone();
    win.xdg_toplevel.set_app_id(app_id.to_owned());
    win.set_title(title);
    win.commit();
    f.roundtrip(client_id);

    let win = f.client(client_id).window(&surface);
    win.attach_new_buffer();
    win.ack_last_and_commit();
    f.double_roundtrip(client_id);
}

#[test]
fn restores_three_workspaces_and_eight_windows_opened_out_of_order() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let cid = f.add_client();

    // Workspace 1: Col 0 stacked (w1 + w2), Col 1 width 700 (w3), Col 2 (w4).
    open_window(&mut f, cid, "org.test.app1", "One");
    open_window(&mut f, cid, "org.test.app2", "Two");
    f.niri_state().do_action(Action::FocusColumnLeft {}, false);
    f.niri_state()
        .do_action(Action::ConsumeWindowIntoColumn {}, false);

    open_window(&mut f, cid, "org.test.app3", "Three");
    f.niri_state()
        .do_action(Action::SetColumnWidth(SizeChange::SetFixed(700)), false);

    open_window(&mut f, cid, "org.test.app4", "Four");

    // Workspace 2: Col 0 (w5), Col 1 (w6), Floating (w7).
    open_window(&mut f, cid, "org.test.app5", "Five");
    f.niri_state().do_action(
        Action::MoveWindowToWorkspace(WorkspaceReference::Index(2), true),
        false,
    );
    open_window(&mut f, cid, "org.test.app6", "Six");
    open_window(&mut f, cid, "org.test.float", "FloatWin");
    f.niri_state()
        .do_action(Action::ToggleWindowFloating {}, false);

    // Workspace 3: Col 0 (w8).
    open_window(&mut f, cid, "org.test.app8", "Eight");
    f.niri_state().do_action(
        Action::MoveWindowToWorkspace(WorkspaceReference::Index(3), true),
        false,
    );

    f.niri_complete_animations();

    let saved = capture_snapshot(&f.niri().layout, &[]);
    assert_eq!(saved.monitors.len(), 1);
    assert_eq!(saved.monitors[0].workspaces.len(), 3);
    assert_eq!(saved.monitors[0].workspaces[0].columns.len(), 3);
    assert_eq!(saved.monitors[0].workspaces[0].columns[0].windows.len(), 2);
    assert_eq!(
        saved.monitors[0].workspaces[0].columns[1].width_fixed,
        Some(700.0)
    );
    assert_eq!(saved.monitors[0].workspaces[1].columns.len(), 2);
    assert_eq!(saved.monitors[0].workspaces[1].floating.len(), 1);
    assert_eq!(saved.monitors[0].workspaces[2].columns.len(), 1);

    // Count total saved windows == 8.
    let saved_total: usize = saved.monitors[0]
        .workspaces
        .iter()
        .map(|w| w.columns.iter().map(|c| c.windows.len()).sum::<usize>() + w.floating.len())
        .sum();
    assert_eq!(saved_total, 8);

    // Now restore into a completely fresh compositor instance opening windows IN REVERSE ORDER.
    let mut f2 = Fixture::new();
    f2.add_output(1, (1920, 1080));
    f2.niri()
        .session_restore
        .arm(&saved, Duration::from_secs(20), &[]);
    let cid2 = f2.add_client();

    for (app, title) in [
        ("org.test.app8", "Eight"),
        ("org.test.float", "FloatWin"),
        ("org.test.app6", "Six"),
        ("org.test.app5", "Five"),
        ("org.test.app4", "Four"),
        ("org.test.app3", "Three"),
        ("org.test.app2", "Two"),
        ("org.test.app1", "One"),
    ] {
        open_window(&mut f2, cid2, app, title);
    }
    f2.niri_complete_animations();

    assert_eq!(f2.niri().session_restore.pending_count(), 0);
    let restored = capture_snapshot(&f2.niri().layout, &[]);
    assert_eq!(restored.monitors[0].workspaces.len(), 3);

    // Check Workspace 1 exact column order & stacked column.
    let ws1 = &restored.monitors[0].workspaces[0];
    assert_eq!(ws1.idx, 1);
    assert_eq!(ws1.columns.len(), 3);
    let col0_apps: Vec<&str> = ws1.columns[0]
        .windows
        .iter()
        .filter_map(|w| w.app_id.as_deref())
        .collect();
    assert_eq!(col0_apps.len(), 2);
    assert!(col0_apps.contains(&"org.test.app1"));
    assert!(col0_apps.contains(&"org.test.app2"));
    assert_eq!(
        ws1.columns[1].windows[0].app_id.as_deref(),
        Some("org.test.app3")
    );
    assert_eq!(ws1.columns[1].width_fixed, Some(700.0));
    assert_eq!(
        ws1.columns[2].windows[0].app_id.as_deref(),
        Some("org.test.app4")
    );

    // Check Workspace 2 columns + floating window.
    let ws2 = &restored.monitors[0].workspaces[1];
    assert_eq!(ws2.idx, 2);
    assert_eq!(ws2.columns.len(), 2);
    assert_eq!(
        ws2.columns[0].windows[0].app_id.as_deref(),
        Some("org.test.app5")
    );
    assert_eq!(
        ws2.columns[1].windows[0].app_id.as_deref(),
        Some("org.test.app6")
    );
    assert_eq!(ws2.floating.len(), 1);
    assert_eq!(ws2.floating[0].app_id.as_deref(), Some("org.test.float"));

    // Check Workspace 3.
    let ws3 = &restored.monitors[0].workspaces[2];
    assert_eq!(ws3.idx, 3);
    assert_eq!(
        ws3.columns[0].windows[0].app_id.as_deref(),
        Some("org.test.app8")
    );

    // Ensure no temporary restore workspace names leaked.
    for (_, _, ws) in f2.niri().layout.workspaces() {
        assert!(
            ws.name()
                .is_none_or(|n| !n.starts_with("__conchy-restore-ws-")),
            "leftover temp name: {:?}",
            ws.name()
        );
    }
}

#[test]
fn desktop_exec_policy_kdl_and_proc_cmdline_work() {
    let dir_path = std::env::temp_dir().join(format!("conchy-wm-sess-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir_path);
    let app_dir = dir_path.join("applications");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        app_dir.join("org.example.Editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Editor\nStartupWMClass=my-editor\nExec=/usr/bin/my-editor --new-window %U\n",
    )
    .unwrap();

    assert_eq!(
        lookup_desktop_exec_in(std::slice::from_ref(&app_dir), "org.example.Editor"),
        Some(vec!["/usr/bin/my-editor".into(), "--new-window".into()])
    );
    assert_eq!(
        lookup_desktop_exec_in(&[app_dir], "my-editor"),
        Some(vec!["/usr/bin/my-editor".into(), "--new-window".into()])
    );

    let policy = parse_restore_policy_from_kdl(
        "session-restore {\n    mode \"always\"\n    slot-timeout 35\n    exclude \"conchy-lock\" \"foo\"\n}\n",
    );
    assert_eq!(policy.mode, RestorePolicyMode::Always);
    assert_eq!(policy.slot_timeout_secs, 35);
    assert_eq!(policy.exclude, vec!["conchy-lock", "foo"]);

    let self_pid = std::process::id() as i32;
    assert!(read_proc_cmdline(self_pid).is_some());
    let _ = fs::remove_dir_all(&dir_path);
}
