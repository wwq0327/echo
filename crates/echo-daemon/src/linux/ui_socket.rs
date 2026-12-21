//! 与 `echo-ui` 的 Linux 控制通道（Unix socket，`echo-ui` 侧监听）。
//!
//! 命令是一行文本：
//! - `activate`：把已有主窗口叫到前台；
//! - `open <page>`：打开指定页面；
//! - `close`：退出时让界面收尾并退出事件循环。

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const MAX_REPLY: usize = 256;

pub fn send(cmd: &str) -> std::io::Result<String> {
    let path = echo_core::ipc::ui_socket_for_current_user();
    let mut stream = UnixStream::connect(&path)?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    stream.write_all(cmd.as_bytes())?;
    stream.write_all(b"\n")?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\n') || buf.len() > MAX_REPLY {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// 关闭界面窗口（daemon 退出时调用）。界面没在运行时静默忽略。
pub fn close_ui() {
    match send("close") {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
            ) => {}
        Err(e) => echo_core::log_info!("通知界面关闭失败：{e}"),
    }
}

/// 打开（或唤起）界面到指定页面。
pub fn open_page(page: &str) {
    let _ = send(&format!("open {page}"));
}
