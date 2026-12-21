//! 数据目录：Windows 默认 `%LOCALAPPDATA%\Echo`，Linux 默认 `$XDG_DATA_HOME/Echo`（缺省 `~/.local/share/Echo`）；
//! 可用环境变量 `ECHO_DATA_DIR` 覆盖（测试用）。
//!
//! ```text
//! <data_dir>/echo.db
//! <data_dir>/config.toml
//! <data_dir>/logs/
//! ```

use std::io;
use std::path::PathBuf;

/// 覆盖数据目录的环境变量。
pub const DATA_DIR_ENV: &str = "ECHO_DATA_DIR";

pub const DB_FILE: &str = "echo.db";
pub const CONFIG_FILE: &str = "config.toml";
pub const LOGS_DIR: &str = "logs";

/// 数据目录（不保证存在，需要时调用 [`ensure_dirs`]）。
pub fn data_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(windows)]
    {
        match std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            Some(base) => Ok(PathBuf::from(base).join("Echo")),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "环境变量 LOCALAPPDATA 不存在",
            )),
        }
    }
    #[cfg(not(windows))]
    {
        // XDG Base Directory：$XDG_DATA_HOME 缺省为 ~/.local/share
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share"))
            });
        match base {
            Some(base) => Ok(base.join("Echo")),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "环境变量 XDG_DATA_HOME 与 HOME 都不存在",
            )),
        }
    }
}

/// 命名管道、命名 Mutex 等进程间对象名字的后缀。
///
/// 没设 [`DATA_DIR_ENV`] 时是空串；设了就是一套独立的 Echo（测试、演示数据），
/// 后缀按数据目录算，保证它不会连上或拦住正在运行的正式实例，例如 `.1a2b3c4d`。
pub fn instance_suffix() -> String {
    match std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(dir) => suffix_for(&dir.to_string_lossy()),
        None => String::new(),
    }
}

/// 数据目录（大小写不敏感）的 FNV-1a 哈希，取 8 位十六进制。
fn suffix_for(dir: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in dir.trim_end_matches(['\\', '/']).to_lowercase().bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!(".{h:08x}")
}

/// 带上 [`instance_suffix`] 的进程间对象名，例如 `Local\Echo.UI` → `Local\Echo.UI.1a2b3c4d`。
pub fn instance_name(base: &str) -> String {
    format!("{base}{}", instance_suffix())
}

pub fn db_path() -> io::Result<PathBuf> {
    Ok(data_dir()?.join(DB_FILE))
}

pub fn config_path() -> io::Result<PathBuf> {
    Ok(data_dir()?.join(CONFIG_FILE))
}

pub fn logs_dir() -> io::Result<PathBuf> {
    Ok(data_dir()?.join(LOGS_DIR))
}

/// 创建数据目录和 `logs\`，返回数据目录。
pub fn ensure_dirs() -> io::Result<PathBuf> {
    let dir = data_dir()?;
    std::fs::create_dir_all(dir.join(LOGS_DIR))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_is_stable_and_case_insensitive() {
        let a = suffix_for(r"D:\Echo-demo");
        assert_eq!(a.len(), 9);
        assert!(a.starts_with('.'));
        assert_eq!(a, suffix_for(r"d:\echo-demo\"));
        assert_ne!(a, suffix_for(r"D:\Echo-demo2"));
    }
}
