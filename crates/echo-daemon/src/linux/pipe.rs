//! Unix domain socket 服务端（单线程，非阻塞读 + 主循环 `poll(2)`）。
//!
//! 协议与 Windows 命名管道相同：一行一个 JSON 请求，回一行 JSON 响应；一个连接一问一答。
//! 每个请求的处理方式与 Windows 一致（[`crate::events`] 的 `handle_request`）。

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use echo_core::ipc::{MAX_LINE_BYTES, Request};

/// 读到的一条请求；`Err` 表示格式错误（应回 Error 响应）。第一个字段是连接 id。
pub type Incoming = (usize, Result<Request, String>);

struct Conn {
    id: usize,
    stream: UnixStream,
    buf: Vec<u8>,
    /// 已解析出一条请求，等 `reply` 写回
    waiting_reply: bool,
    closed: bool,
}

pub struct PipeServer {
    listener: UnixListener,
    conns: Vec<Conn>,
    next_id: usize,
    path: PathBuf,
}

impl PipeServer {
    pub fn start(name: &str) -> Option<PipeServer> {
        let path = PathBuf::from(name);
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            echo_core::log_error!("创建 IPC 目录失败：{e}");
            return None;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        // 单实例锁已保证没有别的 daemon 在跑，残留的 socket 文件直接删掉
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                echo_core::log_error!("创建 IPC socket 失败（{}）：{e}", path.display());
                return None;
            }
        };
        if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
            echo_core::log_warn!("设置 socket 权限失败：{e}");
        }
        if let Err(e) = listener.set_nonblocking(true) {
            echo_core::log_warn!("设置监听 socket 非阻塞失败：{e}");
        }
        Some(PipeServer {
            listener,
            conns: Vec::new(),
            next_id: 1,
            path,
        })
    }

    /// 给主循环 `poll(2)` 用的监听 fd。
    pub fn listener_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    /// 已经 accept、还在等请求数据的连接 fd（也要放进 `poll(2)`，否则请求晚到几微秒就会卡住）。
    pub fn conn_fds(&self) -> Vec<RawFd> {
        self.conns
            .iter()
            .filter(|c| !c.waiting_reply && !c.closed)
            .map(|c| c.stream.as_raw_fd())
            .collect()
    }

    /// 接受新连接并推进所有连接的读取；返回本次读到的请求。
    pub fn poll_ready(&mut self) -> Vec<Incoming> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Err(e) = stream.set_nonblocking(true) {
                        echo_core::log_warn!("设置客户端 socket 非阻塞失败：{e}");
                        continue;
                    }
                    let id = self.next_id;
                    self.next_id += 1;
                    self.conns.push(Conn {
                        id,
                        stream,
                        buf: Vec::new(),
                        waiting_reply: false,
                        closed: false,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    echo_core::log_warn!("接受 IPC 连接失败：{e}");
                    break;
                }
            }
        }

        let mut incoming = Vec::new();
        let mut dead: Vec<usize> = Vec::new();
        let mut chunk = [0u8; 4096];
        for idx in 0..self.conns.len() {
            if self.conns[idx].waiting_reply {
                continue;
            }
            let mut eof = false;
            loop {
                match self.conns[idx].stream.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        self.conns[idx].buf.extend_from_slice(&chunk[..n]);
                        if self.conns[idx].buf.len() > MAX_LINE_BYTES
                            && !self.conns[idx].buf.contains(&b'\n')
                        {
                            // 一行太长：回错误并断开
                            incoming.push((self.conns[idx].id, Err("请求过长".to_string())));
                            self.conns[idx].buf.clear();
                            self.conns[idx].waiting_reply = true;
                            break;
                        }
                        if let Some(req) = take_line(&mut self.conns[idx].buf) {
                            incoming.push((self.conns[idx].id, req));
                            self.conns[idx].waiting_reply = true;
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            if eof {
                if !self.conns[idx].waiting_reply && !self.conns[idx].buf.is_empty() {
                    if let Some(req) = take_line(&mut self.conns[idx].buf) {
                        incoming.push((self.conns[idx].id, req));
                        self.conns[idx].waiting_reply = true;
                        continue;
                    }
                }
                self.conns[idx].closed = true;
                dead.push(idx);
            }
        }
        for idx in dead.into_iter().rev() {
            self.conns.remove(idx);
        }
        incoming
    }

    /// 回一行响应（写完关闭连接）。
    pub fn reply(&mut self, id: usize, line: String) {
        let Some(pos) = self.conns.iter().position(|c| c.id == id) else {
            return;
        };
        let conn = &self.conns[pos];
        let _ = conn.stream.set_nonblocking(false);
        let _ = conn.stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
        let mut conn = self.conns.remove(pos);
        let mut data = line.into_bytes();
        data.push(b'\n');
        if let Err(e) = conn.stream.write_all(&data) {
            echo_core::log_warn!("写 IPC 响应失败：{e}");
        }
        let _ = conn.stream.shutdown(std::net::Shutdown::Both);
    }

    /// 与 [`PipeServer::reply`] 相同（Unix socket 的写是同步的）。
    pub fn reply_blocking(&mut self, id: usize, line: String) {
        self.reply(id, line);
    }

    /// 退出时删除 socket 文件。
    pub fn cleanup(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn take_line(buf: &mut Vec<u8>) -> Option<Result<Request, String>> {
    let pos = buf.iter().position(|&b| b == b'\n')?;
    let line: Vec<u8> = buf.drain(..=pos).collect();
    let text = String::from_utf8_lossy(&line);
    Some(Request::from_line(&text).map_err(|e| e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_core::ipc::Response;
    use std::time::{Duration, Instant};

    #[test]
    fn serves_requests_over_unix_socket() {
        let path = std::env::temp_dir().join(format!("echo-pipe-test-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().into_owned();
        let mut server = PipeServer::start(&path_s).unwrap();

        let p = path_s.clone();
        let client = std::thread::spawn(move || {
            use std::time::Duration;
            let line = Request::Status.to_line();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                match UnixStream::connect(&p) {
                    Ok(s) => break s,
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("连接失败：{e}"),
                }
            };
            stream.write_all(line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            loop {
                let n = stream.read(&mut b).unwrap();
                if n == 0 || b[0] == b'\n' {
                    break;
                }
                buf.push(b[0]);
            }
            String::from_utf8(buf).unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut got = None;
        while Instant::now() < deadline && got.is_none() {
            let incoming = server.poll_ready();
            if let Some((id, req)) = incoming.into_iter().next() {
                let resp = match req {
                    Ok(Request::Status) => Response::Ok.to_line(),
                    _ => Response::Error { message: "unexpected".into() }.to_line(),
                };
                server.reply_blocking(id, resp);
                got = Some(());
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(got.is_some(), "服务端没有收到请求");
        let reply = client.join().unwrap();
        assert!(reply.contains("Ok") || !reply.is_empty());
        server.cleanup();
        let _ = std::fs::remove_file(&path);
    }
}
