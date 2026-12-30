//! 一个辅助进程拥有 PTY。窗口只拥有自己的标签编号和请求编号。
use super::*;
#[cfg(windows)]
use std::fs::File as Pipe;
#[cfg(unix)]
use std::os::unix::net::UnixStream as Pipe;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    io::Read,
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
};
use winc_pty::reconnect::Listener;

enum Notice {
    #[cfg(windows)]
    Join(u64, Pipe, Pipe),
    Message(usize, Box<ToHelper>),
    Left(usize),
}
#[derive(Clone)]
struct Notify {
    tx: SyncSender<Notice>,
    #[cfg(unix)]
    wake: Arc<Pipe>,
}
impl Notify {
    fn post(&self, n: Notice) -> bool {
        if self.tx.send(n).is_err() {
            return false;
        }
        #[cfg(windows)]
        pty::wake();
        #[cfg(unix)]
        let _ = (&*self.wake).write(&[1]);
        true
    }
}
struct Bus {
    notify: Notify,
    rx: Receiver<Notice>,
    #[cfg(unix)]
    signal: Pipe,
}
impl Bus {
    fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(32);
        #[cfg(unix)]
        let (signal, wake) = Pipe::pair()?;
        #[cfg(unix)]
        {
            signal.set_nonblocking(true)?;
            wake.set_nonblocking(true)?;
        }
        Ok(Self {
            rx,
            notify: Notify {
                tx,
                #[cfg(unix)]
                wake: Arc::new(wake),
            },
            #[cfg(unix)]
            signal,
        })
    }
}

struct Endpoint {
    id: u64,
    #[cfg(windows)]
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    listener: Listener,
}
#[cfg(windows)]
impl Drop for Endpoint {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // 唤醒阻塞的 accept，不设定时轮询。
        let _ = winc_pty::reconnect::connect(self.id);
    }
}

