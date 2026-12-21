//! freedesktop 通知（`org.freedesktop.Notifications`）：替代 WinRT Toast。
//!
//! - 点击通知主体 = `default` 动作；按钮动作的 key 直接就是 `echo://...` URI（稍后提醒 / 打开页面），
//!   由主循环解析后调用与 IPC 相同的处理逻辑；
//! - 同类通知用 tag 记住上一次的 id，通过 `replaces_id` 原地替换；
//! - 图标用释放到缓存目录的波波 PNG 路径；
//! - 通知服务不可用 / 失败只记日志，不影响采集。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use zbus::blocking::{Connection, Proxy};

pub use crate::toast_common::{Action, Toast, art_for, extract_art};

#[derive(Default)]
struct Shared {
    by_tag: HashMap<String, u32>,
    by_id: HashMap<u32, String>,
}

pub struct Toaster {
    conn: Option<Connection>,
    art_dir: Option<PathBuf>,
    state: Arc<Mutex<Shared>>,
}

impl Default for Toaster {
    fn default() -> Self {
        Toaster {
            conn: None,
            art_dir: None,
            state: Arc::new(Mutex::new(Shared::default())),
        }
    }
}

impl Toaster {
    /// 连接 session bus、释放插画并启动动作监听线程。失败只记日志。
    pub fn init() -> Toaster {
        let art_dir = extract_art();
        let conn = match Connection::session() {
            Ok(c) => Some(c),
            Err(e) => {
                echo_core::log_warn!("连接 session bus 失败（通知不可用）：{e}");
                None
            }
        };
        if conn.is_some() {
            spawn_action_listener();
        }
        Toaster {
            conn,
            art_dir,
            state: Arc::new(Mutex::new(Shared::default())),
        }
    }

    /// 发一条通知，成功返回 `true`。
    pub fn show(&self, t: &Toast<'_>) -> bool {
        let Some(conn) = &self.conn else {
            return false;
        };
        let icon = self
            .art_dir
            .as_ref()
            .map(|d| d.join(format!("{}.png", art_for(t.illustration))))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut actions: Vec<String> = Vec::new();
        for a in t.actions.iter().take(5) {
            match a {
                Action::Protocol { label, uri } => {
                    actions.push(uri.clone());
                    actions.push(label.clone());
                }
                Action::Dismiss { label } => {
                    actions.push("dismiss".to_string());
                    actions.push(label.clone());
                }
            }
        }
        let replaces = self
            .state
            .lock()
            .ok()
            .and_then(|s| s.by_tag.get(t.tag).copied())
            .unwrap_or(0);
        let body_text = t.body.trim().to_string();
        let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
        let call = conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Echo",
                replaces,
                icon.as_str(),
                t.title,
                body_text.as_str(),
                actions,
                hints,
                -1i32,
            ),
        );
        match call {
            Ok(reply) => {
                let id = reply.body().deserialize::<u32>().unwrap_or(0);
                if id != 0
                    && let Ok(mut s) = self.state.lock()
                {
                    if let Some(old) = s.by_tag.insert(t.tag.to_string(), id) {
                        s.by_id.remove(&old);
                    }
                    s.by_id.insert(id, t.launch.clone());
                }
                true
            }
            Err(e) => {
                echo_core::log_warn!("发送通知失败（{}）：{e}", t.tag);
                false
            }
        }
    }

    /// 通知被点击（`default` 动作）时取出它的跳转 URI。
    pub fn take_launch(&self, id: u32) -> Option<String> {
        self.state.lock().ok()?.by_id.get(&id).cloned()
    }
}

fn spawn_action_listener() {
    let r = std::thread::Builder::new()
        .name("echo-toast".into())
        .spawn(|| {
            let Ok(conn) = Connection::session() else {
                return;
            };
            let Ok(proxy) = Proxy::new(
                &conn,
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
            ) else {
                return;
            };
            let Ok(signals) = proxy.receive_signal("ActionInvoked") else {
                return;
            };
            for msg in signals {
                let Ok((id, key)) = msg.body().deserialize::<(u32, String)>() else {
                    continue;
                };
                crate::queue::post(crate::queue::Event::ToastAction { id, key });
            }
        });
    if let Err(e) = r {
        echo_core::log_warn!("启动通知监听线程失败：{e}");
    }
}
