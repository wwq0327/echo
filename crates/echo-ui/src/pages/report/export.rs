//! 「保存为图片」：另存为对话框 → 子进程出图 → 「打开所在文件夹」。
//!
//! - Windows：IFileSaveDialog（COM vtable 手写）+ `explorer.exe /select`；
//! - Linux：zenity 文件保存对话框（XDG 桌面环境自带；没有 zenity 时退回到「图片」目录的固定文件名）+ `xdg-open`。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::render::RenderArgs;

/// 子进程出图最多等这么久（一年的长图在慢机器上也只要几秒）
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);

/// 弹出「另存为」对话框，返回用户选的路径（取消时返回 `None`）。
pub fn choose_path(owner: Option<crate::window::HWND>, file_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win::choose_path(owner, file_name)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = owner;
        linux::choose_path(file_name)
    }
}

/// 在子进程里出图，等它结束。超时则结束子进程。
pub fn render(args: &RenderArgs) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前程序：{e}"))?;
    let mut cmd = Command::new(exe);
    cmd.args(args.to_args());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // 「模拟今天」时出图子进程也按同一天算，保证图片和界面一致
    if crate::clock::simulated() {
        cmd.env(crate::clock::ENV, crate::clock::offset().to_string());
    }
    let mut child = cmd.spawn().map_err(|e| format!("启动出图进程失败：{e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("出图进程退出码 {:?}", status.code())),
            Ok(None) if started.elapsed() > RENDER_TIMEOUT => {
                let _ = child.kill();
                return Err("出图超时".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("等待出图进程失败：{e}")),
        }
    }
}

/// 打开文件管理器并定位到文件。
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    win::reveal(path);
    #[cfg(target_os = "linux")]
    linux::reveal(path);
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod win {
    //! windows-sys 没有 COM 接口的方法封装，这里按 vtable 顺序手写需要的几个方法。

    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree,
    };
    use windows_sys::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileSaveDialog,
        SIGDN_FILESYSPATH,
    };
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    use crate::window::wide;

    const IID_IFILESAVEDIALOG: GUID = GUID::from_u128(0x84bccd23_5fde_4cdb_aea4_af64b83d78ab);

    #[repr(C)]
    struct FilterSpec {
        name: PCWSTR,
        spec: PCWSTR,
    }

    type Unknown = *mut *const usize;

    /// 按 vtable 下标取方法指针。
    ///
    /// # Safety
    /// `obj` 必须是有效的 COM 对象，`index` 必须在它的 vtable 范围内，`F` 是对应方法的签名。
    unsafe fn method<F: Copy>(obj: Unknown, index: usize) -> F {
        // SAFETY: 调用方保证 obj 有效、index 在范围内
        unsafe {
            let vtbl = *obj;
            let f = *vtbl.add(index);
            std::mem::transmute_copy(&f)
        }
    }

    /// # Safety
    /// `obj` 是有效的 COM 对象。
    unsafe fn release(obj: Unknown) {
        // SAFETY: IUnknown::Release 在下标 2
        unsafe {
            let f: unsafe extern "system" fn(Unknown) -> u32 = method(obj, 2);
            f(obj);
        }
    }

    fn ok(hr: HRESULT) -> Option<()> {
        (hr >= 0).then_some(())
    }

    pub fn choose_path(owner: Option<HWND>, file_name: &str) -> Option<PathBuf> {
        // SAFETY: 标准的 COM 调用序列；每个接口指针用完都 Release，字符串在调用期间保持存活
        unsafe {
            // winit 已经在界面线程上初始化过 OLE（STA）；这里重复初始化返回 S_FALSE，不影响
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            let mut dlg: Unknown = std::ptr::null_mut();
            ok(CoCreateInstance(
                &FileSaveDialog,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILESAVEDIALOG,
                (&raw mut dlg).cast(),
            ))?;
            let result = run_dialog(dlg, owner, file_name);
            release(dlg);
            result
        }
    }

    /// # Safety
    /// `dlg` 是有效的 IFileSaveDialog。
    unsafe fn run_dialog(dlg: Unknown, owner: Option<HWND>, file_name: &str) -> Option<PathBuf> {
        let (png_name, png_spec, ext, name, title) = (
            wide("PNG 图片"),
            wide("*.png"),
            wide("png"),
            wide(file_name),
            wide("保存报告图片"),
        );
        let filters = [FilterSpec {
            name: png_name.as_ptr(),
            spec: png_spec.as_ptr(),
        }];
        // SAFETY: IFileDialog 的 vtable：4 SetFileTypes、9 SetOptions、10 GetOptions、15 SetFileName、
        // 17 SetTitle、20 GetResult、22 SetDefaultExtension；IModalWindow::Show 在 3
        unsafe {
            let set_types: unsafe extern "system" fn(Unknown, u32, *const FilterSpec) -> HRESULT =
                method(dlg, 4);
            let get_opts: unsafe extern "system" fn(Unknown, *mut u32) -> HRESULT = method(dlg, 10);
            let set_opts: unsafe extern "system" fn(Unknown, u32) -> HRESULT = method(dlg, 9);
            let set_name: unsafe extern "system" fn(Unknown, PCWSTR) -> HRESULT = method(dlg, 15);
            let set_title: unsafe extern "system" fn(Unknown, PCWSTR) -> HRESULT = method(dlg, 17);
            let set_ext: unsafe extern "system" fn(Unknown, PCWSTR) -> HRESULT = method(dlg, 22);
            let show: unsafe extern "system" fn(Unknown, HWND) -> HRESULT = method(dlg, 3);
            let get_result: unsafe extern "system" fn(Unknown, *mut Unknown) -> HRESULT =
                method(dlg, 20);

            set_types(dlg, 1, filters.as_ptr());
            let mut opts = 0u32;
            get_opts(dlg, &mut opts);
            set_opts(
                dlg,
                opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
            );
            set_ext(dlg, ext.as_ptr());
            set_name(dlg, name.as_ptr());
            set_title(dlg, title.as_ptr());
            // 用户取消时返回 HRESULT_FROM_WIN32(ERROR_CANCELLED)
            ok(show(dlg, owner.unwrap_or(std::ptr::null_mut())))?;

            let mut item: Unknown = std::ptr::null_mut();
            ok(get_result(dlg, &mut item))?;
            // IShellItem::GetDisplayName 在 5
            let display: unsafe extern "system" fn(Unknown, i32, *mut PWSTR) -> HRESULT =
                method(item, 5);
            let mut s: PWSTR = std::ptr::null_mut();
            let got = ok(display(item, SIGDN_FILESYSPATH, &mut s));
            release(item);
            got?;
            if s.is_null() {
                return None;
            }
            let len = (0..).take_while(|&i| *s.add(i) != 0).count();
            let path = OsString::from_wide(std::slice::from_raw_parts(s, len));
            CoTaskMemFree(s.cast::<c_void>().cast_const());
            Some(PathBuf::from(path))
        }
    }

    /// 打开资源管理器并选中文件。
    pub fn reveal(path: &Path) {
        let mut arg = OsString::from("/select,\"");
        arg.push(path.as_os_str());
        arg.push("\"");
        if let Err(e) = Command::new("explorer.exe").raw_arg(&arg).spawn() {
            echo_core::log_warn!("打开所在文件夹失败：{e}");
        }
    }
}

