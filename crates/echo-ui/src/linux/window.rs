//! Linux 主窗口：winit 创建的无边框窗口 + Slint 自绘标题栏。
//!
//! - Wayland 下没有服务端标题栏，所以 `with_decorations(false)`，标题栏拖动 / 双击最大化由
//!   `ui/components/nav.slint` 的 TouchArea 触发 [`Chrome`] 回调，这里用 winit 的
//!   `drag_window()` / `drag_resize_window()` 交给合成器完成（XDG toplevel move / resize）。
//! - 窗口四周留 6px 的缩放热区（同样在 `app.slint` 里），调用 `drag_resize_window`。
//! - 最大化状态、窗口是否可见 / 有焦点每 250ms 轮询一次同步给 Slint（Wayland 下这是最稳的办法）。
//! - 窗口图标在 X11 生效；Wayland 的图标由 `.desktop` 文件决定。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::dpi::{LogicalSize, PhysicalSize};
use slint::winit_030::winit::window::{Icon, ResizeDirection, WindowAttributes, WindowLevel};
use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;

use crate::placement::{self, Placement};
use crate::ui_state::WindowState;
use crate::{AppWindow, Chrome};

/// 兼容 Windows 端代码里出现的类型 / 常量（Linux 上不使用 HWND）。
pub type HWND = ();

struct State {
    ui: RefCell<Option<slint::Weak<AppWindow>>>,
    on_setting_change: RefCell<Option<Rc<dyn Fn()>>>,
    /// 非最大化时的逻辑尺寸（保存窗口状态用）
    normal_size: Cell<(i32, i32)>,
    maximized: Cell<bool>,
    active: Cell<bool>,
    visible: Cell<bool>,
    /// 上次窗口是否可见，用于捕捉「隐藏后重新显示」
    was_visible: Cell<bool>,
}

thread_local! {
    static STATE: State = State {
        ui: RefCell::new(None),
        on_setting_change: RefCell::new(None),
        normal_size: Cell::new(placement::DEFAULT_SIZE),
        maximized: Cell::new(false),
        active: Cell::new(true),
        visible: Cell::new(false),
        was_visible: Cell::new(false),
    };
}

/// 兼容 Windows 调用点：Linux 没有窗口句柄，返回占位值。
pub fn hwnd() -> Option<HWND> {
    Some(())
}

/// 主进程同目录下的可执行文件（如 `echo-daemon`）。
pub fn sibling_exe(name: &str) -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(name))
}

/// 主窗口可见且没有最小化（主页自动刷新用）。
pub fn window_visible() -> bool {
    STATE.with(|s| s.visible.get())
}

/// 用系统默认程序打开 URL。
pub fn open_url(url: &str) {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(url);
    if let Err(e) = echo_core::process::spawn_detached(&mut cmd) {
        echo_core::log_warn!("打开链接失败：{e}");
    }
}

/// 用系统文件管理器打开目录。
pub fn open_dir(path: &std::path::Path) {
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(path);
    if let Err(e) = echo_core::process::spawn_detached(&mut cmd) {
        echo_core::log_warn!("打开目录失败：{e}");
    }
}

fn decode_icon() -> Option<Icon> {
    const PNG: &[u8] = include_bytes!("../../../../assets/app-256.png");
    let decoder = png::Decoder::new(std::io::Cursor::new(PNG));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(bytes.len() / 3 * 4);
            for px in bytes.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

/// 在创建 Slint 窗口之前调用：记下初始尺寸。
pub fn prepare(p: Placement) {
    STATE.with(|s| {
        s.normal_size.set((p.width, p.height));
        s.maximized.set(p.maximized);
    });
}

/// 交给 `BackendSelector::with_winit_window_attributes_hook`：只给第一个窗口设置属性。
pub fn attributes_hook(p: Placement) -> impl Fn(WindowAttributes) -> WindowAttributes + 'static {
    let first = Cell::new(true);
    move |attrs| {
        if !first.replace(false) {
            return attrs;
        }
        let mut attrs = attrs
            .with_title("Echo")
            .with_decorations(false)
            .with_resizable(true)
            .with_window_level(WindowLevel::Normal)
            .with_inner_size(LogicalSize::new(p.width as f64, p.height as f64))
            .with_min_inner_size(LogicalSize::new(
                placement::MIN_SIZE.0 as f64,
                placement::MIN_SIZE.1 as f64,
            ))
            .with_name("echo", "echo");
        if p.maximized {
            attrs = attrs.with_maximized(true);
        }
        if let Some(icon) = decode_icon() {
            attrs = attrs.with_window_icon(Some(icon));
        }
        attrs
    }
}

fn with_window<T>(ui: &AppWindow, f: impl FnOnce(&slint::winit_030::winit::window::Window) -> T) -> Option<T> {
    ui.window().with_winit_window(f)
}

/// 切换最大化：先记下当前还原尺寸，再让合成器最大化 / 还原。
pub fn toggle_maximize(ui: &AppWindow) {
    let window = ui.window();
    let max = window.is_maximized();
    if !max {
        let sz = current_logical_size(ui);
        STATE.with(|s| s.normal_size.set(sz));
    }
    window.set_maximized(!max);
    ui.global::<Chrome>().set_maximized(!max);
}

