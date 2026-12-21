//! 前台窗口追踪（Wayland 主线）：GNOME Shell 扩展 `echo-focus@local` 在 session bus 上导出
//! `org.echo.Focus1`，前台窗口变化时发 `ActiveChanged(app_id, pid, wm_class, fullscreen)` 信号。
//!
//! 扩展只发窗口标识（app_id / pid / wm_class / 是否全屏），**不发窗口标题**。daemon 收到后经
//! `/proc/<pid>/exe` 解析可执行文件，再走与 Windows 一致的统计流程。
//!
//! 没有安装扩展时：日志提示一次，前台统计留空（其余功能照常）。

use std::sync::{Mutex, OnceLock};

/// 当前前台窗口（也是主循环与各线程共享的快照）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusInfo {
    pub app_id: String,
    pub pid: u32,
    pub wm_class: String,
    pub fullscreen: bool,
}

/// 与共享代码里的 HWND 对应的句柄类型。
pub type Handle = FocusInfo;

static CURRENT: OnceLock<Mutex<FocusInfo>> = OnceLock::new();

fn slot() -> &'static Mutex<FocusInfo> {
    CURRENT.get_or_init(|| Mutex::new(FocusInfo::default()))
}

/// 最近一次收到（或主动查询到）的前台窗口。
pub fn current() -> FocusInfo {
    slot().lock().map(|g| g.clone()).unwrap_or_default()
}

/// 当前前台窗口是否全屏（勿扰判断用）。
pub fn current_fullscreen() -> bool {
    slot().lock().map(|g| g.fullscreen).unwrap_or(false)
}

fn publish(info: FocusInfo) {
    if let Ok(mut g) = slot().lock() {
        *g = info.clone();
    }
    crate::queue::post(crate::queue::Event::Focus(info));
}

const SERVICE: &str = "org.echo.Focus1";
const PATH: &str = "/org/echo/Focus1";
const IFACE: &str = "org.echo.Focus1";

/// 启动后台监听线程（幂等，只调用一次）。
pub fn start_watcher() {
    let r = std::thread::Builder::new()
        .name("echo-focus".into())
        .spawn(|| {
            let mut warned = false;
            loop {
                match watch() {
                    Ok(()) => {
                        echo_core::log_warn!("前台追踪扩展的连接断开了，稍后重连");
                    }
                    Err(e) => {
                        if !warned {
                            warned = true;
                            echo_core::log_warn!(
                                "未检测到 GNOME 前台追踪扩展（{e}）；安装并启用 echo-focus@local 后可统计前台应用"
                            );
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        });
    if let Err(e) = r {
        echo_core::log_warn!("启动前台追踪线程失败：{e}");
    }
}

fn watch() -> Result<(), String> {
    use zbus::blocking::{Connection, Proxy};
    let conn = Connection::session().map_err(|e| format!("连接 session bus 失败：{e}"))?;
    let proxy = Proxy::new(&conn, SERVICE, PATH, IFACE).map_err(|e| e.to_string())?;
    let signals = proxy
        .receive_signal("ActiveChanged")
        .map_err(|e| format!("订阅信号失败：{e}"))?;
    // 先查询当前状态；扩展还没启动时每 2 秒重试（同时也在等信号）
    loop {
        match proxy.call::<_, _, (String, u32, String, bool)>("GetActive", &()) {
            Ok((app_id, pid, wm_class, fullscreen)) => {
                publish(FocusInfo {
                    app_id,
                    pid,
                    wm_class,
                    fullscreen,
                });
                break;
            }
            Err(e) => {
                // 等扩展出现；期间如果有信号先到达，信号循环会先处理不到（这里简单轮询）
                std::thread::sleep(std::time::Duration::from_secs(2));
                if !service_has_owner(&conn) {
                    return Err(format!("服务不可用：{e}"));
                }
            }
        }
    }
    for msg in signals {
        let Ok(body) = msg.body().deserialize::<(String, u32, String, bool)>() else {
            continue;
        };
        let (app_id, pid, wm_class, fullscreen) = body;
        publish(FocusInfo {
            app_id,
            pid,
            wm_class,
            fullscreen,
        });
    }
    Ok(())
}

fn service_has_owner(conn: &zbus::blocking::Connection) -> bool {
    let proxy = zbus::blocking::Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    );
    proxy.is_ok_and(|p| {
        p.call::<_, _, bool>("NameHasOwner", &(SERVICE))
            .unwrap_or(true)
    })
}
