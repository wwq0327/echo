//! 应用信息：进程可执行文件路径、`.desktop` 里的显示名和图标。
//!
//! - 进程路径：读取 `/proc/<pid>/exe`（Wayland 下 GNOME 扩展只给 pid / app_id，不给路径）；
//! - `.desktop`：扫描 XDG 应用目录（含 flatpak / snap 导出目录），按 app_id / StartupWMClass / Exec
//!   文件名匹配；显示名优先 `Name[zh_CN]`；
//! - 图标：只在 hicolor 等目录里找 PNG（48 → 32 → 64 → 256），SVG 不解析，交给界面用首字母占位。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use echo_core::model::NewApp;

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    icon: Option<String>,
    exec: Option<String>,
    wm_class: Option<String>,
}

#[derive(Debug, Default)]
struct Index {
    by_id: HashMap<String, Entry>,
    by_exec: HashMap<String, Entry>,
    by_wm: HashMap<String, Entry>,
}

/// 可执行文件名（最后一个路径分隔符之后）。
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// `/proc/<pid>/exe` 指向的路径。读不到（进程已退出、无权限、内核线程）返回 `None`。
pub fn process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let mut s = link.to_string_lossy().into_owned();
    if let Some(stripped) = s.strip_suffix(" (deleted)") {
        s = stripped.to_string();
    }
    Some(s)
}

/// `/proc/<pid>/comm`（进程名）。
pub fn process_comm(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 第一次见到应用时登记用的信息（只按路径，不查 desktop）。
pub fn describe(path: &str) -> NewApp {
    describe_focus(path, "", "")
}

/// 带 Wayland app_id / WM_CLASS 的登记信息。
pub fn describe_focus(path: &str, app_id: &str, wm_class: &str) -> NewApp {
    let exe_name = file_name(path).to_string();
    let entry = lookup(app_id, wm_class, &exe_name);
    let display_name = entry
        .map(|e| e.name.trim().to_string())
        .filter(|n| !n.is_empty());
    let icon = entry.and_then(|e| e.icon.as_deref()).and_then(load_icon);
    NewApp {
        exe_path: path.to_string(),
        exe_name,
        display_name,
        icon,
    }
}

fn lookup<'a>(app_id: &str, wm_class: &str, exe_name: &str) -> Option<&'a Entry> {
    let index = index();
    let app_id = app_id.trim().to_ascii_lowercase();
    if !app_id.is_empty() {
        if let Some(e) = index.by_id.get(&app_id) {
            return Some(e);
        }
        if let Some(e) = index.by_id.get(&format!("{app_id}.desktop")) {
            return Some(e);
        }
    }
    let wm = wm_class.trim().to_ascii_lowercase();
    if !wm.is_empty()
        && let Some(e) = index.by_wm.get(&wm).or_else(|| index.by_id.get(&wm))
    {
        return Some(e);
    }
    let exe = exe_name.to_ascii_lowercase();
    index
        .by_exec
        .get(&exe)
        .or_else(|| index.by_wm.get(&exe))
        .or_else(|| index.by_id.get(&exe))
        .or_else(|| index.by_id.get(&format!("{exe}.desktop")))
}

fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(build_index)
}

fn xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local").join("share"));
    }
    let dirs_var = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    if dirs_var.is_empty() {
        dirs.push(PathBuf::from("/usr/local/share"));
        dirs.push(PathBuf::from("/usr/share"));
    } else {
        for d in dirs_var.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(d));
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/share/flatpak/exports/share"));
        dirs.push(home.join(".local/share/flatpak/exports/share"));
    }
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    dirs.push(PathBuf::from("/var/lib/snapd/desktop"));
    // 去重保持顺序
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

fn application_dirs() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for base in xdg_data_dirs() {
        let dir = if base.ends_with("share") || base.ends_with("desktop") {
            base.join("applications")
        } else {
            base.join("applications")
        };
        out.push(dir);
    }
    out
}

fn build_index() -> Index {
    let mut index = Index::default();
    for dir in application_dirs() {
        collect_desktop_files(&dir, 0, &mut |path, file_name| {
            let Ok(text) = std::fs::read_to_string(path) else {
                return;
            };
            let id = file_name.trim_end_matches(".desktop").to_ascii_lowercase();
            let Some(entry) = parse_desktop(&text) else {
                return;
            };
            index.by_id.entry(id).or_insert_with(|| entry.clone());
            if let Some(exec) = &entry.exec {
                index.by_exec.entry(exec.clone()).or_insert_with(|| entry.clone());
            }
            if let Some(wm) = &entry.wm_class {
                index.by_wm.entry(wm.clone()).or_insert_with(|| entry.clone());
            }
        });
    }
    index
}

fn collect_desktop_files(dir: &Path, depth: u32, f: &mut impl FnMut(&Path, &str)) {
    if depth > 2 {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_desktop_files(&path, depth + 1, f);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with(".desktop")
        {
            f(&path, name);
        }
    }
}