fn current_logical_size(ui: &AppWindow) -> (i32, i32) {
    let Some((pw, ph, sf)) = with_window(ui, |w| {
        let sz = w.inner_size();
        (sz.width, sz.height, w.scale_factor())
    }) else {
        return STATE.with(|s| s.normal_size.get());
    };
    let sf = f64::from(sf).max(1.0);
    (
        ((f64::from(pw) / sf).round() as i32).max(1),
        ((f64::from(ph) / sf).round() as i32).max(1),
    )
}

/// 显示并尽量激活主窗口。
pub fn activate(ui: &AppWindow) {
    let _ = ui.show();
    ui.window().set_minimized(false);
    with_window(ui, |w| {
        w.set_minimized(false);
        w.focus_window();
    });
}

/// 保存窗口状态后退出事件循环（daemon 退出时由 UI socket 的 `close` 触发）。
pub fn close_and_quit(ui: &AppWindow) {
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::CloseRequested);
    let _ = slint::quit_event_loop();
}

fn resize_direction(code: i32) -> Option<ResizeDirection> {
    Some(match code {
        0 => ResizeDirection::North,
        1 => ResizeDirection::South,
        2 => ResizeDirection::East,
        3 => ResizeDirection::West,
        4 => ResizeDirection::NorthEast,
        5 => ResizeDirection::NorthWest,
        6 => ResizeDirection::SouthEast,
        7 => ResizeDirection::SouthWest,
        _ => return None,
    })
}

/// 窗口对象创建后调用：连接标题栏按钮与拖动 / 缩放回调，并启动状态同步定时器。
pub fn attach(ui: &AppWindow, on_setting_change: impl Fn() + 'static) {
    STATE.with(|s| {
        *s.ui.borrow_mut() = Some(ui.as_weak());
        *s.on_setting_change.borrow_mut() = Some(Rc::new(on_setting_change));
    });

    let chrome = ui.global::<Chrome>();
    chrome.set_custom_frame(true);

    {
        let weak = ui.as_weak();
        chrome.on_minimize(move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let weak = ui.as_weak();
        chrome.on_toggle_maximize(move || {
            if let Some(ui) = weak.upgrade() {
                toggle_maximize(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        chrome.on_close(move || {
            if let Some(ui) = weak.upgrade() {
                // 走 Slint 的关闭请求：main.rs 里挂的 on_close_requested 会保存窗口状态并隐藏窗口
                ui.window()
                    .dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        });
    }
    {
        let weak = ui.as_weak();
        chrome.on_start_drag(move || {
            if let Some(ui) = weak.upgrade() {
                with_window(&ui, |w| {
                    let _ = w.drag_window();
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        chrome.on_resize_window(move |code| {
            let Some(dir) = resize_direction(code) else {
                return;
            };
            if let Some(ui) = weak.upgrade() {
                with_window(&ui, |w| {
                    let _ = w.drag_resize_window(dir);
                });
            }
        });
    }

    // 状态同步：最大化 / 焦点 / 可见性 / 还原尺寸
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(250),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let window = ui.window();
            let chrome = ui.global::<Chrome>();

            let Some((max, active, minimized, size, sf)) = with_window(&ui, |w| {
                let sz = w.inner_size();
                (
                    w.is_maximized(),
                    w.has_focus(),
                    w.is_minimized() == Some(true),
                    sz,
                    w.scale_factor(),
                )
            }) else {
                return;
            };

            let visible = window.is_visible() && !minimized;
            let was_visible = STATE.with(|s| s.was_visible.replace(visible));
            STATE.with(|s| {
                s.visible.set(visible);
                if s.maximized.replace(max) != max {
                    chrome.set_maximized(max);
                }
                if s.active.replace(active) != active {
                    chrome.set_active(active);
                }
                if !max && visible {
                    let sf = f64::from(sf).max(1.0);
                    let logical: PhysicalSize<u32> = size;
                    s.normal_size.set((
                        ((f64::from(logical.width) / sf).round() as i32).max(1),
                        ((f64::from(logical.height) / sf).round() as i32).max(1),
                    ));
                }
            });

            // 从隐藏状态重新显示时（托盘 / 协议激活）：同步一次主题（系统深浅色可能已变）
            if visible && !was_visible
                && let Some(f) = STATE.with(|s| s.on_setting_change.borrow().clone())
            {
                f();
            }
        },
    );
    std::mem::forget(timer);
}

/// 当前位置 / 尺寸，用于退出时写 ui-state.toml。
pub fn capture_state() -> Option<WindowState> {
    let weak = STATE.with(|s| s.ui.borrow().clone())?;
    let ui = weak.upgrade()?;
    let (max, dpi) = with_window(&ui, |w| {
        let sf = f64::from(w.scale_factor()).max(1.0);
        (w.is_maximized(), (sf * 96.0).round().clamp(48.0, 960.0) as u32)
    })?;
    let (width, height) = if max {
        STATE.with(|s| s.normal_size.get())
    } else {
        current_logical_size(&ui)
    };
    Some(WindowState {
        x: 0,
        y: 0,
        width: width.clamp(1, placement::DEFAULT_SIZE.0.max(10_000)),
        height: height.clamp(1, 10_000),
        dpi,
        maximized: max,
    })
}

/// 深色主题：Linux 由合成器 / 自绘界面决定，无需额外处理（保留接口）。
pub fn set_dark_frame(_dark: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_directions() {
        assert_eq!(resize_direction(0), Some(ResizeDirection::North));
        assert_eq!(resize_direction(7), Some(ResizeDirection::SouthWest));
        assert_eq!(resize_direction(8), None);
        assert_eq!(resize_direction(-1), None);
    }
}