//! 后台线程（D-Bus 监听、Tray、通知动作）→ 主循环的事件队列。
//!
//! 主循环用 `poll(2)` 等 Unix socket / evdev fd；其他线程把事件放进 mpsc，并往一对
//! `UnixStream` 的写端写 1 字节把 `poll` 唤醒（纯标准库，不需要 eventfd / libc 额外调用）。

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, OnceLock, mpsc};

use crate::foreground::FocusInfo;

#[derive(Debug, Clone)]
pub enum Event {
    Focus(FocusInfo),
    Lock,
    Unlock,
    Suspend,
    Resume,
    ToastAction { id: u32, key: String },
    TrayCommand(usize),
}

struct Queue {
    tx: mpsc::Sender<Event>,
    wake_tx: Mutex<UnixStream>,
}

static QUEUE: OnceLock<Queue> = OnceLock::new();
static RX: OnceLock<Mutex<mpsc::Receiver<Event>>> = OnceLock::new();
static WAKE_RX: OnceLock<Mutex<UnixStream>> = OnceLock::new();

/// 初始化事件队列，返回主循环要放进 `poll` 的唤醒 fd（读端，非阻塞）。
pub fn init() -> Option<RawFd> {
    let (tx, rx) = mpsc::channel();
    let (wake_tx, wake_rx) = UnixStream::pair().ok()?;
    if let Err(e) = wake_tx.set_nonblocking(true) {
        echo_core::log_warn!("设置事件唤醒管道失败：{e}");
        return None;
    }
    if let Err(e) = wake_rx.set_nonblocking(true) {
        echo_core::log_warn!("设置事件唤醒管道失败：{e}");
        return None;
    }
    let _ = QUEUE.set(Queue {
        tx,
        wake_tx: Mutex::new(wake_tx),
    });
    let _ = RX.set(Mutex::new(rx));
    let fd = wake_rx.as_raw_fd();
    let _ = WAKE_RX.set(Mutex::new(wake_rx));
    Some(fd)
}

/// 任意线程投递事件（初始化之前调用会被忽略）。
pub fn post(ev: Event) {
    let Some(q) = QUEUE.get() else { return };
    if q.tx.send(ev).is_err() {
        return;
    }
    if let Ok(mut w) = q.wake_tx.lock() {
        let _ = w.write(&[1u8]);
    }
}

/// 清空唤醒管道里的字节（`poll` 报告可读后调用）。
pub fn drain_wake() {
    let Some(rx) = WAKE_RX.get() else { return };
    if let Ok(mut rx) = rx.lock() {
        let mut buf = [0u8; 64];
        loop {
            match rx.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
}

/// 取一个待处理事件。
pub fn try_recv() -> Option<Event> {
    RX.get()?.lock().ok()?.try_recv().ok()
}
