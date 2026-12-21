//! 单实例。
//!
//! - Windows：命名 Mutex `Local\Echo.UI`，已有实例时找窗口激活；
//! - Linux：`flock` 锁文件 `<runtime>/echo/ui.lock`（Windows 命名 Mutex 的等价物）；
//!   主窗口的激活 / 页面跳转走 UI 自己的 Unix socket（见 `protocol`）。

#[cfg(windows)]
mod imp {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    use crate::window::{MAIN_CLASS_NAME, wide};

    const MUTEX_NAME: &str = r"Local\Echo.UI";

    /// 持有期间本进程是唯一实例。
    pub struct InstanceGuard(HANDLE);

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: 句柄由 CreateMutexW 返回，只关闭一次
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn acquire() -> Option<InstanceGuard> {
        acquire_named(MUTEX_NAME)
    }

    pub fn main_window_open() -> bool {
        let class = wide(MAIN_CLASS_NAME);
        // SAFETY: class 以 0 结尾
        !unsafe { FindWindowW(class.as_ptr(), null()) }.is_null()
    }

    pub fn acquire_named(base: &str) -> Option<InstanceGuard> {
        let name = wide(&echo_core::paths::instance_name(base));
        // SAFETY: name 是以 0 结尾的 UTF-16 字符串
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        // SAFETY: 紧跟在 CreateMutexW 之后读取
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already {
            if !handle.is_null() {
                // SAFETY: 同上
                unsafe { CloseHandle(handle) };
            }
            return None;
        }
        // 创建失败（极少见）时不阻止启动
        Some(InstanceGuard(handle))
    }

    pub fn activate_existing() {
        let class = wide(MAIN_CLASS_NAME);
        for _ in 0..20 {
            // SAFETY: class 以 0 结尾；窗口标题不限
            let hwnd = unsafe { FindWindowW(class.as_ptr(), null()) };
            if !hwnd.is_null() {
                // SAFETY: hwnd 是有效的顶层窗口句柄（可能已失效，失败无副作用）
                unsafe {
                    ShowWindow(
                        hwnd,
                        if IsIconic(hwnd) != 0 {
                            SW_RESTORE
                        } else {
                            SW_SHOW
                        },
                    );
                    SetForegroundWindow(hwnd);
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        echo_core::log_warn!("另一个 Echo 实例正在运行，但没有找到它的窗口");
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const MUTEX_NAME: &str = r"Local\Echo.UI";

    /// 持有期间本进程是唯一实例（进程退出或 drop 时自动释放 flock）。
    pub struct InstanceGuard(File);

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            // SAFETY: fd 由 File 持有，只解锁一次；关闭也会自动释放
            unsafe {
                libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }

    /// Windows 的 Mutex 名 → 锁文件名。已知实例共用固定名字，未知名字用哈希得到独立锁文件，
    /// 避免不同进程/测试互相抢同一把锁。
    pub(super) fn lock_kind(base: &str) -> String {
        let lower = base.to_ascii_lowercase();
        if lower.contains("updater") {
            "updater".into()
        } else if lower.contains("card") {
            "card".into()
        } else if lower == MUTEX_NAME.to_ascii_lowercase() {
            "ui".into()
        } else {
            // FNV-1a 64-bit：稳定、无额外依赖
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in base.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            format!("named-{hash:016x}")
        }
    }

    pub fn acquire() -> Option<InstanceGuard> {
        acquire_named(MUTEX_NAME)
    }

    /// 主窗口的 UI socket 能否连上（界面进程在运行）。
    pub fn main_window_open() -> bool {
        UnixStream::connect(echo_core::ipc::ui_socket_for_current_user()).is_ok()
    }

    pub fn acquire_named(base: &str) -> Option<InstanceGuard> {
        let _ = echo_core::ipc::ensure_runtime_dir();
        let path = echo_core::ipc::lock_path_for_current_user(&lock_kind(base));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .ok()?;
        // SAFETY: file 的 fd 有效；LOCK_NB 不阻塞
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            // 记下持锁进程号，方便排查（先截断，避免旧内容残留）
            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.write_all(format!("{}\n", std::process::id()).as_bytes());
            Some(InstanceGuard(file))
        } else {
            None
        }
    }

    /// 向已运行的界面进程发一条命令（一行文本，如 `activate` / `open settings`）。
    pub fn send_ui_command(cmd: &str) -> io::Result<String> {
        let path = echo_core::ipc::ui_socket_for_current_user();
        let mut stream = UnixStream::connect(&path)?;
        let timeout = Some(Duration::from_secs(2));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        stream.write_all(format!("{cmd}\n").as_bytes())?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(line.trim().to_string())
    }

    /// 找到已运行实例的主窗口并激活。对方可能还在启动，最多等 2 秒。
    pub fn activate_existing() {
        for _ in 0..20 {
            if let Ok(reply) = send_ui_command("activate")
                && reply == "ok"
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        echo_core::log_warn!("另一个 Echo 实例正在运行，但没有找到它的界面 socket");
    }
}

#[allow(unused_imports)]
pub use imp::{InstanceGuard, acquire, acquire_named, activate_existing, main_window_open};

#[cfg(target_os = "linux")]
pub use imp::send_ui_command;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn unknown_lock_names_do_not_share_ui_lock() {
        use super::imp;
        assert_eq!(imp::lock_kind(r"Local\Echo.UI"), "ui");
        assert_eq!(imp::lock_kind(r"Local\Echo.UI.Card"), "card");
        assert_eq!(imp::lock_kind(r"Local\Echo.Updater"), "updater");
        let a = imp::lock_kind(r"Local\Echo.UI.test-a");
        let b = imp::lock_kind(r"Local\Echo.UI.test-b");
        assert_ne!(a, "ui");
        assert_ne!(b, "ui");
        assert_ne!(a, b);
        assert_eq!(a, imp::lock_kind(r"Local\Echo.UI.test-a"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn second_acquire_fails_until_dropped() {
        let name = format!(r"Local\Echo.UI.test-{}", std::process::id());
        let first = acquire_named(&name).expect("第一次加锁应成功");
        assert!(acquire_named(&name).is_none(), "持锁期间第二次加锁应失败");
        drop(first);
        assert!(acquire_named(&name).is_some(), "释放后应能重新加锁");
    }
}