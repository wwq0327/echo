//! 键盘 / 鼠标计数（Linux 主线：直接读 `/dev/input/event*`，不依赖 X11）。
//!
//! - 权限：设备节点通常是 `root:input 0660`，当前用户需要在 `input` 组里（`sudo usermod -aG input $USER`
//!   后重新登录），或由 udev 规则打上 `uaccess` tag。读不了时日志提示一次，daemon 照常运行（只是不计数）；
//! - 设备识别：`EVIOCGBIT` 看按键位图，带字母键的当键盘，带 `REL_X/Y` + `BTN_LEFT` 的当鼠标；
//!   电源键 / 睡眠键没有字母键也没有 `REL_X`，自然被跳过；
//! - 键码换算：evdev 的 `KEY_*` 统一换算成与 Windows 相同的 VK 码再进 `keys.rs` / 数据库，
//!   这样快捷键白名单、键盘热力图、`vk_name` 全部沿用现有实现，数据库在两边口径一致；
//! - 隐私：只计数，不记录按键顺序；滚轮按刻度计；鼠标移动按 800 CPI 估算毫米数（与 Windows 一致）。

use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use echo_core::daytime::TimeZone;

use crate::counts::Button;
use crate::keys::{self, KeyState};
use crate::idle;
use crate::recorder::Recorder;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const SYN_REPORT: u16 = 0;

const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const KEY_A: u16 = 30;
const KEY_Z: u16 = 44;
const KEY_SPACE: u16 = 57;

/// `/dev/input/event*` 的 input_event 结构（64 位 Linux，24 字节）。
#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    sec: i64,
    usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

struct Device {
    file: File,
    path: PathBuf,
    keyboard: bool,
    mouse: bool,
    pending: Vec<u8>,
    dead: bool,
}

pub struct InputTracker {
    keys: KeyState,
    devices: Vec<Device>,
    pending_dx: f64,
    pending_dy: f64,
    perm_warned: bool,
    last_scan: i64,
    /// 上一次 rescan 时是否一个设备都没打开（权限不足的提示用）
    last_open_failed: bool,
}

impl Default for InputTracker {
    fn default() -> Self {
        let mut t = InputTracker {
            keys: KeyState::default(),
            devices: Vec::new(),
            pending_dx: 0.0,
            pending_dy: 0.0,
            perm_warned: false,
            last_scan: 0,
            last_open_failed: false,
        };
        t.rescan(crate::win::now_unix());
        t
    }
}

const EVIOCGBIT_DIR_READ: u64 = 2;

const fn ioc(dir: u64, ty: u8, nr: u8, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | (nr as u64)
}

const fn eviocgbit(ev: u8, len: usize) -> u64 {
    ioc(EVIOCGBIT_DIR_READ, b'E', 0x20 + ev, len)
}

fn bit_set(bits: &[u8], bit: u16) -> bool {
    let idx = bit as usize;
    bits.get(idx / 8).is_some_and(|b| b & (1 << (idx % 8)) != 0)
}

fn ioctl_bits(file: &File, ev: u8, len: usize) -> Option<Vec<u8>> {
    let mut bits = vec![0u8; len];
    // SAFETY: 缓冲区长度与 ioctl 请求里的 size 一致
    let r = unsafe { libc::ioctl(file.as_raw_fd(), eviocgbit(ev, len) as _, bits.as_mut_ptr()) };
    (r >= 0).then_some(bits)
}

fn device_kind(file: &File) -> (bool, bool) {
    let Some(ev_bits) = ioctl_bits(file, 0, 8) else {
        return (false, false);
    };
    if !bit_set(&ev_bits, EV_KEY) {
        return (false, false);
    }
    let Some(key_bits) = ioctl_bits(file, EV_KEY as u8, 96) else {
        return (false, false);
    };
    let keyboard = (bit_set(&key_bits, KEY_A) && bit_set(&key_bits, KEY_Z))
        || (bit_set(&key_bits, KEY_A) && bit_set(&key_bits, KEY_SPACE));
    let mouse = bit_set(&ev_bits, EV_REL)
        && ioctl_bits(file, EV_REL as u8, 8)
            .is_some_and(|rel| bit_set(&rel, REL_X) && bit_set(&rel, REL_Y))
        && bit_set(&key_bits, BTN_LEFT);
    (keyboard, mouse)
}

