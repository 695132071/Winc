//! 本地终端重连。读写各用一条同步管道，防止阻塞读占用写句柄。
//! 两端都验证对端的 Windows 用户，且两条管道必须属于同一进程。
#![allow(unsafe_code, reason = "Windows 本地命名管道和进程身份检查")]
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS,
        },
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

fn name(id: u64, side: &str) -> String {
    format!(
        r"\\.\pipe\winc-terminal-{}-{id:016x}-{side}",
        crate::protocol::VERSION
    )
}

/// 保留一对管道名；只在有固定标签时创建。
pub struct Listener(File, File);
impl Listener {
    /// 用系统随机数预留新会话地址。
    ///
    /// # Errors
    /// 系统调用失败或无法建立可信连接时返回错误。
    pub fn reserve() -> io::Result<(u64, Self)> {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        let mut bytes = [0; 8];
        // SAFETY: 使用系统提供程序和 8 字节的可写缓冲区。
        if unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                8,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } != 0
        {
            return Err(io::Error::other("BCryptGenRandom"));
        }
        let id = u64::from_ne_bytes(bytes).max(1);
        Ok((id, Self::bind(id, true)?))
    }

    /// 任何一个端点已存在或创建失败时返回错误。
    ///
    /// # Errors
    /// 系统调用失败或无法建立可信连接时返回错误。
    pub fn bind(id: u64, first: bool) -> io::Result<Self> {
        let open = |side, access| {
            let path: Vec<_> = name(id, side).encode_utf16().chain([0]).collect();
            // SAFETY: 路径以零结尾，默认安全属性，独占首个实例。
            let h = unsafe {
                CreateNamedPipeW(
                    path.as_ptr(),
                    access
                        | if first {
                            FILE_FLAG_FIRST_PIPE_INSTANCE
                        } else {
                            0
                        },
                    PIPE_REJECT_REMOTE_CLIENTS,
                    17,
                    65536,
                    65536,
                    0,
                    std::ptr::null(),
                )
            };
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: 成功创建的句柄只交给一个 File。
            Ok(unsafe { File::from_raw_handle(h) })
        };
        Ok(Self(
            open("in", PIPE_ACCESS_INBOUND)?,
            open("out", PIPE_ACCESS_OUTBOUND)?,
        ))
    }

    /// 等待同一用户的一对连接。
    ///
    /// # Errors
    /// 系统调用失败或无法建立可信连接时返回错误。
    pub fn accept(self) -> io::Result<(File, File)> {
        for file in [&self.0, &self.1] {
            // SAFETY: 同步管道，句柄在调用期间有效。
            unsafe {
                if ConnectNamedPipe(file.as_raw_handle(), std::ptr::null_mut()) == 0
                    && GetLastError() != ERROR_PIPE_CONNECTED
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        checked(self.0, self.1, false)
    }
}

/// 连接到当前用户的终端辅助进程。
///
/// # Errors
/// 系统调用失败或无法建立可信连接时返回错误。
pub fn connect(id: u64) -> io::Result<(File, File)> {
    let flags = SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    let writer = OpenOptions::new()
        .write(true)
        .custom_flags(flags)
        .open(name(id, "in"))?;
    let reader = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(name(id, "out"))?;
    checked(reader, writer, true)
}
fn checked(input: File, output: File, server: bool) -> io::Result<(File, File)> {
    if let Some(pid) = peer(&input, server)
        && peer(&output, server) == Some(pid)
        && same_user(pid)
    {
        Ok((input, output))
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

fn user_of(process: HANDLE, integrity: bool) -> Option<Vec<u64>> {
    let mut token = std::ptr::null_mut();
    // SAFETY: `process` 是调用方给出的有效进程句柄，`token` 是可写的栈变量。
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // `TOKEN_USER` 加上最长的 SID（68 字节）不超过 128 字节；用 `u64` 保证对齐。
    let mut buffer = vec![0u64; 16];
    let (mut needed, size) = (0, (buffer.len() * 8) as u32);
    // SAFETY: `token` 是刚打开的令牌句柄；缓冲区可写、长度如实给出；用完后关闭句柄。
    let ok = unsafe {
        let ok = GetTokenInformation(
            token,
            if integrity {
                windows_sys::Win32::Security::TokenIntegrityLevel
            } else {
                TokenUser
            },
            buffer.as_mut_ptr().cast(),
            size,
            &mut needed,
        );
        CloseHandle(token);
        ok
    };
    (ok != 0).then_some(buffer)
}

/// 进程 `pid` 是否与本进程属于同一个用户；查不到时按不是处理。
///
/// 管道的名字全机可见：别的用户可以抢先建一个同名的管道等着收目标，也可以连上来。
fn same_user(pid: u32) -> bool {
    // SAFETY: 只请求查询权限；失败时返回空句柄。
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    let theirs = user_of(process, false);
    let their_level = user_of(process, true);
    // SAFETY: `process` 是上面打开的句柄，只关闭一次。
    unsafe { CloseHandle(process) };
    // SAFETY: `GetCurrentProcess` 返回的伪句柄总是有效，不需要关闭。
    let current = unsafe { GetCurrentProcess() };
    let ours = user_of(current, false);
    let our_level = user_of(current, true);
    let (Some(theirs), Some(ours)) = (theirs, ours) else {
        return false;
    };
    let (Some(their_level), Some(our_level)) = (their_level, our_level) else {
        return false;
    };
    let sid = |user: &[u64]| {
        // SAFETY: 缓冲区由 `GetTokenInformation` 填好，开头是用户或完整性级别的 SID_AND_ATTRIBUTES，对齐足够。
        unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    };
    // SAFETY: 两个 SID 都指向各自仍然存活的缓冲区，由系统填写，格式有效。
    unsafe {
        EqualSid(sid(&theirs), sid(&ours)) != 0 && EqualSid(sid(&their_level), sid(&our_level)) != 0
    }
}

/// 管道 `pipe` 另一端的进程编号：`server` 为真时取服务的一方，否则取连上来的一方。
fn peer(pipe: &File, server: bool) -> Option<u32> {
    let (mut pid, handle) = (0, pipe.as_raw_handle() as HANDLE);
    // SAFETY: 句柄来自仍然存活的 `pipe`，`pid` 是可写的栈变量；调用失败时返回 0。
    let ok = unsafe {
        match server {
            true => GetNamedPipeServerProcessId(handle, &mut pid),
            false => GetNamedPipeClientProcessId(handle, &mut pid),
        }
    };
    (ok != 0).then_some(pid)
}
