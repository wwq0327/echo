//! Linux 时区：直接用 `echo-core` 的 `SystemTz`（chrono-tz 本地时区，`/etc/localtime` 变化后每次查询都会重新读取）。

use echo_core::daytime::{SystemTz, TimeZone};

/// 与 Windows 版 `Win32Tz` 对齐的最小包装：`load` / `reload` / `TimeZone`。
#[derive(Debug, Clone, Default)]
pub struct PlatformTz;

impl PlatformTz {
    pub fn load() -> Self {
        PlatformTz
    }

    /// SystemTz 每次查询都按当前本地时区计算，不需要显式失效。
    pub fn reload(&mut self) {}
}

impl TimeZone for PlatformTz {
    fn offset_at(&self, ts: i64) -> i32 {
        SystemTz.offset_at(ts)
    }
}