const O_NOCTTY: i32 = 0o400;
const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2000000;

impl InputTracker {
    /// 重新扫描 `/dev/input/event*`：打开新设备、移除已断开的设备。每 5 秒左右调用一次。
    pub fn rescan(&mut self, now: i64) {
        self.last_scan = now;
        // 移除死掉的设备
        self.devices.retain(|d| !d.dead);
        let Ok(read) = std::fs::read_dir("/dev/input") else {
            self.last_open_failed = true;
            return;
        };
        let mut paths: Vec<PathBuf> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("event"))
            })
            .collect();
        paths.sort();
        let mut opened = self.devices.len();
        let mut denied = 0usize;
        for path in paths {
            if self.devices.iter().any(|d| d.path == path) {
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(O_NONBLOCK | O_CLOEXEC | O_NOCTTY)
                .open(&path);
            let file = match file {
                Ok(f) => f,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        denied += 1;
                    }
                    continue;
                }
            };
            let (keyboard, mouse) = device_kind(&file);
            if !keyboard && !mouse {
                continue;
            }
            echo_core::log_info!(
                "监听输入设备 {}（{}）",
                path.display(),
                match (keyboard, mouse) {
                    (true, true) => "键盘+鼠标",
                    (true, false) => "键盘",
                    _ => "鼠标",
                }
            );
            opened += 1;
            self.devices.push(Device {
                file,
                path,
                keyboard,
                mouse,
                pending: Vec::new(),
                dead: false,
            });
        }
        self.last_open_failed = opened == 0;
        if denied > 0 && opened == 0 && !self.perm_warned {
            self.perm_warned = true;
            echo_core::log_warn!(
                "没有读取 /dev/input/event* 的权限（{denied} 个设备打不开）：请执行 `sudo usermod -aG input $USER` 后重新登录（或配置 udev uaccess 规则）；在此之前无法统计键盘鼠标"
            );
        }
        if opened > 0 {
            self.perm_warned = false;
        }
    }

    /// 当前所有输入设备的 fd（给主循环 `poll` 用）。
    ///
    /// 在构建 `poll(2)` 集合前先剔除已标记 `dead` 的设备，避免已断开的 fd 继续
    /// 以 `POLLHUP/POLLERR` 触发主循环空转；同时保证返回列表的下标与 `devices` 一致。
    pub fn fds(&mut self) -> Vec<RawFd> {
        self.devices.retain(|d| !d.dead);
        self.devices.iter().map(|d| d.file.as_raw_fd()).collect()
    }

    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    pub fn last_scan(&self) -> i64 {
        self.last_scan
    }

    pub fn any_open_failed(&self) -> bool {
        self.last_open_failed
    }

    /// 设备被拔掉 / 出错后尽快触发下一轮重扫。
    pub fn note_device_error(&mut self) {
        self.last_scan = 0;
    }

    /// 清空按键状态（锁屏 / 暂停 / 睡眠时调用）。
    pub fn reset(&mut self) {
        self.keys.clear();
        self.pending_dx = 0.0;
        self.pending_dy = 0.0;
    }

    /// evdev 没有「查询按键是否仍按下」的异步接口：设备移除时我们清空全部按键状态。
    pub fn reconcile_keys(&mut self) {}

    /// 多显示器 / DPI 变化在 Linux 下不需要维护坐标映射。
    pub fn invalidate_monitors(&mut self) {}

    /// 读取第 `idx` 个设备当前可读的事件并计数。设备断开时标记并在下次扫描时移除。
    pub fn read_fd(
        &mut self,
        idx: usize,
        rec: &mut Recorder,
        tz: &dyn TimeZone,
        now: i64,
        idle_secs: i64,
    ) {
        let Some(dev) = self.devices.get(idx) else {
            return;
        };
        let fd = dev.file.as_raw_fd();
        let keyboard = dev.keyboard;
        let mouse = dev.mouse;
        let recording = rec.is_recording();
        let mut buf = [0u8; 24 * 64];
        let mut dead = false;
        loop {
            // SAFETY: buf 可写且长度为 len；fd 来自本结构体持有的 File，在本次调用期间有效
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EAGAIN) => break,
                    Some(libc::EINTR) => continue,
                    _ => {
                        dead = true;
                        break;
                    }
                }
            }
            if n == 0 {
                dead = true;
                break;
            }
            let mut events: Vec<InputEvent> = Vec::new();
            {
                let pending = &mut self.devices[idx].pending;
                pending.extend_from_slice(&buf[..n as usize]);
                let mut offset = 0usize;
                while offset + std::mem::size_of::<InputEvent>() <= pending.len() {
                    let mut raw = [0u8; 24];
                    raw.copy_from_slice(&pending[offset..offset + 24]);
                    offset += 24;
                    // SAFETY: [u8; 24] 与 #[repr(C)] 的 InputEvent 布局一致
                    let ev: InputEvent = unsafe { std::mem::transmute(raw) };
                    events.push(ev);
                }
                if offset > 0 {
                    pending.drain(..offset);
                }
            }
            let mut touched = false;
            for ev in events {
                let active = ev.type_ == EV_KEY || ev.type_ == EV_REL;
                if !recording {
                    continue;
                }
                if active && !touched {
                    touched = true;
                    rec.note_input(now, idle_secs);
                    idle::touch_input(now);
                }
                self.handle_event(keyboard, mouse, ev, rec, tz, now);
            }
            if (n as usize) < buf.len() {
                break;
            }
        }
        if dead {
            if let Some(dev) = self.devices.get_mut(idx) {
                dev.dead = true;
            }
            self.note_device_error();
        }
    }

    fn handle_event(
        &mut self,
        keyboard: bool,
        mouse: bool,
        ev: InputEvent,
        rec: &mut Recorder,
        tz: &dyn TimeZone,
        now: i64,
    ) {
        match ev.type_ {
            EV_SYN => {
                if ev.code == SYN_REPORT && (self.pending_dx != 0.0 || self.pending_dy != 0.0) {
                    let counts = self.pending_dx.hypot(self.pending_dy);
                    self.pending_dx = 0.0;
                    self.pending_dy = 0.0;
                    if counts > 0.0 && counts < 1500.0 {
                        rec.add_mouse_mm(idle::counts_to_mm(counts), now);
                    }
                }
            }
            EV_KEY => {
                match ev.code {
                    BTN_LEFT | BTN_RIGHT | BTN_MIDDLE => {
                        if !mouse {
                            return;
                        }
                        if ev.value == 1 {
                            let b = match ev.code {
                                BTN_LEFT => Button::Left,
                                BTN_RIGHT => Button::Right,
                                _ => Button::Middle,
                            };
                            rec.add_click(b, now);
                        }
                        return;
                    }
                    _ => {}
                }
                if !keyboard && !mouse {
                    return;
                }
                if ev.value == 2 {
                    return; // 长按重复
                }
                let Some(vk) = evdev_to_vk(ev.code) else {
                    return;
                };
                if ev.value == 0 {
                    self.keys.release(vk);
                    return;
                }
                if !self.keys.press(vk) {
                    return;
                }
                let combo = if keys::is_modifier(vk) {
                    None
                } else {
                    keys::match_shortcut(self.keys.modifiers(), vk)
                };
                rec.add_key(vk, combo, now, tz);
            }
            EV_REL => match ev.code {
                REL_WHEEL | REL_HWHEEL => {
                    let ticks = i64::from(ev.value.abs());
                    if ticks > 0 && (mouse || keyboard) {
                        rec.add_scroll(ticks.min(120), now);
                    }
                }
                REL_X => self.pending_dx += f64::from(ev.value),
                REL_Y => self.pending_dy += f64::from(ev.value),
                _ => {}
            },
            _ => {}
        }
    }
}

