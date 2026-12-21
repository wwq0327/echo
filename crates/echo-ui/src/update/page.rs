//! 设置页里的「自动更新」开关和「检查更新」。网络请求都在后台线程里做。

use std::cell::RefCell;
use std::rc::Rc;

use echo_core::update::{self, Release, UpdateState, Version};
use slint::ComponentHandle;

use crate::app::AppCtx;
use crate::{AppWindow, SettingsData};

const CHECKING: i32 = 1;
const LATEST: i32 = 2;
const AVAILABLE: i32 = 3;
const DOWNLOADING: i32 = 4;
const INSTALLING: i32 = 5;
const FAILED: i32 = 6;

thread_local! {
    /// 最近一次检查到的新版本（只在界面线程访问）
    static FOUND: RefCell<Option<Release>> = const { RefCell::new(None) };
}

fn found() -> Option<Release> {
    FOUND.with(|f| f.borrow().clone())
}

fn set(ui: &AppWindow, phase: i32, text: impl Into<slint::SharedString>) {
    let d = ui.global::<SettingsData>();
    d.set_update_phase(phase);
    d.set_update_text(text.into());
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

pub fn setup(ui: &AppWindow, ctx: &Rc<AppCtx>) {
    let data = ui.global::<SettingsData>();
    {
        let u = &ctx.config().update;
        data.set_auto_update(u.auto_check && u.auto_install);
    }

    let c = ctx.clone();
    data.on_set_auto_update(move |on| {
        c.update_config(|cfg| {
            cfg.update.auto_check = on;
            cfg.update.auto_install = on;
        });
    });

    let weak = ui.as_weak();
    data.on_check_update(move || {
        if let Some(ui) = weak.upgrade() {
            start_check(&ui, false);
        }
    });

    data.on_open_release_page(move || {
        let url = found()
            .map(|r| r.page_url)
            .filter(|u| u.starts_with("https://github.com/"))
            .unwrap_or_else(|| update::RELEASES_PAGE.to_owned());
        crate::window::open_url(&url);
    });

    let weak = ui.as_weak();
    data.on_install_update(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(rel) = found() else { return };
        if !super::is_installed() {
            // 开发构建 / 非安装版：只能去发布页手动下载
            ui.global::<SettingsData>().invoke_open_release_page();
            return;
        }
        install(&ui, rel);
    });

    // 打开界面时：允许自动检查且到了时间（或者上次已经看到新版本），后台悄悄查一次
    let auto = ctx.config().update.auto_check;
    let state = UpdateState::path()
        .map(|p| UpdateState::load(&p))
        .unwrap_or_default();
    let seen_newer = Version::parse(&state.latest).is_some_and(|v| v > Version::current());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    if auto && (seen_newer || state.due(now)) {
        start_check(ui, true);
    }
}

/// `quiet`：启动时的自动检查，失败或已是最新时不显示任何东西。
fn start_check(ui: &AppWindow, quiet: bool) {
    let phase = ui.global::<SettingsData>().get_update_phase();
    if matches!(phase, CHECKING | DOWNLOADING | INSTALLING) {
        return;
    }
    if !quiet {
        set(ui, CHECKING, "正在检查更新…");
    }
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let result = super::check();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match result {
                    Ok(Some(r)) => {
                        set(
                            &ui,
                            AVAILABLE,
                            format!(
                                "Echo {} 已发布（当前 {}），安装包 {}",
                                r.version,
                                env!("CARGO_PKG_VERSION"),
                                mb(r.size)
                            ),
                        );
                        FOUND.with(|f| *f.borrow_mut() = Some(r));
                    }
                    Ok(None) if !quiet => set(&ui, LATEST, "已是最新版本"),
                    Err(e) if !quiet => {
                        echo_core::log_warn!("检查更新失败：{e}");
                        set(&ui, FAILED, "检查更新失败，请检查网络后重试");
                    }
                    _ => {}
                }
            });
        });
}

fn install(ui: &AppWindow, rel: Release) {
    set(ui, DOWNLOADING, format!("正在下载 0 / {}", mb(rel.size)));
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new()
        .name("update-download".into())
        .spawn(move || {
            let mut last_pct = u64::MAX;
            let w = weak.clone();
            let result = super::download(&rel, &mut |got, total| {
                let pct = if total == 0 { 0 } else { got * 100 / total };
                if pct != last_pct {
                    last_pct = pct;
                    let text = format!("正在下载 {} / {}（{pct}%）", mb(got), mb(total));
                    let _ = w.upgrade_in_event_loop(move |ui| set(&ui, DOWNLOADING, text));
                }
            });
            let result = result.and_then(|path| super::launch_installer(&path, true));
            let _ = weak.upgrade_in_event_loop(move |ui| match result {
                Ok(()) => {
                    echo_core::log_info!("开始安装 {}，界面退出", rel.version);
                    set(&ui, INSTALLING, "正在安装，完成后会自动重新打开 Echo");
                    // 给安装程序一点时间启动，然后退出，让它能覆盖 Echo.exe
                    slint::Timer::single_shot(std::time::Duration::from_millis(600), || {
                        let _ = slint::quit_event_loop();
                    });
                }
                Err(e) => {
                    echo_core::log_error!("更新失败：{e}");
                    set(&ui, FAILED, format!("更新失败：{e}"));
                }
            });
        });
}
