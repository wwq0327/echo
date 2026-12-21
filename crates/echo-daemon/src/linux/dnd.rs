//! 勿扰 / 演示模式判断（定时提醒的调度用）。
//!
//! - `fullscreen`：前台窗口是否全屏（GNOME 扩展的 fullscreen 标志）；
//! - `presentation`：Linux 没有通用的演示模式接口，恒为 false；
//! - `focus_assist`：GNOME 的「请勿打扰」（`org.gnome.desktop.notifications show-banners = false`），
//!   用 `gsettings` 读取；命令不可用或失败按 false 处理。

use echo_core::reminder::DndInput;

pub fn query() -> DndInput {
    DndInput {
        fullscreen: crate::foreground::current_fullscreen(),
        presentation: false,
        focus_assist: notifications_banners_off(),
    }
}

fn notifications_banners_off() -> bool {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.notifications", "show-banners"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            text.trim().eq_ignore_ascii_case("false")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_does_not_panic_without_desktop() {
        let d = query();
        assert!(!d.presentation);
    }
}
