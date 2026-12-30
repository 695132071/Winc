//! 编辑器终端：移动时保留会话，复用文件标签的拖放和窗格，并可移回面板。

use super::*;
use crate::app::terminal::TermTab;
use crate::app::workspace::panes::TabDrop;
use winc_editor::panes::Axis;
use winc_pty::protocol::Line;

fn terminal_app(name: &str) -> (App, PathBuf, DocumentId) {
    let dir = sample_folder(name);
    let mut app = app_with(&dir.join("short.rs"), false);
    let file = app.editor.active().unwrap().id;
    app.config.terminal_enabled = Some(true);
    app.terminal.primary.open = true;
    app.terminal.height = crate::app::terminal::DEFAULT_HEIGHT;
    app.relayout();
    let mut tab = TermTab::new(1, app.terminal_size());
    tab.name = "session".into();
    tab.rows[0] = Line {
        text: "retained output".into(),
        ..Line::default()
    };
    app.terminal.tabs.push(tab);
    app.focus = Focus::Terminal;
    paint(&mut app);
    (app, dir, file)
}

#[test]
fn terminal_pin_fades_and_reverses_without_jumping() {
    use winc_pty::protocol::FromHelper;
    let (mut app, _, _) = terminal_app("terminal-pin-color");
    let id = app.terminal.tabs[0].id;
    app.terminal.strip.frozen = Some(std::time::Duration::from_millis(80));
    app.terminal_message(FromHelper::Pinned {
        tab: id,
        session: 7,
    });
    let mid = app.terminal.strip.pin_amount(id, true);
    assert!(mid > 0.0 && mid < 1.0);
    paint(&mut app);
    app.terminal.strip.frozen = Some(std::time::Duration::ZERO);
    app.terminal_message(FromHelper::Pinned {
        tab: id,
        session: 0,
    });
    assert!((app.terminal.strip.pin_amount(id, false) - mid).abs() < f32::EPSILON);
}

#[test]
fn retained_terminal_tracks_helper_confirmation() {
    use winc_pty::protocol::FromHelper;
    let (mut app, dir, _) = terminal_app("terminal-retain");
    app.store.state_path = Some(dir.join("state.json"));
    let tab = app.terminal.tabs.last_mut().unwrap();
    tab.output = Some("saved-1".into());
    let id = tab.id;
    assert_eq!(app.terminal_pin_state(id), Some(false));
    for debug in [false, true] {
        let mut run = crate::app::terminal::run::RunEntry::new(
            dir.clone(),
            winc_config::RunConfig::default(),
        );
        run.debug = debug;
        app.terminal.tabs.last_mut().unwrap().run = Some(run);
        assert!(app.terminal_session_with_tabs(&[]).is_none());
        app.terminal_message(FromHelper::Pinned {
            tab: id,
            session: 91,
        });
        assert_eq!(app.terminal_pin_state(id), Some(true));
        assert_eq!(app.terminal_session_with_tabs(&[]).unwrap().keep_alive, 91);
        app.terminal_message(FromHelper::Pinned {
            tab: id,
            session: 0,
        });
    }
    app.terminal.tabs.last_mut().unwrap().run = None;
    for session in [u64::MAX, 0] {
        app.terminal_message(FromHelper::Pinned { tab: id, session });
        assert_eq!(app.terminal_pin_state(id), Some(session != 0));
        assert_eq!(
            app.terminal_session_with_tabs(&[]).unwrap().keep_alive,
            session
        );
    }
}

