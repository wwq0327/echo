//! daemon 端客户端：`--quit` / `--replace` 与 UI 的普通请求。
//!
//! 协议与 Windows 完全相同（一行一个 JSON），传输层换成 Unix domain socket。
//! 单实例用运行时目录里的 flock 锁文件：进程退出（包括被 kill）时内核自动释放。

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use echo_core::ipc::{self, MAX_LINE_BYTES, Request, Response};

const QUIT_WAIT: Duration = Duration::from_secs(5);

/// 尝试对锁文件加排他锁（非阻塞）。成功返回 `true`。
pub fn try_lock_exclusive(file: &File) -> bool {
    // SAFETY: file 的 fd 有效；flock 只影响这把打开的文件描述符
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

pub fn unlock(file: &File) {
    // SAFETY: 同上
    let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
}

/// `echo-daemon --quit`：让正在运行的实例落盘退出，并等它真正退出（最多 5 秒）。
/// 退出码：0 = 已退出或本来就没在运行，1 = 超时。
pub fn quit_running() -> i32 {
    let path = ipc::lock_path_for_current_user("daemon");
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(f) => f,
        Err(_) => {
            echo_core::log_info!("--quit：没有正在运行的实例");
            return 0;
        }
    };
    if try_lock_exclusive(&file) {
        unlock(&file);
        echo_core::log_info!("--quit：没有正在运行的实例");
        return 0;
    }
    let start = Instant::now();
    match request(&Request::Quit, Duration::from_secs(3)) {
        Ok(resp) => echo_core::log_info!("--quit：daemon 回复 {resp:?}"),
        Err(e) => echo_core::log_warn!("--quit：发送失败：{e}"),
    }
    loop {
        if try_lock_exclusive(&file) {
            unlock(&file);
            echo_core::log_info!("--quit：daemon 已退出");
            return 0;
        }
        if start.elapsed() >= QUIT_WAIT {
            echo_core::log_warn!("--quit：等待 daemon 退出超时");
            return 1;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 发一个请求，等一行响应。
pub fn request(req: &Request, timeout: Duration) -> std::io::Result<Response> {
    request_at(&ipc::pipe_name_for_current_user(), req, timeout)
}

pub fn request_at(endpoint: &str, req: &Request, timeout: Duration) -> std::io::Result<Response> {
    let deadline = Instant::now() + timeout;
    let mut stream = loop {
        match UnixStream::connect(endpoint) {
            Ok(s) => break s,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::WouldBlock
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    };
    let mut line = req.to_line().into_bytes();
    line.push(b'\n');
    stream.set_write_timeout(Some(remaining(deadline)))?;
    stream.write_all(&line)?;
    stream.set_read_timeout(Some(remaining(deadline)))?;
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "daemon 关闭了连接",
                ));
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if buf.len() >= MAX_LINE_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "响应过长",
                    ));
                }
                buf.push(byte[0]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let text = String::from_utf8_lossy(&buf);
    Response::from_line(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn remaining(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn missing_socket_fails_fast() {
        let start = Instant::now();
        let path = std::env::temp_dir().join(format!("echo-no-such-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let r = request_at(&path.to_string_lossy(), &Request::Status, Duration::from_millis(200));
        assert!(r.is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn roundtrip_over_unix_socket() {
        let path = std::env::temp_dir().join(format!("echo-rt-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let p = path.clone();
        let t = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 256];
            let n = s.read(&mut buf).unwrap();
            let req = Request::from_line(&String::from_utf8_lossy(&buf[..n])).unwrap();
            assert_eq!(req, Request::GetLiveDelta);
            let resp = Response::LiveDelta(echo_core::ipc::LiveDelta {
                now: 42,
                ..Default::default()
            })
            .to_line();
            s.write_all(resp.as_bytes()).unwrap();
            s.write_all(b"\n").unwrap();
            drop(p);
        });
        let r = request_at(
            &path.to_string_lossy(),
            &Request::GetLiveDelta,
            Duration::from_secs(2),
        )
        .unwrap();
        t.join().unwrap();
        let _ = std::fs::remove_file(&path);
        match r {
            Response::LiveDelta(d) => assert_eq!(d.now, 42),
            other => panic!("意外的响应：{other:?}"),
        }
    }
}
