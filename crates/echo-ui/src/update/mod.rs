//! 检查更新与自动更新。
//!
//! - **后台**：daemon 定时启动 `Echo.exe --update-check`（不开窗口）。它按 `update.json` 节流（约一天一次），
//!   发现新版本且允许自动安装、主窗口没打开时，下载安装包 → 校验 SHA-256 → 静默运行安装包后立即退出。
//!   安装包会先让 daemon 退出、覆盖文件，再重新启动 daemon。
//! - **设置页**：手动检查，下载时显示进度，点「立即更新」后带 `/relaunch=1` 运行安装包，界面随即退出，装完自动重新打开。
//!
//! 只有安装版才会自动安装（同目录下有 `unins000.exe`）；开发构建只检查、不安装。

pub mod http;
pub mod page;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use echo_core::config::Config;
use echo_core::update::{self, Release, UpdateState};
use sha2::{Digest, Sha256};

/// 后台检查的命令行开关。
pub const ARG: &str = "--update-check";
/// 安装包体积上限（防止异常响应把磁盘写满）。
const MAX_INSTALLER: u64 = 200 * 1024 * 1024;

/// 是否安装版（Inno Setup 会在安装目录放卸载程序）。Linux 版暂不提供自动安装。
#[cfg(windows)]
pub fn is_installed() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.join("unins000.exe")))
        .is_some_and(|p| p.exists())
}

#[cfg(target_os = "linux")]
pub fn is_installed() -> bool {
    false
}

/// 请求 GitHub，返回比当前版本新的正式版。成功时更新 `update.json` 的检查时间。
pub fn check() -> io::Result<Option<Release>> {
    let json = http::get_text(update::LATEST_API, "application/vnd.github+json", 1 << 20)?;
    let latest = update::parse_latest(&json).map_err(io::Error::other)?;
    if let Ok(path) = UpdateState::path() {
        let mut st = UpdateState::load(&path);
        st.last_check = now_unix();
        st.latest = latest
            .as_ref()
            .map(|r| r.version.to_string())
            .unwrap_or_default();
        let _ = st.save(&path);
    }
    let newer = update::newer_than_current(latest);
    if let Some(r) = &newer
        && !update::is_trusted_download(&r.download_url)
    {
        return Err(io::Error::other("下载地址不可信"));
    }
    Ok(newer)
}

/// 下载安装包到 `%TEMP%\Echo-update\`，校验大小和 SHA-256。`progress(已下载, 总大小)`。
pub fn download(rel: &Release, progress: &mut dyn FnMut(u64, u64)) -> io::Result<PathBuf> {
    if rel.size > MAX_INSTALLER || !update::is_installer_name(&rel.asset_name) {
        return Err(io::Error::other("安装包信息异常"));
    }
    let dir = std::env::temp_dir().join("Echo-update");
    let _ = std::fs::remove_dir_all(&dir); // 清掉上次留下的安装包
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(&rel.asset_name);
    let part = dir.join(format!("{}.part", rel.asset_name));

    let mut file = std::fs::File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let total = rel.size;
    http::get(
        &rel.download_url,
        "application/octet-stream",
        &mut |chunk| {
            written += chunk.len() as u64;
            if written > MAX_INSTALLER {
                return Err(io::Error::other("安装包过大"));
            }
            hasher.update(chunk);
            file.write_all(chunk)
        },
        &mut |got, len| progress(got, if len == 0 { total } else { len }),
    )?;
    file.flush()?;
    drop(file);

    if rel.size != 0 && written != rel.size {
        let _ = std::fs::remove_file(&part);
        return Err(io::Error::other("安装包大小不符"));
    }
    if let Some(expect) = &rel.sha256 {
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if &actual != expect {
            let _ = std::fs::remove_file(&part);
            return Err(io::Error::other("安装包校验失败"));
        }
    }
    std::fs::rename(&part, &target)?;
    Ok(target)
}

/// 运行安装包。`interactive`：显示进度（/SILENT）并在装完后重新打开界面；否则完全静默。
#[cfg(windows)]
pub fn launch_installer(path: &Path, interactive: bool) -> io::Result<()> {
    let mut cmd = Command::new(path);
    cmd.arg(if interactive {
        "/SILENT"
    } else {
        "/VERYSILENT"
    })
    .args(["/SUPPRESSMSGBOXES", "/NORESTART", "/FORCECLOSEAPPLICATIONS"]);
    if interactive {
        cmd.arg("/relaunch=1");
    }
    cmd.spawn().map(drop)
}

/// Linux：安装包是 Windows 的 .exe，暂不支持自动安装。
#[cfg(target_os = "linux")]
pub fn launch_installer(_path: &Path, _interactive: bool) -> io::Result<()> {
    Err(io::Error::other("Linux 版暂不支持自动安装，请从 GitHub Releases 手动更新"))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// 命令行带 [`ARG`] 时执行后台检查并返回退出码。
pub fn run_if_requested() -> Option<i32> {
    if !std::env::args()
        .skip(1)
        .any(|a| a.eq_ignore_ascii_case(ARG))
    {
        return None;
    }
    if let Ok(dir) = echo_core::paths::logs_dir() {
        echo_core::log::init(&dir, "update");
    }
    Some(run_background())
}

fn run_background() -> i32 {
    // 同一时间只跑一个
    let Some(_guard) = crate::single_instance::acquire_named(r"Local\Echo.Updater") else {
        return 0;
    };
    let config = echo_core::paths::config_path()
        .map(|p| Config::load_or_default(&p))
        .unwrap_or_default();
    if !config.update.auto_check {
        return 0;
    }
    let Ok(state_path) = UpdateState::path() else {
        return 1;
    };
    if !UpdateState::load(&state_path).due(now_unix()) {
        return 0;
    }
    let release = match check() {
        Ok(Some(r)) => r,
        Ok(None) => {
            echo_core::log_info!("检查更新：已是最新版本");
            return 0;
        }
        Err(e) => {
            echo_core::log_warn!("检查更新失败：{e}");
            return 1;
        }
    };
    let ver = release.version.to_string();
    echo_core::log_info!("检查更新：发现新版本 {ver}");

    let mut state = UpdateState::load(&state_path);
    if !config.update.auto_install || !is_installed() || state.failed == ver {
        return 0;
    }
    // 用户正开着主窗口时不打扰，等下一次（或在设置页手动更新）
    if crate::single_instance::main_window_open() {
        echo_core::log_info!("主窗口打开中，暂不自动安装");
        return 0;
    }
    let path = match download(&release, &mut |_, _| {}) {
        Ok(p) => p,
        Err(e) => {
            echo_core::log_warn!("下载更新失败：{e}");
            return 1;
        }
    };
    // 先记下：如果这个版本装失败了，不会每天反复尝试
    state.failed = ver.clone();
    let _ = state.save(&state_path);
    match launch_installer(&path, false) {
        Ok(()) => {
            echo_core::log_info!("开始安装 {ver}");
            0
        }
        Err(e) => {
            echo_core::log_error!("启动安装包失败：{e}");
            1
        }
    }
}
