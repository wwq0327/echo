//! 空闲检测：`GetLastInputInfo`；仅允许前台视频、全屏游戏和演示延长计时。

use std::cell::OnceCell;
use std::sync::OnceLock;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as MediaManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback,
};
use windows::Media::MediaPlaybackType;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows_sys::Win32::System::Power::{
    CallNtPowerInformation, ES_DISPLAY_REQUIRED, SystemExecutionState,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::Shell::{
    QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetShellWindow, GetWindowRect, IsIconic,
};

/// 最后一次输入的 unix 秒（整个会话范围，包括管理员窗口的输入）。
pub fn last_input_ts(now: i64) -> i64 {
    let mut lii = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut lii) } == 0 {
        return now;
    }
    let idle_ms = unsafe { GetTickCount() }.wrapping_sub(lii.dwTime);
    now - (idle_ms / 1000) as i64
}

// 仅取播放状态、媒体类型和应用标识，不请求曲名、网址或窗口标题。
static MEDIA: OnceLock<MediaManager> = OnceLock::new();

pub fn init_media() {
    // 不阻塞窗口线程。旧版系统或无权限时退回键鼠和全屏判断。
    if let Ok(request) = MediaManager::RequestAsync() {
        let _ = request.when(|result| {
            if let Ok(manager) = result {
                let _ = MEDIA.set(manager);
            }
        });
    }
}

pub struct Source {
    pid: u32,
    exe: String,
    id: OnceCell<Option<String>>,
}

impl Source {
    pub fn new(pid: u32, exe: &str) -> Self {
        Self {
            pid,
            exe: exe.to_ascii_lowercase(),
            id: OnceCell::new(),
        }
    }

    fn matches(&self, source: &str) -> bool {
        same_source(
            source,
            &self.exe,
            self.id.get_or_init(|| app_id(self.pid)).as_deref(),
        )
    }
}

fn app_id(pid: u32) -> Option<String> {
    let h =
        crate::win::OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if !h.is_valid() {
        return None;
    }
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    (unsafe { GetApplicationUserModelId(h.0, &mut len, buf.as_mut_ptr()) } == 0)
        .then(|| crate::win::from_wide(&buf))
}

fn same_source(source: &str, exe: &str, id: Option<&str>) -> bool {
    if source.is_empty() {
        return false;
    }
    // 传统桌面程序可能只公开 exe 名或浏览器的注册标识。
    source.eq_ignore_ascii_case(exe)
        || id.is_some_and(|v| v.eq_ignore_ascii_case(source))
        || matches!(
            (exe, source),
            ("chrome.exe", "Chrome") | ("msedge.exe", "MSEdge") | ("firefox.exe", "Firefox")
        )
}

fn fullscreen(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if monitor.is_null()
            || GetMonitorInfoW(monitor, &mut info) == 0
            || GetWindowRect(hwnd, &mut rect) == 0
        {
            return false;
        }
    }
    let m = info.rcMonitor;
    rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
}

pub fn idle_exempt(hwnd: &HWND, foreground: &Source) -> bool {
    let hwnd = *hwnd;
    if hwnd.is_null()
        || unsafe {
            hwnd != GetForegroundWindow() || hwnd == GetShellWindow() || IsIconic(hwnd) != 0
        }
    {
        return false;
    }
    let mut st = 0;
    if unsafe { SHQueryUserNotificationState(&mut st) } == 0
        && matches!(st, QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
        && fullscreen(hwnd)
    {
        return true;
    }
    let Some(sessions) = MEDIA.get().and_then(|m| m.GetSessions().ok()) else {
        return false;
    };
    for session in sessions {
        let Ok(info) = session.GetPlaybackInfo() else {
            continue;
        };
        if info.PlaybackStatus() != Ok(Playback::Playing) {
            continue;
        }
        let Ok(source) = session.SourceAppUserModelId() else {
            continue;
        };
        if !foreground.matches(&source.to_string_lossy()) {
            continue;
        }
        let kind = info
            .PlaybackType()
            .and_then(|v| v.Value())
            .unwrap_or(MediaPlaybackType::Unknown);
        if kind == MediaPlaybackType::Video
            || (kind == MediaPlaybackType::Unknown && display_required())
        {
            return true;
        }
    }
    false
}

fn display_required() -> bool {
    let mut es: u32 = 0;
    let status = unsafe {
        CallNtPowerInformation(
            SystemExecutionState,
            std::ptr::null(),
            0,
            (&mut es as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    status == 0 && es & ES_DISPLAY_REQUIRED != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_media_cannot_exempt_an_unrelated_app() {
        assert!(!same_source("Chrome", "code.exe", None));
        assert!(!same_source("music.exe", "music.exe.bak", None));
        assert!(same_source("Chrome", "chrome.exe", None));
        assert!(same_source("PLAYER.EXE", "player.exe", None));
        assert!(same_source(
            "Package!Player",
            "host.exe",
            Some("Package!Player")
        ));
    }
}
