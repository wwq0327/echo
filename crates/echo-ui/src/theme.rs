//! 主题：把设置里的强调色 / 浅深色，以及系统的「应用深色模式」「动画效果」同步到 Slint 的 `Theme` 全局。
//!
//! 颜色本身只定义在 `ui/theme.slint`，这里只传「第几个预设」「是不是深色」。

use echo_core::config::{AccentPreset, Appearance, ThemeMode};
use slint::ComponentHandle;

use crate::window;
use crate::{AppWindow, Theme};

/// 系统「应用」是否使用深色模式。读不到时按浅色。
#[cfg(windows)]
pub fn system_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let key = window::wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = window::wide("AppsUseLightTheme");
    let mut value: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: 输出缓冲区为 4 字节 DWORD，大小已告知
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    status == 0 && value == 0
}

/// 系统关闭了「动画效果」（设置 → 辅助功能 → 视觉效果）时返回 true。
#[cfg(windows)]
pub fn system_reduce_motion() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut enabled: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION 写入一个 BOOL
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
    };
    ok != 0 && enabled == 0
}

/// Linux：优先问 XDG Desktop Portal（`org.freedesktop.appearance` 的 `color-scheme`：
/// 1 = 偏好深色，2 = 偏好浅色，0 = 无偏好），没有 portal 时退回 gsettings。
#[cfg(target_os = "linux")]
fn gsettings_get(schema: &str, key: &str) -> Option<String> {
    let out = std::process::Command::new("gsettings")
        .args(["get", schema, key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(target_os = "linux")]
fn portal_color_scheme() -> Option<u32> {
    fn as_u32(v: &zbus::zvariant::Value<'_>) -> Option<u32> {
        use zbus::zvariant::Value;
        match v {
            Value::U32(n) => Some(*n),
            Value::I32(n) => u32::try_from(*n).ok(),
            Value::U8(n) => Some(u32::from(*n)),
            Value::U16(n) => Some(u32::from(*n)),
            Value::Value(inner) => as_u32(inner),
            _ => None,
        }
    }
    let conn = zbus::blocking::Connection::session().ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadOne",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    let body = reply.body();
    let val: zbus::zvariant::OwnedValue = body.deserialize().ok()?;
    as_u32(&val)
}

#[cfg(target_os = "linux")]
pub fn system_prefers_dark() -> bool {
    if let Some(scheme) = portal_color_scheme() {
        match scheme {
            1 => return true,
            2 => return false,
            _ => {}
        }
    }
    gsettings_get("org.gnome.desktop.interface", "color-scheme")
        .is_some_and(|s| s.contains("prefer-dark"))
}

#[cfg(target_os = "linux")]
pub fn system_reduce_motion() -> bool {
    gsettings_get("org.gnome.desktop.interface", "enable-animations")
        .is_some_and(|s| s == "false")
}

pub fn resolve_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => system_prefers_dark(),
    }
}

/// 应用外观设置（启动时、设置页修改时调用）。
pub fn apply(ui: &AppWindow, appearance: &Appearance) {
    let theme = ui.global::<Theme>();
    theme.set_accent_preset(appearance.accent.index() as i32);
    let dark = resolve_dark(appearance.theme);
    theme.set_dark(dark);
    theme.set_system_reduce_motion(system_reduce_motion());
    window::set_dark_frame(dark);
}

/// 设置页里的序号 ↔ 配置值。顺序与 `SettingsData` 的分段控件一致：浅色 / 深色 / 跟随系统。
pub fn theme_mode_index(mode: ThemeMode) -> i32 {
    match mode {
        ThemeMode::Light => 0,
        ThemeMode::Dark => 1,
        ThemeMode::System => 2,
    }
}

pub fn theme_mode_from_index(i: i32) -> ThemeMode {
    match i {
        0 => ThemeMode::Light,
        1 => ThemeMode::Dark,
        _ => ThemeMode::System,
    }
}

pub fn accent_from_index(i: i32) -> AccentPreset {
    usize::try_from(i)
        .ok()
        .and_then(|i| AccentPreset::ALL.get(i).copied())
        .unwrap_or_default()
}

/// 应用在数据可视化色板里的颜色序号，与 Slint 里 `Theme.data-color(app-id)` 的算法一致。
/// 同一个应用在所有图表里颜色相同。
#[allow(dead_code, reason = "图表页面接入后使用")]
pub fn data_color_index(app_id: i64) -> usize {
    app_id.rem_euclid(8) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_roundtrip() {
        for m in ThemeMode::ALL {
            assert_eq!(theme_mode_from_index(theme_mode_index(m)), m);
        }
        for a in AccentPreset::ALL {
            assert_eq!(accent_from_index(a.index() as i32), a);
        }
        assert_eq!(accent_from_index(-1), AccentPreset::default());
        assert_eq!(accent_from_index(99), AccentPreset::default());
    }

    #[test]
    fn data_colors_are_stable() {
        assert_eq!(data_color_index(0), 0);
        assert_eq!(data_color_index(9), 1);
        assert_eq!(data_color_index(-1), 7);
    }

    #[test]
    fn system_queries_do_not_panic() {
        let _ = system_prefers_dark();
        let _ = system_reduce_motion();
    }
}
