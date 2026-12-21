//! 空闲时间与「看视频 / 全屏演示时不要判离开」的豁免判断。
//!
//! - 最后输入时间：Linux 没有 `GetLastInputInfo`，由 evdev 输入线程在每次按键 / 点击 / 移动 / 滚轮时
//!   更新一个全局时间戳（只在记录中更新，与 Windows 的语义一致）；
//! - 全屏：来自 GNOME 扩展的 `fullscreen` 标志；
//! - 媒体播放：MPRIS（`org.mpris.MediaPlayer2.*`）正在 `Playing`，且播放器的 DesktopEntry / Identity
//!   与前台应用匹配时才豁免 —— 保留「后台放歌不能让无关应用免于离开判定」的规则。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::foreground::FocusInfo;

const ESTIMATED_CPI: f64 = 800.0;
const MM_PER_INCH: f64 = 25.4;

static LAST_INPUT: AtomicI64 = AtomicI64::new(0);

/// 记录一次真实输入（由 evdev 模块调用）。
pub fn touch_input(now: i64) {
    LAST_INPUT.store(now, Ordering::Relaxed);
}

/// 最后一次输入的时间戳（不会晚于 `now`）。
pub fn last_input_ts(now: i64) -> i64 {
    let v = LAST_INPUT.load(Ordering::Relaxed);
    if v <= 0 || v > now { now } else { v }
}

/// 鼠标移动的 evdev 计数 → 毫米（按 800 CPI 估算，与 Windows 的估算口径一致）。
pub fn counts_to_mm(counts: f64) -> f64 {
    counts / ESTIMATED_CPI * MM_PER_INCH
}

/// 前台应用（用于和 MPRIS 播放器匹配）。
#[derive(Debug, Clone)]
pub struct Source {
    pub pid: u32,
    pub exe: String,
    pub app_id: String,
}

impl Source {
    pub fn new(pid: u32, exe: &str) -> Self {
        Source {
            pid,
            exe: exe.to_ascii_lowercase(),
            app_id: String::new(),
        }
    }

    pub fn with_app_id(pid: u32, exe: &str, app_id: &str) -> Self {
        Source {
            pid,
            exe: exe.to_ascii_lowercase(),
            app_id: app_id.to_ascii_lowercase(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Player {
    desktop_entry: String,
    identity: String,
    playing: bool,
}

static PLAYERS: OnceLock<Mutex<Vec<Player>>> = OnceLock::new();
static CONN: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();

fn players() -> &'static Mutex<Vec<Player>> {
    PLAYERS.get_or_init(|| Mutex::new(Vec::new()))
}

fn conn() -> Option<&'static zbus::blocking::Connection> {
    CONN.get_or_init(|| match zbus::blocking::Connection::session() {
        Ok(c) => Some(c),
        Err(e) => {
            echo_core::log_warn!("连接 session bus 失败（MPRIS）：{e}");
            None
        }
    })
    .as_ref()
}

/// 初始化：记下启动时刻作为「最后输入」，并立刻刷新一次媒体状态。
pub fn init_media() {
    let now = crate::win::now_unix();
    let _ = LAST_INPUT.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    refresh_media();
}

/// 刷新 MPRIS 播放器状态（主循环每个 tick 调用一次，失败保持上一次的快照）。
pub fn refresh_media() {
    let Some(conn) = conn() else { return };
    let Ok(reply) = conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "ListNames",
        &(),
    ) else {
        return;
    };
    let Ok(names) = reply.body().deserialize::<Vec<String>>() else {
        return;
    };
    let mut next = Vec::new();
    for name in names.iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")) {
        let Ok(root) = zbus::blocking::Proxy::new(
            conn,
            name.as_str(),
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2",
        ) else {
            continue;
        };
        let Ok(player) = zbus::blocking::Proxy::new(
            conn,
            name.as_str(),
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        ) else {
            continue;
        };
        let status = player
            .get_property::<String>("PlaybackStatus")
            .unwrap_or_default();
        if status != "Playing" {
            continue;
        }
        let desktop_entry = root.get_property::<String>("DesktopEntry").unwrap_or_default();
        let identity = root.get_property::<String>("Identity").unwrap_or_default();
        next.push(Player {
            desktop_entry: desktop_entry.to_ascii_lowercase(),
            identity: identity.to_ascii_lowercase(),
            playing: true,
        });
    }
    if let Ok(mut g) = players().lock() {
        *g = next;
    }
}

