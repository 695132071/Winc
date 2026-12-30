//! 本地会话使用仅当前用户可访问的目录和 Unix 域套接字。
#![allow(unsafe_code, reason = "获取当前有效用户编号")]
use std::{
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
};

fn directory(id: u64) -> PathBuf {
    PathBuf::from(format!(
        "/tmp/winc-pty-{}-{id:016x}",
        crate::protocol::VERSION
    ))
}

/// 随最后一个监听句柄销毁的本地接入点。
pub struct Listener(UnixListener, PathBuf);
impl std::os::fd::AsRawFd for Listener {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0.as_raw_fd()
    }
}
impl Listener {
    /// 建立权限为 0700 的独占目录。
    /// # Errors
    /// 随机数或套接字不可用时返回错误。
    pub fn reserve() -> io::Result<(u64, Self)> {
        use io::Read;
        let mut bytes = [0; 8];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let id = u64::from_ne_bytes(bytes).max(1);
        let dir = directory(id);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        match UnixListener::bind(dir.join("io")) {
            Ok(listener) => {
                let endpoint = Self(listener, dir);
                endpoint.0.set_nonblocking(true)?;
                Ok((id, endpoint))
            }
            Err(e) => {
                let _ = fs::remove_dir(dir);
                Err(e)
            }
        }
    }

    /// 接受一个窗口，读写各用一个句柄。
    /// # Errors
    /// 接收或复制句柄失败时返回错误。
    pub fn accept(&self) -> io::Result<(UnixStream, UnixStream)> {
        let (s, _) = self.0.accept()?;
        // 部分平台的 accept 会继承监听套接字的非阻塞标志。
        s.set_nonblocking(false)?;
        Ok((s.try_clone()?, s))
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.1.join("io"));
        let _ = fs::remove_dir(&self.1);
    }
}

/// 读写端共享一个套接字，写端释放时必须单独通知对端。
pub struct Writer(UnixStream);
impl io::Write for Writer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Write);
    }
}

/// 只连接自己创建的私有目录中的套接字。
/// # Errors
/// 目录无效、权限不符或进程已退出时返回错误。
pub fn connect(id: u64) -> io::Result<(UnixStream, Writer)> {
    let dir = directory(id);
    let meta = fs::symlink_metadata(&dir)?;
    // SAFETY: geteuid 不接收参数，始终返回有效用户编号。
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let s = UnixStream::connect(dir.join("io"))?;
    Ok((s.try_clone()?, Writer(s)))
}