/// 解析 `.desktop` 的 `[Desktop Entry]` 段；不是 Application 或已隐藏的返回 `None`。
fn parse_desktop(text: &str) -> Option<Entry> {
    let mut in_entry = false;
    let mut kind = String::new();
    let mut hidden = false;
    let mut name = String::new();
    let mut name_zh = String::new();
    let mut name_zh_cn = String::new();
    let mut icon = None;
    let mut exec = None;
    let mut try_exec = None;
    let mut wm_class = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Type" => kind = value.to_string(),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => hidden |= value.eq_ignore_ascii_case("true"),
            "Name" => name = value.to_string(),
            "Name[zh_CN]" => name_zh_cn = value.to_string(),
            "Name[zh]" => name_zh = value.to_string(),
            "Icon" => icon = Some(value.to_string()).filter(|s| !s.is_empty()),
            "Exec" => exec = Some(value.to_string()),
            "TryExec" => try_exec = Some(value.to_string()),
            "StartupWMClass" => {
                wm_class = Some(value.to_ascii_lowercase()).filter(|s| !s.is_empty())
            }
            _ => {}
        }
    }
    if kind != "Application" || hidden {
        return None;
    }
    let display = if !name_zh_cn.is_empty() {
        name_zh_cn
    } else if !name_zh.is_empty() {
        name_zh
    } else {
        name
    };
    if display.is_empty() {
        return None;
    }
    let exec = exec.as_deref().and_then(exec_basename).or_else(|| {
        try_exec
            .as_deref()
            .map(|t| t.trim().trim_matches('"').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    });
    Some(Entry {
        name: display,
        icon,
        exec,
        wm_class,
    })
}

/// 从 `Exec=` 里取出真正命令的文件名（小写）。
///
/// 处理引号、`env VAR=1 ...` 前缀、`%U` 等字段码；`flatpak run ...` 这类包装命令返回 None
/// （这类应用靠 desktop id / StartupWMClass 匹配）。
fn exec_basename(exec: &str) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else if c == q {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut iter = tokens.into_iter().filter(|t| !t.starts_with('%'));
    let mut cmd = None;
    while let Some(tok) = iter.next() {
        if cmd.is_none() {
            if tok == "env" || tok.ends_with("/env") {
                continue;
            }
            if tok.contains('=') && !tok.starts_with('/') {
                continue;
            }
            cmd = Some(tok);
        }
    }
    let cmd = cmd?;
    let base = file_name(&cmd).to_ascii_lowercase();
    if base.is_empty() || matches!(base.as_str(), "flatpak" | "snap" | "sh" | "bash") {
        return None;
    }
    Some(base)
}

fn icon_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for base in xdg_data_dirs() {
        let share = if base.ends_with("share") || base.ends_with("desktop") {
            base
        } else {
            base.join("share")
        };
        roots.push(share.join("icons"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(&home).join(".icons"));
    }
    roots
}

fn pixmap_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for base in xdg_data_dirs() {
        let share = if base.ends_with("share") || base.ends_with("desktop") {
            base
        } else {
            base.join("share")
        };
        dirs.push(share.join("pixmaps"));
    }
    dirs
}

fn load_icon(icon: &str) -> Option<Vec<u8>> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    let p = Path::new(icon);
    if icon.starts_with('/') {
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
            return std::fs::read(p).ok().filter(|b| !b.is_empty());
        }
        return None;
    }
    let stem = icon
        .strip_suffix(".png")
        .or_else(|| icon.strip_suffix(".svg"))
        .unwrap_or(icon);
    for root in icon_roots() {
        for theme in ["hicolor", "Adwaita", "Yaru"] {
            for size in ["48x48", "32x32", "64x64", "256x256"] {
                let p = root.join(theme).join(size).join("apps").join(format!("{stem}.png"));
                if let Ok(bytes) = std::fs::read(&p)
                    && !bytes.is_empty()
                {
                    return Some(bytes);
                }
            }
        }
    }
    for dir in pixmap_dirs() {
        let p = dir.join(format!("{stem}.png"));
        if let Ok(bytes) = std::fs::read(&p)
            && !bytes.is_empty()
        {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_names_are_reduced_to_the_command() {
        assert_eq!(exec_basename("/usr/bin/firefox %u").as_deref(), Some("firefox"));
        assert_eq!(exec_basename("env BAMF_DESKTOP_FILE_HINT=x /snap/bin/code --unity-launch %F").as_deref(), Some("code"));
        assert_eq!(exec_basename("\"/opt/My App/bin/my app\" %U").as_deref(), Some("my app"));
        assert_eq!(exec_basename("flatpak run org.gnome.Nautilus"), None);
        assert_eq!(exec_basename(""), None);
    }

    #[test]
    fn desktop_entry_prefers_chinese_name_and_drops_hidden() {
        let text = "[Desktop Entry]\nType=Application\nName=Files\nName[zh_CN]=文件\nName[zh]=文件\nIcon=org.gnome.Nautilus\nExec=nautilus --new-window %U\nStartupWMClass=Org.gnome.Nautilus\n";
        let e = parse_desktop(text).unwrap();
        assert_eq!(e.name, "文件");
        assert_eq!(e.exec.as_deref(), Some("nautilus"));
        assert_eq!(e.wm_class.as_deref(), Some("org.gnome.nautilus"));
        assert_eq!(e.icon.as_deref(), Some("org.gnome.Nautilus"));

        let hidden = "[Desktop Entry]\nType=Application\nName=X\nHidden=true\nExec=x\n";
        assert!(parse_desktop(hidden).is_none());
        let link = "[Desktop Entry]\nType=Link\nName=X\n";
        assert!(parse_desktop(link).is_none());
    }

    #[test]
    fn file_name_handles_unix_and_windows_paths() {
        assert_eq!(file_name("/usr/bin/firefox"), "firefox");
        assert_eq!(file_name("/app/org.gnome.Nautilus"), "org.gnome.Nautilus");
        assert_eq!(file_name("C:\\Windows\\notepad.exe"), "notepad.exe");
    }
}