#[derive(Default)]
struct Window {
    // 本窗口标签号 -> 辅助进程内部编号。
    tabs: BTreeMap<u16, u16>,
    writer: Option<SyncSender<Vec<u8>>>,
    failed: bool,
}
#[derive(Default)]
pub(super) struct Session {
    pub(super) detached: bool,
    bus: Option<Bus>,
    endpoint: Option<Endpoint>,
    windows: BTreeMap<usize, Window>,
    next: usize,
    source: usize,
}
impl Session {
    #[cfg(unix)]
    pub(super) fn signal(&self) -> i32 {
        self.bus.as_ref().map_or(-1, |b| b.signal.as_raw_fd())
    }
    #[cfg(unix)]
    pub(super) fn listener_fd(&self) -> i32 {
        self.endpoint
            .as_ref()
            .map_or(-1, |e| e.listener.as_raw_fd())
    }
    #[cfg(unix)]
    pub(super) fn accept_ready(&mut self) {
        if let Some(e) = &self.endpoint
            && let Ok((r, w)) = e.listener.accept()
        {
            let _ = self.join(r, w);
        }
    }
    fn listen(&mut self) -> io::Result<u64> {
        if let Some(e) = &self.endpoint {
            return Ok(e.id);
        }
        let (id, listener) = Listener::reserve()?;
        #[cfg(unix)]
        {
            self.endpoint = Some(Endpoint { id, listener });
        }
        #[cfg(windows)]
        {
            let stop = Arc::new(AtomicBool::new(false));
            let cancelled = stop.clone();
            let notify = self.bus.as_ref().unwrap().notify.clone();
            std::thread::Builder::new()
                .name("winc-pty 接入".into())
                .spawn(move || {
                    let mut listener = listener;
                    loop {
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        let pair = listener.accept();
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        {
                            let Ok(next) = Listener::bind(id, false) else {
                                break;
                            };
                            listener = next;
                        }
                        if let Ok((r, w)) = pair
                            && !notify.post(Notice::Join(id, r, w))
                        {
                            break;
                        }
                    }
                })?;
            self.endpoint = Some(Endpoint { id, stop });
        }
        Ok(id)
    }
    fn join(&mut self, r: Pipe, mut w: Pipe) -> io::Result<()> {
        if self.windows.len() >= 16 {
            return Ok(());
        }
        self.next += 1;
        let key = self.next;
        let notify = self.bus.as_ref().unwrap().notify.clone();
        let gone = notify.clone();
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(32);
        std::thread::Builder::new()
            .name("winc-pty 窗口写".into())
            .spawn(move || {
                for bytes in rx {
                    if w.write_all(&bytes).is_err() {
                        gone.post(Notice::Left(key));
                        break;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("winc-pty 窗口读".into())
            .spawn(move || {
                read_window(r, key, &notify);
                notify.post(Notice::Left(key));
            })?;
        let mut hello = Vec::new();
        FromHelper::Hello {
            magic: MAGIC,
            version: VERSION,
            build: winc_version::VERSION.into(),
        }
        .encode(&mut hello);
        let _ = tx.send(hello);
        self.windows.insert(
            key,
            Window {
                writer: Some(tx),
                ..Default::default()
            },
        );
        Ok(())
    }

    fn viewers(&self, id: u16) -> usize {
        self.windows
            .values()
            .filter(|w| w.tabs.values().any(|k| *k == id))
            .count()
    }

    pub(super) fn send(&mut self, message: &FromHelper, out: &mut Vec<u8>) {
        if self.bus.is_none() {
            message.encode(out);
            return;
        }
        for (&key, window) in &mut self.windows {
            if matches!(
                message,
                FromHelper::History { .. } | FromHelper::Failed { .. }
            ) && self.source != key
            {
                continue;
            }
            let id = match message {
                FromHelper::Frame { tab, .. }
                | FromHelper::History { tab, .. }
                | FromHelper::Event { tab, .. }
                | FromHelper::Blocks { tab, .. }
                | FromHelper::Process { tab, .. }
                | FromHelper::Exited { tab, .. }
                | FromHelper::Disconnected { tab }
                | FromHelper::Failed { tab, .. }
                | FromHelper::Remote { tab, .. }
                | FromHelper::Pinned { tab, .. } => tab,
                _ => continue,
            };
            let Some(local) = window
                .tabs
                .iter()
                .find_map(|(local, k)| (k == id).then_some(*local))
            else {
                continue;
            };
            if let Some(writer) = &window.writer {
                let mut bytes = Vec::new();
                message.encode_for(&mut bytes, Some(local));
                if writer.try_send(bytes).is_err() {
                    window.failed = true;
                }
            } else {
                message.encode_for(out, Some(local));
            }
        }
    }
}

fn read_window(mut r: Pipe, key: usize, notify: &Notify) {
    let mut decoder = Decoder::default();
    let mut buf = vec![0; READ_CHUNK];
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 {
            break;
        }
        decoder.push(&buf[..n]);
        loop {
            match decoder.next_message::<ToHelper>() {
                Ok(Some(m)) => {
                    if !notify.post(Notice::Message(key, Box::new(m))) {
                        return;
                    }
                }
                Ok(None) => break,
                Err(_) => return,
            }
        }
    }
}

impl Helper {
    pub(super) fn pin(&mut self, id: u16, keep: bool) {
        let Some(tab) = self.tabs.get(&id) else {
            return;
        };
        let allowed = keep && tab.pty.is_some() && tab.record.is_some();
        if allowed
            && self.session.bus.is_none()
            && let Ok(bus) = Bus::new()
        {
            self.session.bus = Some(bus);
            self.session.windows.entry(0).or_default().tabs =
                self.tabs.keys().map(|&id| (id, id)).collect();
        }
        let session = if allowed && self.session.bus.is_some() {
            self.session.listen().unwrap_or(0)
        } else {
            0
        };
        if let Some(tab) = self.tabs.get_mut(&id) {
            tab.pinned = session != 0;
        }
        self.send(&FromHelper::Pinned { tab: id, session });
        self.retire_parked();
    }

    pub(super) fn route(&mut self, key: usize, mut message: ToHelper) {
        if self.session.bus.is_none() {
            self.handle(message);
            return;
        }
        if !self.session.windows.contains_key(&key) {
            return;
        }
        self.session.source = key;
        let spawn = matches!(
            message,
            ToHelper::Attach { .. } | ToHelper::Spawn { .. } | ToHelper::SpawnRemote { .. }
        );
        let close = matches!(message, ToHelper::Close { .. });
        let forget = matches!(message, ToHelper::Record { save: false, .. });
        let path = match &message {
            ToHelper::Spawn {
                record: Some(r), ..
            }
            | ToHelper::Attach { record: r, .. } => Some(path_of(r.clone())),
            _ => None,
        };
        let local = match &mut message {
            ToHelper::Attach { tab, .. }
            | ToHelper::Spawn { tab, .. }
            | ToHelper::SpawnRemote { tab, .. }
            | ToHelper::Input { tab, .. }
            | ToHelper::Resize { tab, .. }
            | ToHelper::Credit { tab }
            | ToHelper::History { tab, .. }
            | ToHelper::Output { tab, .. }
            | ToHelper::Clear { tab }
            | ToHelper::Record { tab, .. }
            | ToHelper::Close { tab }
            | ToHelper::Stop { tab }
            | ToHelper::Remote { tab, .. }
            | ToHelper::Pin { tab, .. } => tab,
            ToHelper::Theme(_) => {
                self.handle(message);
                return;
            }
        };
        let external = *local;
        if spawn {
            if let Some(path) = path
                && let Some((&id, tab)) = self
                    .tabs
                    .iter_mut()
                    .find(|(_, t)| t.pinned && t.pty.is_some() && t.record.as_ref() == Some(&path))
            {
                let w = self.session.windows.get_mut(&key).unwrap();
                if w.tabs.values().any(|v| *v == id) {
                    return;
                }
                w.tabs.insert(external, id);
                tab.parked = false;
                tab.credit = true;
                tab.process = None;
                if let ToHelper::Spawn { size, .. } | ToHelper::Attach { size, .. } = message {
                    resize(tab, size, &mut self.buf);
                }
                tab.term.invalidate_view();
                let session = self.session.endpoint.as_ref().map_or(0, |e| e.id);
                self.send(&FromHelper::Pinned { tab: id, session });
                return;
            }
            let Some(id) = (0..=u16::MAX)
                .find(|i| !self.tabs.contains_key(i) && self.session.viewers(*i) == 0)
            else {
                return;
            };
            self.session
                .windows
                .get_mut(&key)
                .unwrap()
                .tabs
                .insert(external, id);
            *local = id;
        } else {
            let Some(&id) = self.session.windows[&key].tabs.get(&external) else {
                return;
            };
            *local = id;
            let shared = self.session.viewers(id) > 1;
            if forget && shared {
                return;
            }
            if close {
                self.session
                    .windows
                    .get_mut(&key)
                    .unwrap()
                    .tabs
                    .remove(&external);
                if shared {
                    return;
                }
            }
        }
        self.handle(message);
    }

    fn leave(&mut self, key: usize) {
        let Some(w) = self.session.windows.remove(&key) else {
            return;
        };
        for id in w.tabs.into_values() {
            if self.session.viewers(id) != 0 {
                continue;
            }
            if let Some(tab) = self.tabs.get_mut(&id) {
                if tab.pinned && tab.pty.is_some() {
                    tab.parked = true;
                    tab.credit = false;
                    tab.process_due = false;
                    tab.pasting = None;
                } else {
                    record(tab);
                    self.handle(ToHelper::Close { tab: id });
                }
            }
        }
    }

    pub(super) fn detach(&mut self) -> bool {
        if self.session.bus.is_none() {
            return false;
        }
        self.leave(0);
        self.out.clear();
        FromHelper::Detached.encode(&mut self.out);
        let _ = self.flush();
        self.out.clear();
        self.session.detached = true;
        !self.tabs.is_empty() || !self.session.windows.is_empty()
    }

    pub(super) fn notices(&mut self) {
        let Some(_bus) = &self.session.bus else {
            return;
        };
        #[cfg(unix)]
        {
            let _ = (&_bus.signal).read(&mut [0; 64]);
        }
        for _ in 0..64 {
            let Some(bus) = self.session.bus.as_ref() else {
                break;
            };
            let Ok(n) = bus.rx.try_recv() else {
                break;
            };
            match n {
                Notice::Message(k, m) => self.route(k, *m),
                Notice::Left(k) => self.leave(k),
                #[cfg(windows)]
                Notice::Join(id, r, w) => {
                    if self.session.endpoint.as_ref().is_some_and(|e| e.id == id) {
                        let _ = self.session.join(r, w);
                    }
                }
            }
        }
        self.session.source = 0;
    }

    pub(super) fn retire_parked(&mut self) {
        if self.session.bus.is_none() {
            return;
        }
        while let Some((&k, _)) = self.session.windows.iter().find(|(_, w)| w.failed) {
            self.leave(k);
        }
        self.tabs.retain(|_, t| {
            if t.parked && t.pty.is_none() && t.unfed.is_empty() {
                record(t);
                return false;
            }
            true
        });
        if !self.tabs.values().any(|t| t.pinned && t.pty.is_some()) {
            self.session.endpoint = None;
            if !self.session.detached
                && self.session.windows.len() == 1
                && self.session.windows[&0].tabs.iter().all(|(a, b)| a == b)
            {
                self.session = Session::default();
            }
        }
    }
}
