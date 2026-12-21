//! 异步子进程启动工具。
//!
//! 只用于「启动后不等待结果」的辅助进程（`xdg-open`、后台检查更新、卡片打开主窗口等）。
//! Unix 上父进程必须 `wait()` 回收已退出的子进程，否则会积累僵尸进程；这里用后台线程
//! 负责回收。Windows 没有僵尸进程问题，直接丢弃 `Child` 即可。

use std::io;
use std::process::Command;

/// 启动一个不需要等待退出码的子进程。
///
/// Unix：子进程退出后由后台线程 `wait()` 回收；Windows：只启动并丢弃进程句柄。
pub fn spawn_detached(cmd: &mut Command) -> io::Result<()> {
    let mut child = cmd.spawn()?;
    #[cfg(unix)]
    {
        std::thread::Builder::new()
            .name("echo-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = child;
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    #[test]
    fn detached_child_is_reaped() {
        let pid_file = std::env::temp_dir().join(format!(
            "echo-reaper-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(format!("echo $$ > '{}'", pid_file.display()));
        spawn_detached(&mut cmd).expect("spawn detached");

        let deadline = Instant::now() + Duration::from_secs(2);
        let pid = loop {
            if let Ok(text) = fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    break pid;
                }
            }
            assert!(Instant::now() < deadline, "子进程未写入 pid");
            std::thread::sleep(Duration::from_millis(10));
        };

        // 子进程是 /bin/sh 自己（写完 pid 就退出）：修复前它会作为僵尸留在 /proc 中
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "子进程 {pid} 未被回收（可能仍是僵尸进程）"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_file(&pid_file);
    }
}