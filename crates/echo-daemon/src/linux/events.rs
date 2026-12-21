//! Linux 侧的前台事件接入：把 GNOME 扩展报告的焦点快照转换成与 Windows `on_foreground` 相同的效果。
//!
//! - 焦点来源：`foreground::current()`（GNOME 扩展 `org.echo.Focus1`）；扩展没装时是空的 FocusInfo，
//!   此时不记录任何应用，其余功能（键鼠、提醒、托盘）不受影响；
//! - 路径解析：`/proc/<pid>/exe`，容器 / 沙箱应用读不到时退化为 `/app/<app_id>`；
//! - `fullscreen` 变化不切换当前应用，只更新 `last_fg` 供全屏豁免判断；
//! - 通知动作（`ToastAction`）和 `echo://` 协议 URI 复用共享的 `handle_request`。

use echo_core::ipc::uri::EchoUri;

use crate::app::Daemon;
use crate::appinfo::{self, file_name};
use crate::foreground::FocusInfo;
use crate::win::{now_unix, sibling_exe};

impl Daemon {
    pub fn sync_foreground(&mut self) {
        let fg = crate::foreground::current();
        self.on_focus(fg);
    }

    /// 每 5 秒 tick 调用：只有在记录中且焦点快照变了才处理。
    pub fn poll_foreground_change(&mut self) {
        if !self.rec.is_recording() {
            return;
        }
        let fg = crate::foreground::current();
        if fg != self.last_fg {
            self.on_focus(fg);
        }
    }

    pub fn apply_focus(&mut self, fg: FocusInfo) {
        self.on_focus(fg);
    }

    fn on_focus(&mut self, fg: FocusInfo) {
        // 不能因为「还是同一个焦点」就早退：暂停/锁屏/挂起/重置数据/重载配置
        // 都会把 Recorder 的 fg_app 清空，恢复后需要在同一个窗口上重新 set_foreground。
        // 重复设置同一应用不会切分区间（Recorder::reconcile 只在 app 变化时结算）。
        self.last_fg = fg.clone();
        self.media_source = None;
        if !self.rec.is_recording() {
            return;
        }
        let now = now_unix();
        if fg.pid == 0 || (fg.app_id.is_empty() && fg.wm_class.is_empty()) {
            self.rec.set_foreground(None, now);
            return;
        }
        let path = match appinfo::process_path(fg.pid) {
            Some(p) => p,
            None => {
                let key = if !fg.app_id.is_empty() {
                    fg.app_id.as_str()
                } else {
                    fg.wm_class.as_str()
                };
                format!("/app/{key}")
            }
        };
        if self.set_app_path_focus(&path, &fg.app_id, &fg.wm_class, now) {
            self.media_source = Some(crate::idle::Source::with_app_id(
                fg.pid,
                file_name(&path),
                &fg.app_id,
            ));
        }
    }

    fn set_app_path_focus(&mut self, path: &str, app_id: &str, wm_class: &str, now: i64) -> bool {
        let name = file_name(path);
        // 桌面壳本身不算「使用某个应用」
        if self.config.record.is_excluded(name)
            || name.eq_ignore_ascii_case("gnome-shell")
            || name.eq_ignore_ascii_case("gnome-shell-real")
        {
            self.rec.set_foreground(None, now);
            return false;
        }
        let key = path.to_lowercase();
        let id = match self.apps.get(&key) {
            Some(&id) => Some(id),
            None => {
                let id = match self.db.find_app(path) {
                    Ok(Some(id)) => Some(id),
                    _ => self
                        .db
                        .ensure_app(&appinfo::describe_focus(path, app_id, wm_class), now)
                        .ok(),
                };
                if let Some(id) = id {
                    self.apps.insert(key, id);
                } else {
                    echo_core::log_warn!("登记应用失败：{}", file_name(path));
                }
                id
            }
        };
        self.rec.set_foreground(id, now);
        id.is_some()
    }

    /// 通知动作回传：返回 `true` 表示 daemon 应退出。
    pub fn handle_toast_action(&mut self, id: u32, key: &str) -> bool {
        if key == "dismiss" {
            return false;
        }
        let uri = if key == "default" {
            self.toaster.take_launch(id)
        } else {
            Some(key.to_string())
        };
        match uri {
            Some(u) => self.handle_uri(&u),
            None => false,
        }
    }

    /// 处理 `echo://` 协议 URI（通知按钮 / 点击通知本体）。
    pub fn handle_uri(&mut self, uri: &str) -> bool {
        let Some(parsed) = EchoUri::parse(uri) else {
            return false;
        };
        match parsed {
            EchoUri::Open { page } => {
                if page.is_empty() {
                    crate::events::open_echo();
                } else if crate::ui_socket::send(&format!("open {page}")).is_err() {
                    // 界面没在运行：直接把 URI 作为参数拉起 echo-ui
                    if let Some(exe) = sibling_exe("Echo.exe").filter(|p| p.exists()) {
                        let _ = crate::security::spawn_ui(&exe, &[uri]);
                    }
                }
                false
            }
            other => match other.to_request() {
                Some(req) => self.handle_request(req).1,
                None => false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_core::config::Config;
    use echo_core::Db;
    use std::path::PathBuf;

    #[test]
    fn same_focus_after_resume_restores_foreground() {
        let mut daemon = Daemon::new(
            FocusInfo::default(),
            Db::open_in_memory().unwrap(),
            Config::default(),
            PathBuf::from("/nonexistent/echo-config.toml"),
        );
        let fg = FocusInfo {
            app_id: "echo-test".into(),
            pid: std::process::id(),
            wm_class: "echo-test".into(),
            fullscreen: false,
        };
        daemon.on_focus(fg.clone());
        assert!(daemon.rec.current_app().is_some());

        let now = now_unix();
        daemon.rec.set_paused(true, now);
        assert!(daemon.rec.current_app().is_none());
        daemon.rec.set_paused(false, now);
        // 恢复时焦点没有变化：仍应重新绑定当前前台应用
        daemon.on_focus(fg);
        assert!(
            daemon.rec.current_app().is_some(),
            "恢复后在同一个窗口上必须继续统计前台应用"
        );
    }
}
