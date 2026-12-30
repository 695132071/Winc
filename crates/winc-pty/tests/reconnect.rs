//! 本地会话跨客户端重连。
use std::{
    path::Path,
    time::{Duration, Instant},
};
use winc_pty::{
    client::{Client, Poll},
    protocol::{FromHelper, Size, ToHelper},
};

fn wait(c: &Client, mut check: impl FnMut(FromHelper) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        match c.poll() {
            Poll::Message(m) => {
                if check(m) {
                    return;
                }
            }
            Poll::Closed => panic!("helper closed"),
            Poll::Empty => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("timeout");
}

#[cfg(windows)]
#[test]
fn powershell_survives_two_reconnects() {
    let exe = Path::new(env!("CARGO_BIN_EXE_winc-pty"));
    let path = std::env::temp_dir().join(format!("winc-reconnect-{}.txt", std::process::id()));
    let mut session = 0;
    let mut pid = String::new();
    for tab in 1..=3 {
        let c = Client::resume(exe, session, || {}).unwrap();
        wait(&c, |m| matches!(m, FromHelper::Hello { .. }));
        let script = concat!(
            "Write-Output ('live-'+$PID); Start-Sleep -Milliseconds 900; ",
            "Write-Output 'offline-output'; Start-Sleep -Seconds 35"
        );
        let shell = std::env::var("SystemRoot").unwrap();
        let program = format!(r"{shell}\System32\WindowsPowerShell\v1.0\powershell.exe");
        let args = ["-NoProfile", "-NoLogo", "-Command", script];
        c.send(&ToHelper::Spawn {
            tab,
            program: Some(program.into_bytes()),
            args: args.iter().map(|a| a.as_bytes().to_vec()).collect(),
            login: false,
            cwd: b"/".to_vec(),
            env: std::env::vars()
                .map(|(k, v)| (k.into_bytes(), v.into_bytes()))
                .collect(),
            scrollback: 100,
            size: Size {
                cols: 90,
                rows: 24,
                width: 900,
                height: 480,
            },
            integration: None,
            banner: vec![],
            replay: vec![],
            record: Some(path.as_os_str().as_encoded_bytes().to_vec()),
        });
        if tab == 1 {
            c.send(&ToHelper::Pin {
                tab,
                keep: true,
                task: None,
            });
        }
        let mut next = 0;
        let mut seen = false;
        wait(&c, |m| {
            match m {
                FromHelper::Pinned {
                    tab: id,
                    session: s,
                } if id == tab => {
                    assert_ne!(s, 0);
                    next = s;
                }
                FromHelper::Frame { tab: id, frame } if id == tab => {
                    c.send(&ToHelper::Credit { tab });
                    for (_, line) in &frame.lines {
                        if line.text.starts_with("live-") {
                            if tab == 1 {
                                pid = line.text.clone();
                            } else {
                                assert_eq!(line.text, pid);
                                assert!(frame.full);
                                assert!(
                                    frame
                                        .lines
                                        .iter()
                                        .any(|(_, l)| l.text.contains("offline-output"))
                                );
                            }
                            seen = true;
                        }
                    }
                }
                _ => {}
            }
            seen && next != 0
        });
        session = next;
        if tab == 3 {
            c.send(&ToHelper::Pin {
                tab,
                keep: false,
                task: None,
            });
            wait(&c, |m| matches!(m, FromHelper::Pinned { session: 0, .. }));
            assert!(winc_pty::reconnect::connect(session).is_err());
            c.send(&ToHelper::Close { tab });
            let deadline = Instant::now() + Duration::from_secs(8);
            while !matches!(c.poll(), Poll::Closed) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        drop(c);
        std::thread::sleep(Duration::from_millis(if tab == 1 { 1600 } else { 300 }));
    }
    let _ = std::fs::remove_file(path);
}

fn attach(c: &Client, tab: u16, path: &Path) {
    wait(c, |m| matches!(m, FromHelper::Hello { .. }));
    #[cfg(windows)]
    let (program, args) = (
        std::env::var("COMSPEC").unwrap(),
        vec![
            b"/D".to_vec(),
            b"/Q".to_vec(),
            b"/K".to_vec(),
            b"echo sharing-ready".to_vec(),
        ],
    );
    #[cfg(unix)]
    let (program, args) = (
        String::from("/bin/sh"),
        vec![b"-c".to_vec(), b"echo sharing-ready; exec /bin/sh".to_vec()],
    );
    c.send(&ToHelper::Spawn {
        tab,
        program: Some(program.into_bytes()),
        args,
        login: false,
        cwd: b"/".to_vec(),
        env: std::env::vars()
            .map(|(k, v)| (k.into_bytes(), v.into_bytes()))
            .collect(),
        scrollback: 100,
        size: Size {
            cols: 90,
            rows: 24,
            width: 900,
            height: 480,
        },
        integration: None,
        banner: b"task\r\n".to_vec(),
        replay: Vec::new(),
        record: Some(path.as_os_str().as_encoded_bytes().to_vec()),
    });
}

fn output(c: &Client, tab: u16, word: &str) {
    wait(c, |message| {
        if let FromHelper::Frame { tab: id, frame } = message {
            assert_eq!(id, tab);
            c.send(&ToHelper::Credit { tab });
            return frame.lines.iter().any(|(_, l)| l.text.trim() == word);
        }
        false
    });
}

fn command(c: &Client, tab: u16, word: &str) {
    c.send(&ToHelper::Input {
        tab,
        bytes: format!("echo {word}\r").into_bytes(),
        rest: 0,
    });
}

#[test]
fn concurrent_windows_share_task_and_survive_owner_close() {
    let exe = Path::new(env!("CARGO_BIN_EXE_winc-pty"));
    let path = std::env::temp_dir().join(format!("run-share-{}", std::process::id()));
    let first = Client::start(exe, || {}).unwrap();
    attach(&first, 1, &path);
    output(&first, 1, "sharing-ready");
    first.send(&ToHelper::Pin {
        tab: 1,
        keep: true,
        task: None,
    });
    let mut session = 0;
    wait(&first, |m| {
        if let FromHelper::Pinned { session: id, .. } = m {
            session = id;
            return true;
        }
        false
    });
    assert_ne!(session, 0);
    let other = Client::resume(exe, session, || {}).unwrap();
    wait(&other, |m| matches!(m, FromHelper::Hello { .. }));
    other.send(&ToHelper::Attach {
        tab: 42,
        record: path.as_os_str().as_encoded_bytes().to_vec(),
        size: Size {
            cols: 90,
            rows: 24,
            width: 900,
            height: 480,
        },
    });
    output(&other, 42, "sharing-ready");
    command(&other, 42, "second-window");
    output(&first, 1, "second-window");
    output(&other, 42, "second-window");
    command(&first, 1, "original-window");
    output(&other, 42, "original-window");
    first.send(&ToHelper::Record {
        tab: 1,
        save: false,
    });
    first.send(&ToHelper::Close { tab: 1 });
    drop(first);
    command(&other, 42, "still-running");
    output(&other, 42, "still-running");
    other.send(&ToHelper::Close { tab: 42 });
    let deadline = Instant::now() + Duration::from_secs(8);
    while !matches!(other.poll(), Poll::Closed) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!path.exists());
}

#[test]
fn expired_task_cannot_launch_a_replacement() {
    let exe = Path::new(env!("CARGO_BIN_EXE_winc-pty"));
    let client = Client::start(exe, || {}).unwrap();
    wait(&client, |m| matches!(m, FromHelper::Hello { .. }));
    client.send(&ToHelper::Attach {
        tab: 3,
        record: b"debug-expired".to_vec(),
        size: Size {
            cols: 80,
            rows: 24,
            width: 800,
            height: 480,
        },
    });
    wait(&client, |m| matches!(m, FromHelper::Failed { tab: 3, .. }));
}