fn normalize(s: &str) -> String {
    s.trim()
        .trim_end_matches(".desktop")
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn player_matches(p: &Player, source: &Source) -> bool {
    let entry = normalize(&p.desktop_entry);
    let identity = normalize(&p.identity);
    let exe = normalize(&source.exe);
    let app_id = normalize(&source.app_id);
    if exe.is_empty() && app_id.is_empty() {
        return false;
    }
    let matches_name = |candidate: &str| -> bool {
        if candidate.is_empty() {
            return false;
        }
        if !exe.is_empty() {
            if candidate == exe.as_str() || candidate.contains(exe.as_str()) || exe.contains(candidate) {
                return true;
            }
            // 常见的可执行文件名和 desktop id 不一致的情况
            for &alias in browser_aliases(&exe) {
                if candidate == alias || candidate.contains(alias) {
                    return true;
                }
            }
        }
        if !app_id.is_empty() && (candidate == app_id.as_str() || candidate.contains(app_id.as_str())) {
            return true;
        }
        false
    };
    if p.desktop_entry.is_empty() && p.identity.is_empty() {
        return false;
    }
    matches_name(&entry) || matches_name(&identity)
}

fn browser_aliases(exe: &str) -> &'static [&'static str] {
    match exe {
        "chrome" | "googlechrome" | "googlechromestable" => &["googlechrome", "chromium", "chrome"],
        "chromium" | "chromiumbrowser" => &["chromium", "chrome"],
        "firefox" | "firefoxbin" | "firefoxesr" => &["firefox"],
        _ => &[],
    }
}

/// 前台应用是否应当豁免「离开判定」：全屏（视频 / 演示）或它的媒体正在播放。
pub fn idle_exempt(fg: &FocusInfo, source: &Source) -> bool {
    if fg.fullscreen {
        return true;
    }
    players()
        .lock()
        .map(|list| list.iter().any(|p| p.playing && player_matches(p, source)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_media_cannot_exempt_an_unrelated_app() {
        let player = Player {
            desktop_entry: "firefox".into(),
            identity: "mozilla firefox".into(),
            playing: true,
        };
        let unrelated = Source::new(10, "gimp");
        assert!(!player_matches(&player, &unrelated));
        let browser = Source::new(11, "firefox");
        assert!(player_matches(&player, &browser));
    }

    #[test]
    fn browser_alias_and_app_id_match() {
        let chrome = Player {
            desktop_entry: "google-chrome".into(),
            identity: "google chrome".into(),
            playing: true,
        };
        assert!(player_matches(&chrome, &Source::new(1, "chrome")));
        assert!(player_matches(&chrome, &Source::new(1, "chromium")));
        let flatpak = Player {
            desktop_entry: "org.gnome.Decibels".into(),
            identity: "decibels".into(),
            playing: true,
        };
        // exe 在 flatpak 沙箱里可能读不到，靠 app_id 也能匹配
        assert!(player_matches(
            &flatpak,
            &Source::with_app_id(2, "decibels", "org.gnome.Decibels")
        ));
        assert!(!player_matches(&flatpak, &Source::new(3, "nautilus")));
    }

    #[test]
    fn fullscreen_always_exempts() {
        let fg = FocusInfo {
            fullscreen: true,
            ..Default::default()
        };
        assert!(idle_exempt(&fg, &Source::new(1, "mpv")));
        let mut fg2 = fg.clone();
        fg2.fullscreen = false;
        assert!(!idle_exempt(&fg2, &Source::new(1, "no-such-player-xyz")));
    }

    #[test]
    fn last_input_is_clamped_to_now() {
        touch_input(1000);
        assert_eq!(last_input_ts(2000), 1000);
        assert_eq!(last_input_ts(500), 500);
    }

    #[test]
    fn mm_estimate_uses_800_cpi() {
        assert!((counts_to_mm(800.0) - 25.4).abs() < 1e-9);
        assert_eq!(counts_to_mm(0.0), 0.0);
    }
}
