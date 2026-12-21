//! Linux 窗口几何：保存 / 恢复上次的逻辑尺寸和最大化状态。
//!
//! Wayland 下客户端不能自由摆放顶层窗口（位置由合成器决定），所以只保存宽高和最大化，
//! `x` / `y` 写 0 占位，保持 `ui-state.toml` 与 Windows 版结构兼容。

use crate::ui_state::WindowState;

/// 默认窗口尺寸（逻辑像素）。
pub const DEFAULT_SIZE: (i32, i32) = (1200, 780);
/// 最小窗口尺寸（逻辑像素），与 `AppWindow` 的 `min-width` / `min-height` 一致。
pub const MIN_SIZE: (i32, i32) = (960, 640);
/// 标题栏高度与标题栏按钮宽度（逻辑像素），与 `Theme.titlebar-height` / 按钮宽度保持一致。
#[allow(dead_code)]
pub const CAPTION_HEIGHT: i32 = 40;
#[allow(dead_code)]
pub const CAPTION_BUTTON_WIDTH: i32 = 46;
/// 保存尺寸的上限，防止坏数据把窗口撑得离谱。
const MAX_SIZE: i32 = 10_000;

/// 启动时要用的尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

/// 决定启动尺寸：优先用上次保存的，超出范围时收敛回合理值。
pub fn plan(saved: Option<WindowState>) -> Placement {
    let Some(s) = saved.filter(WindowState::is_sane) else {
        return Placement {
            width: DEFAULT_SIZE.0,
            height: DEFAULT_SIZE.1,
            maximized: false,
        };
    };
    Placement {
        width: s.width.clamp(MIN_SIZE.0, MAX_SIZE),
        height: s.height.clamp(MIN_SIZE.1, MAX_SIZE),
        maximized: s.maximized,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(width: i32, height: i32, maximized: bool) -> WindowState {
        WindowState {
            x: 0,
            y: 0,
            width,
            height,
            dpi: 96,
            maximized,
        }
    }

    #[test]
    fn defaults_without_saved_state() {
        assert_eq!(
            plan(None),
            Placement {
                width: DEFAULT_SIZE.0,
                height: DEFAULT_SIZE.1,
                maximized: false
            }
        );
        // 不合理的旧数据（Windows 遗留 / 损坏）回到默认
        assert_eq!(plan(Some(ws(10, 10, true))), plan(None));
    }

    #[test]
    fn restores_and_clamps() {
        assert_eq!(
            plan(Some(ws(1400, 900, true))),
            Placement {
                width: 1400,
                height: 900,
                maximized: true
            }
        );
        assert_eq!(
            plan(Some(ws(300, 300, false))),
            Placement {
                width: MIN_SIZE.0,
                height: MIN_SIZE.1,
                maximized: false
            }
        );
        assert_eq!(
            plan(Some(ws(99_999, 99_999, false))),
            Placement {
                width: MAX_SIZE,
                height: MAX_SIZE,
                maximized: false
            }
        );
    }
}