//! Windows 本地 shell 的保留和重新接入。标签通过原有的输出记录路径配对，
//! 不依赖新窗口中重新分配的标签序号。
use super::*;
use std::fs::File;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use winc_pty::reconnect::Listener;

#[derive(Default)]
pub(super) struct Session {
    id: u64,
    listener: Option<Listener>,
    pub(super) writer: Option<File>,
    pub(super) waiting: Option<Receiver<io::Result<(File, File)>>>,
}

impl Helper {
    pub(super) fn pin(&mut self, id: u16, keep: bool) {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return;
        };
        tab.pinned = keep && tab.pty.is_some() && tab.record.is_some() && !tab.banner;
        if tab.pinned && self.session.id == 0 {
            if let Ok((id, listener)) = Listener::reserve() {
                self.session.id = id;
                self.session.listener = Some(listener);
            } else {
                tab.pinned = false;
            }
        }
        let session = if tab.pinned { self.session.id } else { 0 };
        self.send(&FromHelper::Pinned { tab: id, session });
    }

    pub(super) fn detach(&mut self) -> io::Result<bool> {
        if !self.tabs.values().any(|t| t.pinned && t.pty.is_some()) {
            return Ok(false);
        }
        let listener = match self.session.listener.take() {
            Some(l) => l,
            None => Listener::bind(self.session.id)?,
        };
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("winc-pty 接回".into())
            .spawn(move || {
                let _ = tx.send(listener.accept());
                pty::wake();
            })?;
        self.out.clear();
        self.send(&FromHelper::Detached);
        let _ = self.flush();
        self.session.writer = None;
        self.session.waiting = Some(rx);
        self.decoder = Decoder::default();
        self.out.clear();
        for (id, mut tab) in std::mem::take(&mut self.tabs) {
            if tab.pinned && tab.pty.is_some() {
                tab.parked = true;
                tab.credit = false;
                tab.process_due = false;
                tab.pasting = None;
                self.tabs.insert(id, tab);
            } else {
                record(&tab);
                if let Some(pty) = tab.pty {
                    self.close(pty);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn accept_session(&mut self) -> io::Result<()> {
        let Some(rx) = &self.session.waiting else {
            return Ok(());
        };
        let (reader, writer) = match rx.try_recv() {
            Ok(Ok(pair)) => pair,
            Err(TryRecvError::Empty) => return Ok(()),
            _ => {
                self.session.waiting = None;
                self.detach()?;
                return Ok(());
            }
        };
        self.session.waiting = None;
        let (id, listener) = Listener::reserve()?;
        self.session.id = id;
        self.session.listener = Some(listener);
        self.session.writer = Some(writer);
        pty::reconnect(reader);
        self.send(&FromHelper::Hello {
            magic: MAGIC,
            version: VERSION,
            build: winc_version::VERSION.into(),
        });
        Ok(())
    }

    pub(super) fn retire_parked(&mut self) {
        if self.session.id == 0 {
            return;
        }
        if !self.tabs.values().any(|t| t.pinned) {
            self.session.listener = None;
            self.session.id = 0;
            return;
        }
        self.tabs.retain(|_, tab| {
            if tab.parked && tab.pty.is_none() && tab.unfed.is_empty() {
                record(tab);
                return false;
            }
            true
        });
    }

    pub(super) fn resume_tab(&mut self, id: u16, path: Option<&PathBuf>, size: Size) -> bool {
        if self.session.id == 0 {
            return false;
        }
        let found = path.and_then(|path| {
            self.tabs
                .iter()
                .find_map(|(&key, t)| (t.parked && t.record.as_ref() == Some(path)).then_some(key))
        });
        // 新窗口可能以另一顺序创建标签。先移开占用目标编号的旧标签。
        if self.tabs.get(&id).is_some_and(|t| t.parked) && found != Some(id) {
            let Some(free) = (0..=u16::MAX).rev().find(|k| !self.tabs.contains_key(k)) else {
                return false;
            };
            if let Some(old) = self.tabs.remove(&id) {
                self.tabs.insert(free, old);
            }
        }
        let Some(mut tab) = found.and_then(|key| self.tabs.remove(&key)) else {
            return false;
        };
        tab.parked = false;
        tab.credit = true;
        tab.process = None;
        resize(&mut tab, size, &mut self.buf);
        tab.term.invalidate_view();
        self.tabs.insert(id, tab);
        self.send(&FromHelper::Pinned {
            tab: id,
            session: self.session.id,
        });
        true
    }
}
