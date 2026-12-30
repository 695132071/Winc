//! Windows 本地会话跨客户端重连。
#![cfg(windows)]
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
            c.send(&ToHelper::Pin { tab, keep: true });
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
            c.send(&ToHelper::Pin { tab, keep: false });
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
