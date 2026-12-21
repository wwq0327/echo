//! 字体（S2）：把 `assets/fonts/` 里的字体编译进 exe，启动时注册到 Slint 共享的 fontique 字体集合。
//!
//! - build.rs 扫描 `assets/fonts/*.ttf|otf|ttc`，为每个文件生成一条 `include_bytes!`（`EMBEDDED_FONTS`）；
//! - 注册接口：`slint::fontique_011::shared_collection().register_fonts(..)`（slint 1.18 的
//!   `unstable-fontique-011` feature，注册后对整个进程的所有渲染器生效）；
//! - **HarmonyOS Sans SC 的 Regular / Medium / Bold 三个字重都在**时用它，否则整套界面回退到
//!   系统的 Microsoft YaHei UI（避免中英文、粗细混用两套字体）。
//!
//! 所以用户只要把官方的 `HarmonyOS_Sans_SC_{Regular,Medium,Bold}.ttf` 放进 `assets/fonts/`，
//! 重新编译即可自动生效，不需要改任何代码。

use std::sync::Arc;

use slint::fontique_011::fontique;

include!(concat!(env!("OUT_DIR"), "/embedded_fonts.rs"));

/// 首选字体家族（字体文件里的 typographic family name）。
pub const PREFERRED_FAMILY: &str = "HarmonyOS Sans SC";
/// 首选字体不完整时的系统字体（默认值 / Windows 的回退）。
#[cfg(windows)]
pub const FALLBACK_FAMILY: &str = "Microsoft YaHei UI";
/// 首选字体不完整时的系统字体（Linux 常见中文字体；实际选择见 [`fallback_family`]）。
#[cfg(target_os = "linux")]
pub const FALLBACK_FAMILY: &str = "Noto Sans CJK SC";
/// 首选字体必须具备的字重。
const REQUIRED_WEIGHTS: [f32; 3] = [400.0, 500.0, 700.0];

/// 注册所有嵌入的字体，返回界面应使用的字体家族名（写入 `Theme.font-family`）。
///
/// 必须在选定 Slint 后端之后调用。
pub fn register() -> &'static str {
    let mut collection = slint::fontique_011::shared_collection();
    let mut weights: Vec<f32> = Vec::new();

    for (file, data) in EMBEDDED_FONTS {
        let blob = fontique::Blob::new(Arc::new(*data));
        let families = collection.register_fonts(blob, None);
        if families.is_empty() {
            echo_core::log_warn!("字体 {file} 无法识别，已忽略");
            continue;
        }
        for (family, infos) in families {
            let name = collection
                .family_name(family)
                .unwrap_or_default()
                .to_string();
            echo_core::log_info!("已注册字体 {file}：{name}（{} 个字形）", infos.len());
            if name.eq_ignore_ascii_case(PREFERRED_FAMILY) {
                weights.extend(infos.iter().map(|i| i.weight().value()));
            }
        }
    }

    drop(collection);
    let family = choose_family(&weights);
    if family != PREFERRED_FAMILY {
        echo_core::log_info!(
            "{PREFERRED_FAMILY} 不完整（需要 Regular / Medium / Bold），界面使用 {family}"
        );
    }
    family
}

#[cfg(windows)]
fn fallback_family() -> &'static str {
    FALLBACK_FAMILY
}

/// Linux：在系统已安装的字体里挑一个中文字体。fontique 的集合里包含系统字体，
/// 常见的 Noto Sans CJK SC（Ubuntu 默认）排在最前。
#[cfg(target_os = "linux")]
fn fallback_family() -> &'static str {
    const CANDIDATES: &[&str] = &[
        "Noto Sans CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "Source Han Sans CN",
        "WenQuanYi Micro Hei",
        "WenQuanYi Zen Hei",
        "AR PL UMing CN",
        "Droid Sans Fallback",
    ];
    let mut collection = slint::fontique_011::shared_collection();
    for &name in CANDIDATES {
        if collection.family_id(name).is_some() {
            return name;
        }
    }
    FALLBACK_FAMILY
}

/// 根据首选家族已注册的字重决定用哪个家族。
fn choose_family(preferred_weights: &[f32]) -> &'static str {
    choose_family_with(preferred_weights, fallback_family())
}

/// 纯函数版本：方便单测（不触碰需要后端的 fontique 集合）。
fn choose_family_with(preferred_weights: &[f32], fallback: &'static str) -> &'static str {
    let complete = REQUIRED_WEIGHTS
        .iter()
        .all(|w| preferred_weights.iter().any(|x| (x - w).abs() < 1.0));
    if complete {
        PREFERRED_FAMILY
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_all_three_weights() {
        let fallback = FALLBACK_FAMILY;
        assert_eq!(choose_family_with(&[], fallback), fallback);
        assert_eq!(choose_family_with(&[400.0], fallback), fallback);
        assert_eq!(choose_family_with(&[400.0, 700.0], fallback), fallback);
        assert_eq!(choose_family_with(&[700.0, 400.0, 500.0], fallback), PREFERRED_FAMILY);
    }

    #[test]
    fn embedded_table_matches_assets() {
        // 至少包含仓库里现有的拉丁版 Regular
        assert!(
            EMBEDDED_FONTS
                .iter()
                .any(|(name, data)| name.ends_with(".ttf") && !data.is_empty())
        );
    }
}