// ---------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn default_dir() -> PathBuf {
        // XDG 用户目录：~/图片（中文）或 ~/Pictures
        if let Ok(out) = Command::new("xdg-user-dir").arg("PICTURES").output()
            && out.status.success()
        {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let pics = home.join("Pictures");
        if pics.is_dir() {
            pics
        } else {
            home
        }
    }

    /// 用 zenity 弹「另存为」对话框；没有 zenity / 弹窗失败时回退到图片目录下的固定文件名。
    pub fn choose_path(file_name: &str) -> Option<PathBuf> {
        let dir = default_dir();
        let _ = std::fs::create_dir_all(&dir);
        let suggested = dir.join(file_name);
        let filter = "PNG 图片 | *.png".to_string();
        let output = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                "--title=保存报告图片",
            ])
            .arg(format!("--file-filter={filter}"))
            .arg(format!("--filename={}", suggested.display()))
            .output();
        match output {
            Ok(out) if out.status.success() => {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if path.is_empty() {
                    return None;
                }
                let mut p = PathBuf::from(path);
                if p.extension().is_none() {
                    p.set_extension("png");
                }
                Some(p)
            }
            // 用户取消
            Ok(_) => None,
            Err(e) => {
                echo_core::log_warn!("zenity 不可用（{e}），保存到 {}", suggested.display());
                // 避免覆盖已有文件
                let mut target = suggested.clone();
                let mut n = 1;
                while target.exists() && n < 1000 {
                    let stem = suggested
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "report".into());
                    target = dir.join(format!("{stem} ({n}).png"));
                    n += 1;
                }
                Some(target)
            }
        }
    }

    /// 打开文件所在目录。
    pub fn reveal(path: &Path) {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut cmd = Command::new("xdg-open");
        cmd.arg(dir);
        if let Err(e) = echo_core::process::spawn_detached(&mut cmd) {
            echo_core::log_warn!("打开所在文件夹失败：{e}");
        }
    }
}