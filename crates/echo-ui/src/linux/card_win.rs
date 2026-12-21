//! Linux 仪式卡片小窗：无边框、置顶、不抢焦点。
//!
//! 与 Windows 版的差异（Wayland 合成器的限制）：
//! - 客户端不能指定顶层窗口位置，卡片出现在合成器决定的位置（GNOME 默认居中）；
//! - 不能设置整窗透明度，所以不做淡入淡出，只保留停留时间与点击行为；
//! - 鼠标悬停不暂停计时（卡片会在 8 秒后自动收起）。

use std::cell::Cell;
use std::rc::Rc;

use slint::winit_030::winit::dpi::LogicalSize;
use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;
use slint::winit_030::winit::window::{WindowAttributes, WindowLevel};

/// 卡片的逻辑尺寸（与 `CardWindow` 的 width / height 一致）。
pub const CARD_W: i32 = 360;
pub const CARD_H: i32 = 420;
/// 在创建窗口前调用：返回给 `BackendSelector` 的属性钩子。
pub fn prepare() -> impl Fn(WindowAttributes) -> WindowAttributes + 'static {
    move |attrs| {
        attrs
            .with_title("Echo")
            .with_decorations(false)
            .with_resizable(false)
            .with_active(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_inner_size(LogicalSize::new(CARD_W as f64, CARD_H as f64))
            .with_name("echo-card", "echo-card")
    }
}

thread_local! {
    static HOVER: std::cell::RefCell<Option<Rc<dyn Fn(bool)>>> = const { std::cell::RefCell::new(None) };
    static LAST_RISE: Cell<i32> = const { Cell::new(0) };
}

/// 悬停回调：Linux 下由 Slint 侧（`CardWindow.hovered` 绑定）驱动最可靠；这里保留接口。
pub fn on_hover(f: impl Fn(bool) + 'static) {
    HOVER.with(|h| *h.borrow_mut() = Some(Rc::new(f)));
}

/// 设置边框颜色：无边框窗口下由 Slint 自己画，这里不用做。
pub fn set_border_color(_rgb: (u8, u8, u8)) {}

/// 逐帧动画：Linux 下没有整窗透明度，忽略 `alpha`；`rise` 仅记录不做位移。
pub fn set_frame(_alpha: f64, rise: f64) {
    let px = (rise * 16.0).round() as i32;
    LAST_RISE.with(|r| r.set(px));
}