#[test]
fn terminal_editor_alt_drag_moves_a_single_live_session_instead_of_duplicating_it() {
    let (mut app, dir, file) = terminal_app("terminal-editor-alt");
    app.move_terminal_to_editor();
    paint(&mut app);
    let terminal = app.editor.active().unwrap().id;
    let source = app.editor.panes.focused;
    app.pointer.modifiers = winit::keyboard::ModifiersState::ALT;
    app.drop_tabs(
        &[terminal],
        terminal,
        TabDrop::Split {
            pane: source,
            axis: Axis::Row,
            before: false,
        },
        true,
    );
    paint(&mut app);
    assert_eq!(
        app.editor
            .tabs()
            .iter()
            .map(|doc| doc.id)
            .collect::<Vec<_>>(),
        [terminal]
    );
    let other = app
        .editor
        .panes
        .others
        .iter()
        .find(|pane| pane.id == source)
        .unwrap();
    assert_eq!(other.tabs, [file]);
    assert_eq!(
        app.terminal
            .all_tabs()
            .map(|tab| tab.id)
            .collect::<Vec<_>>(),
        [1]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn renaming_a_split_terminal_survives_repainting_the_other_pane() {
    let (mut app, dir, _) = terminal_app("terminal-editor-rename");
    app.terminal.tabs.push(TermTab::new(2, app.terminal_size()));
    app.move_terminal_to_editor();
    let left = app.editor.active().unwrap().id;
    app.move_terminal_tab_to_editor(
        2,
        TabDrop::Split {
            pane: app.editor.panes.focused,
            axis: Axis::Row,
            before: false,
        },
    );
    let right = app.editor.active().unwrap().id;
    paint(&mut app);
    let tab = app.hits.tabs[0].tab;
    right_click(&mut app, (tab.x + tab.w / 2.0, tab.y + tab.h / 2.0));
    app.run_menu_command(MenuCommand::RenameTerminal);
    paint(&mut app);
    app.on_ime(winit::event::Ime::Commit("server".into()));
    app.finish_terminal_rename(true);
    let titles = [left, right].map(|id| app.editor.document(id).unwrap().title.as_deref());
    assert_eq!(titles, [Some("session"), Some("server")]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn double_clicking_an_editor_terminal_tab_renames_it() {
    let (mut app, dir, _) = terminal_app("terminal-editor-double-click-rename");
    app.move_terminal_to_editor();
    paint(&mut app);
    let index = app.editor.active.unwrap();
    let tab = app
        .hits
        .tabs
        .iter()
        .find(|hit| hit.index == index)
        .unwrap()
        .tab;
    let at = (tab.x + tab.w / 2.0, tab.y + tab.h / 2.0);
    click(&mut app, at);
    app.on_mouse_down(MouseButton::Left);
    assert!(app.terminal.rename.is_none());
    app.on_mouse_up(MouseButton::Left);
    assert_eq!(app.focus, Focus::TerminalRename);
    assert!(app.terminal.rename.is_some());
    paint(&mut app);
    app.on_ime(winit::event::Ime::Commit("server".into()));
    app.finish_terminal_rename(true);
    assert_eq!(app.terminal.tab().unwrap().name, "server");
    assert_eq!(
        app.editor.active().unwrap().title.as_deref(),
        Some("server")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// 需要与应用同版本的辅助进程。通过 `WINC_PTY` 指定路径后单独运行。
#[test]
#[ignore = "requires WINC_PTY"]
fn live_task_window_handoff() {
    use crate::winc::{Request, Winc};
    fn until(app: &mut App, condition: impl Fn(&App) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            app.poll_terminal();
            app.sync_terminal();
            paint(app);
            app.after_terminal_frame();
            if condition(app) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tabs: {:?}",
                app.terminal
                    .tabs
                    .iter()
                    .map(|t| (
                        &t.name,
                        t.keep_alive,
                        t.rows.iter().map(|l| &l.text).collect::<Vec<_>>()
                    ))
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    for debug in [false, true] {
        let dir = sample_folder(if debug { "live-debug" } else { "live-run" });
        let mut winc = Winc::new(None, None);
        let first = winc.add_detached(app_with(&dir.join("short.rs"), false));
        let second = winc.add_detached(blank_app(false));
        let a = winc.app(first);
        a.config.terminal_enabled = Some(true);
        a.store.state_path = Some(dir.join("state.json"));
        #[cfg(windows)]
        let args = [
            "powershell.exe",
            "-NoProfile",
            "-Command",
            "Write-Output ('process-'+$PID); Start-Sleep -Seconds 45",
        ];
        #[cfg(unix)]
        let args = ["/bin/sh", "-c", "echo process-$$; sleep 45"];
        let args = args.map(str::to_owned);
        if debug {
            a.run_debuggee(&dir, "retained".into(), &args, ".".into(), vec![]);
        } else {
            let config = winc_config::RunConfig {
                name: "retained".into(),
                command: args[0].clone(),
                args: args[1..].to_vec(),
                ..Default::default()
            };
            a.start_run(crate::app::terminal::run::RunEntry::new(
                dir.clone(),
                config,
            ));
        }
        let pid = |app: &App| {
            app.terminal
                .tabs
                .iter()
                .flat_map(|t| t.rows.iter())
                .find(|l| l.text.starts_with("process-"))
                .map(|l| l.text.clone())
        };
        until(a, |app| pid(app).is_some());
        let original = pid(a);
        let id = a.terminal.tabs[0].id;
        a.toggle_terminal_pin(id);
        until(a, |app| app.terminal_pin_state(id) == Some(true));
        a.share_terminal(id);
        let (requests, _) = winc.settle_for_test();
        let session = requests
            .into_iter()
            .find_map(|r| {
                if let Request::ShareTerminal(s) = r {
                    Some(s)
                } else {
                    None
                }
            })
            .unwrap();
        let b = winc.app(second);
        b.config.terminal_enabled = Some(true);
        b.store.state_path = Some(dir.join("state.json"));
        b.open_shared_terminal(&session);
        until(b, |app| pid(app).is_some());
        assert_eq!(pid(b), original);
        let saved = winc.app(first).terminal_session_with_tabs(&[]).unwrap();
        winc.app(first).close_all_terminal_tabs();
        winc.app(second).close_all_terminal_tabs();
        let b = winc.app(first);
        b.restore_terminal(&saved);
        until(b, |app| pid(app).is_some());
        assert_eq!(pid(b), original);
        let id = b.terminal.tabs[0].id;
        b.confirmed_terminal_close(id, true);
        assert!(b.terminal.tabs.is_empty());
    }
}
