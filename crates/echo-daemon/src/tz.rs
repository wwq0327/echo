//! 用 Win32 实现 echo-core 的 [`TimeZone`]：`GetDynamicTimeZoneInformation` + `SystemTimeToTzSpecificLocalTimeEx`。
//!
//! 动态时区信息包含历年的夏令时规则，所以任意时刻的偏移都是「当时的」偏移。
//! 系统时区变化（`WM_TIMECHANGE` / `WM_SETTINGCHANGE`）时调用 [`Win32Tz::reload`]。

use echo_core::daytime::{SystemTz, TimeZone};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, FileTimeToSystemTime, GetDynamicTimeZoneInformation,
    SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID,
};

/// 1601-01-01 到 1970-01-01 的秒数。
const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
const TICKS_PER_SEC: i64 = 10_000_000;

pub struct Win32Tz {
    info: DYNAMIC_TIME_ZONE_INFORMATION,
    ok: bool,
}

impl Win32Tz {
    pub fn load() -> Self {
        let mut tz = Win32Tz {
            info: unsafe { std::mem::zeroed() },
            ok: false,
        };
        tz.reload();
        tz
    }

    pub fn reload(&mut self) {
        let r = unsafe { GetDynamicTimeZoneInformation(&mut self.info) };
        self.ok = r != TIME_ZONE_ID_INVALID;
    }

    fn offset_win32(&self, ts: i64) -> Option<i32> {
        let ticks = (ts + EPOCH_DIFF_SECS).checked_mul(TICKS_PER_SEC)?;
        if ticks < 0 {
            return None;
        }
        let ft = to_filetime(ticks as u64);
        unsafe {
            let mut utc: SYSTEMTIME = std::mem::zeroed();
            let mut local: SYSTEMTIME = std::mem::zeroed();
            let mut lft: FILETIME = std::mem::zeroed();
            if FileTimeToSystemTime(&ft, &mut utc) == 0
                || SystemTimeToTzSpecificLocalTimeEx(&self.info, &utc, &mut local) == 0
                || SystemTimeToFileTime(&local, &mut lft) == 0
            {
                return None;
            }
            let diff = from_filetime(lft) as i64 - ticks;
            Some((diff / TICKS_PER_SEC) as i32)
        }
    }
}

impl TimeZone for Win32Tz {
    fn offset_at(&self, ts: i64) -> i32 {
        if self.ok
            && let Some(o) = self.offset_win32(ts)
        {
            return o;
        }
        SystemTz.offset_at(ts)
    }
}

fn to_filetime(v: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: v as u32,
        dwHighDateTime: (v >> 32) as u32,
    }
}

fn from_filetime(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// 平台时区实现（与 Linux 版 `crate::tz::PlatformTz` 对齐）。
pub type PlatformTz = Win32Tz;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_system_tz() {
        let tz = Win32Tz::load();
        // 2020-01-15、2020-07-15、2026-12-12 各取一点，和 `time` 的系统时区实现对比
        for ts in [1_579_046_400_i64, 1_594_771_200, 1_765_500_000] {
            assert_eq!(tz.offset_at(ts), SystemTz.offset_at(ts), "ts={ts}");
        }
    }
}
