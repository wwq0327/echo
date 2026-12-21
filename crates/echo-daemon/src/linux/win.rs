//! Linux 版平台小工具：时间、系统启动时间、同目录可执行文件。

use std::path::PathBuf;

/// 当前 Unix 时间戳（秒）。
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// 系统启动时间（秒）。来自 `/proc/uptime`，读不到时退化为 `now`。
pub fn boot_ts(now: i64) -> i64 {
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);
    now - uptime as i64
}

/// 同目录下的可执行文件。共享代码里沿用了 Windows 的旧文件名，这里映射到 Linux 的二进制名。
pub fn sibling_exe(name: &str) -> Option<PathBuf> {
    let mapped = match name {
        "Echo.exe" => "echo-ui",
        "EchoDaemon.exe" => "echo-daemon",
        other => other,
    };
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(mapped))
}