/// evdev `KEY_*` / `BTN_*` 键码 → Windows VK 码（与 `keys.rs`、`stats::vk_name`、键盘热力图一致）。
pub fn evdev_to_vk(code: u16) -> Option<u8> {
    let vk = match code {
        1 => 0x1B, // ESC
        2..=10 => 0x31 + (code - 2) as u8, // 1..9
        11 => 0x30, // 0
        12 => 0xBD, // -
        13 => 0xBB, // =
        14 => 0x08, // Backspace
        15 => 0x09, // Tab
        16 => 0x51, // Q
        17 => 0x57, // W
        18 => 0x45, // E
        19 => 0x52, // R
        20 => 0x54, // T
        21 => 0x59, // Y
        22 => 0x55, // U
        23 => 0x49, // I
        24 => 0x4F, // O
        25 => 0x50, // P
        26 => 0xDB,
        27 => 0xDD,
        28 => 0x0D, // Enter
        29 => 0xA2, // 左 Ctrl
        30 => 0x41, // A
        31 => 0x53, // S
        32 => 0x44, // D
        33 => 0x46, // F
        34 => 0x47, // G
        35 => 0x48, // H
        36 => 0x4A, // J
        37 => 0x4B, // K
        38 => 0x4C, // L
        39 => 0xBA,
        40 => 0xDE,
        41 => 0xC0,
        42 => 0xA0, // 左 Shift
        43 => 0xDC,
        44 => 0x5A, // Z
        45 => 0x58, // X
        46 => 0x43, // C
        47 => 0x56, // V
        48 => 0x42, // B
        49 => 0x4E, // N
        50 => 0x4D, // M
        51 => 0xBC,
        52 => 0xBE,
        53 => 0xBF,
        54 => 0xA1, // 右 Shift
        55 => 0x6A,
        56 => 0xA4, // 左 Alt
        57 => 0x20, // Space
        58 => 0x14, // CapsLock
        59..=68 => 0x70 + (code - 59) as u8, // F1..F10
        69 => 0x90, // NumLock
        70 => 0x91, // ScrollLock
        71 => 0x67,
        72 => 0x68,
        73 => 0x69,
        74 => 0x6D,
        75 => 0x64,
        76 => 0x65,
        77 => 0x66,
        78 => 0x6B,
        79 => 0x61,
        80 => 0x62,
        81 => 0x63,
        82 => 0x60,
        83 => 0x6E,
        87 => 0x7A, // F11
        88 => 0x7B, // F12
        96 => 0x0D, // 小键盘 Enter
        97 => 0xA3, // 右 Ctrl
        98 => 0x6F,
        99 => 0x2C, // PrintScreen
        100 => 0xA5, // 右 Alt
        102 => 0x24, // Home
        103 => 0x26, // Up
        104 => 0x21, // PageUp
        105 => 0x25, // Left
        106 => 0x27, // Right
        107 => 0x23, // End
        108 => 0x28, // Down
        109 => 0x22, // PageDown
        110 => 0x2D, // Insert
        111 => 0x2E, // Delete
        125 => 0x5B, // 左 Win / Super
        126 => 0x5C, // 右 Win / Super
        127 => 0x5D, // Menu
        183..=194 => 0x7C + (code - 183) as u8, // F13..F24
        _ => return None,
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_letters_digits_and_modifiers_to_vk() {
        assert_eq!(evdev_to_vk(30), Some(0x41)); // A
        assert_eq!(evdev_to_vk(44), Some(0x5A)); // Z
        assert_eq!(evdev_to_vk(46), Some(0x43)); // C
        assert_eq!(evdev_to_vk(2), Some(0x31)); // 1
        assert_eq!(evdev_to_vk(11), Some(0x30)); // 0
        assert_eq!(evdev_to_vk(29), Some(0xA2)); // 左 Ctrl
        assert_eq!(evdev_to_vk(97), Some(0xA3)); // 右 Ctrl
        assert_eq!(evdev_to_vk(42), Some(0xA0)); // 左 Shift
        assert_eq!(evdev_to_vk(54), Some(0xA1)); // 右 Shift
        assert_eq!(evdev_to_vk(56), Some(0xA4)); // 左 Alt
        assert_eq!(evdev_to_vk(100), Some(0xA5)); // 右 Alt
        assert_eq!(evdev_to_vk(125), Some(0x5B)); // 左 Super
        assert_eq!(evdev_to_vk(126), Some(0x5C)); // 右 Super
    }

    #[test]
    fn mapped_keys_participate_in_shortcuts() {
        // Ctrl+C
        let mut state = KeyState::default();
        let ctrl = evdev_to_vk(29).unwrap();
        let c = evdev_to_vk(46).unwrap();
        state.press(ctrl);
        assert_eq!(state.modifiers(), keys::MOD_CTRL);
        let combo = keys::match_shortcut(state.modifiers(), c);
        assert_eq!(combo.map(|i| keys::SHORTCUTS[i].name), Some("Ctrl+C"));

        // Win+.
        let mut state = KeyState::default();
        state.press(evdev_to_vk(125).unwrap());
        let dot = evdev_to_vk(52).unwrap();
        assert_eq!(
            keys::match_shortcut(state.modifiers(), dot).map(|i| keys::SHORTCUTS[i].name),
            Some("Win+.")
        );
    }

    #[test]
    fn maps_navigation_numpad_and_fkeys() {
        assert_eq!(evdev_to_vk(59), Some(0x70)); // F1
        assert_eq!(evdev_to_vk(68), Some(0x79)); // F10
        assert_eq!(evdev_to_vk(87), Some(0x7A)); // F11
        assert_eq!(evdev_to_vk(88), Some(0x7B)); // F12
        assert_eq!(evdev_to_vk(103), Some(0x26)); // Up
        assert_eq!(evdev_to_vk(108), Some(0x28)); // Down
        assert_eq!(evdev_to_vk(111), Some(0x2E)); // Delete
        assert_eq!(evdev_to_vk(82), Some(0x60)); // KP 0
        assert_eq!(evdev_to_vk(83), Some(0x6E)); // KP .
        assert_eq!(evdev_to_vk(96), Some(0x0D)); // KP Enter
        assert_eq!(evdev_to_vk(113), None); // Mute（不计入键码）
    }

    #[test]
    fn event_struct_layout_is_24_bytes() {
        assert_eq!(std::mem::size_of::<InputEvent>(), 24);
    }

    #[test]
    fn fds_prunes_dead_devices_before_poll() {
        let make = |dead| Device {
            file: File::open("/dev/null").unwrap(),
            path: PathBuf::new(),
            keyboard: false,
            mouse: false,
            pending: Vec::new(),
            dead,
        };
        let mut tracker = InputTracker {
            keys: KeyState::default(),
            devices: vec![make(false), make(true), make(false)],
            pending_dx: 0.0,
            pending_dy: 0.0,
            perm_warned: false,
            last_scan: 0,
            last_open_failed: false,
        };
        let fds = tracker.fds();
        assert_eq!(fds.len(), 2, "dead 设备不应进入 poll 集合");
        assert_eq!(tracker.device_count(), 2, "dead 设备应在构建 fd 列表时被移除");
        assert_eq!(
            fds,
            tracker
                .devices
                .iter()
                .map(|d| d.file.as_raw_fd())
                .collect::<Vec<_>>()
        );
    }
}
