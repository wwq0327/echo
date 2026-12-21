//! 锁屏 / 睡眠 / 唤醒事件。
//!
//! - 睡眠：system bus 上 `org.freedesktop.login1` Manager 的 `PrepareForSleep(bool)`；
//! - 锁屏：优先用 login1 当前会话的 `Lock` / `Unlock` 信号，同时旁听 session bus 上
//!   `org.gnome.ScreenSaver.ActiveChanged` 作为 GNOME 兜底；两路共用去重状态，不会重复触发；
//! - 任一服务不可用只记一次日志，其余功能照常。

use std::sync::atomic::{AtomicBool, Ordering};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedObjectPath;

use crate::queue::{self, Event};

static LOCKED: AtomicBool = AtomicBool::new(false);

pub fn start() {
    let _ = std::thread::Builder::new()
        .name("echo-sleep".into())
        .spawn(sleep_listener);
    let _ = std::thread::Builder::new()
        .name("echo-screensaver".into())
        .spawn(screensaver_listener);
    let _ = std::thread::Builder::new()
        .name("echo-lock".into())
        .spawn(lock_listener);
}

fn publish_lock(locked: bool) {
    if locked == LOCKED.swap(locked, Ordering::SeqCst) {
        return;
    }
    queue::post(if locked { Event::Lock } else { Event::Unlock });
}

fn sleep_listener() {
    let conn = match Connection::system() {
        Ok(c) => c,
        Err(e) => {
            echo_core::log_info!("system bus 不可用（无法接收睡眠/锁屏事件）：{e}");
            return;
        }
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    ) else {
        return;
    };
    let Ok(signals) = proxy.receive_signal("PrepareForSleep") else {
        return;
    };
    for msg in signals {
        if let Ok(prepare) = msg.body().deserialize::<bool>() {
            queue::post(if prepare {
                Event::Suspend
            } else {
                Event::Resume
            });
        }
    }
}

fn screensaver_listener() {
    let conn = match Connection::session() {
        Ok(c) => c,
        Err(_) => return,
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        "org.gnome.ScreenSaver",
        "/org/gnome/ScreenSaver",
        "org.gnome.ScreenSaver",
    ) else {
        return;
    };
    let Ok(signals) = proxy.receive_signal("ActiveChanged") else {
        return;
    };
    for msg in signals {
        if let Ok(active) = msg.body().deserialize::<bool>() {
            publish_lock(active);
        }
    }
}

fn find_session(conn: &Connection) -> Option<OwnedObjectPath> {
    let manager = Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .ok()?;
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && !id.is_empty()
        && let Ok(reply) = manager.call::<_, _, OwnedObjectPath>("GetSession", &(id.as_str(),))
    {
        return Some(reply);
    }
    if let Ok(reply) = manager.call::<_, _, OwnedObjectPath>("GetSession", &("auto",)) {
        return Some(reply);
    }
    let uid = unsafe { libc::getuid() };
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        manager.call("ListSessions", &()).ok()?;
    let mut fallback = None;
    for (_id, sess_uid, _name, seat, path) in sessions {
        if sess_uid != uid {
            continue;
        }
        if seat == "seat0" {
            return Some(path);
        }
        if fallback.is_none() {
            fallback = Some(path);
        }
    }
    fallback
}

fn lock_listener() {
    let conn = match Connection::system() {
        Ok(c) => c,
        Err(_) => return,
    };
    let Some(session_path) = find_session(&conn) else {
        echo_core::log_info!("未找到 logind 会话（锁屏事件将只依赖 ScreenSaver 兜底）");
        return;
    };
    let Ok(proxy) = Proxy::new(
        &conn,
        "org.freedesktop.login1",
        session_path.as_str(),
        "org.freedesktop.login1.Session",
    ) else {
        return;
    };
    if let Ok(locked) = proxy.get_property::<bool>("LockedHint") {
        LOCKED.store(locked, Ordering::SeqCst);
    }
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    for (signal, locked) in [("Lock", true), ("Unlock", false)] {
        let Ok(signals) = proxy.receive_signal(signal) else {
            continue;
        };
        let tx = tx.clone();
        let _ = std::thread::Builder::new()
            .name(format!("echo-lock-{signal}"))
            .spawn(move || {
                for _ in signals {
                    let _ = tx.send(locked);
                }
            });
    }
    for locked in rx {
        publish_lock(locked);
    }
}
