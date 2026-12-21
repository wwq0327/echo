//! WinRT Toast（S4）：`ToastNotificationManager::CreateToastNotifierWithId("Echo.App")` + `XmlDocument`。
//!
//! - AUMID `Echo.App` 由安装包写在开始菜单快捷方式上；daemon 启动时也调用了
//!   `SetCurrentProcessExplicitAppUserModelID`。**没有这个快捷方式时 `Show` 不报错但什么也不显示**，
//!   所以 Toast 只能在安装后验证（见 docs/spikes.md S4）。
//! - 波波插画用 `appLogoOverride`，图片必须是磁盘路径：启动时把嵌入的 PNG 释放到 `%LOCALAPPDATA%\Echo\cache\`。
//! - 点击 Toast 本身和按钮都走**协议激活**（`activationType="protocol"`，`echo://...`），
//!   由 Windows 启动 `Echo.exe "echo://..."`；daemon 不需要 COM 激活器，也不用常驻回调。
//! - 所有错误都吞掉并记日志，Toast 失败绝不影响采集。

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::HSTRING;

pub use crate::toast_common::{ART, AUMID, Action, Toast, art_for, build_xml, extract_art};

#[derive(Default)]
pub struct Toaster {
    notifier: Option<ToastNotifier>,
    art_dir: Option<std::path::PathBuf>,
}

impl Toaster {
    /// 初始化 WinRT（MTA：调用期间不会在主线程里重入消息循环）并释放插画。失败只记日志。
    pub fn init() -> Toaster {
        if let Err(e) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            // 已经以别的模式初始化过（RPC_E_CHANGED_MODE）也能用
            echo_core::log_warn!("RoInitialize：{e}");
        }
        let art_dir = extract_art();
        let notifier =
            match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)) {
                Ok(n) => Some(n),
                Err(e) => {
                    echo_core::log_warn!("创建 ToastNotifier 失败：{e}");
                    None
                }
            };
        Toaster { notifier, art_dir }
    }

    /// 发一条 Toast，成功返回 `true`。
    pub fn show(&self, t: &Toast<'_>) -> bool {
        let Some(notifier) = &self.notifier else {
            return false;
        };
        let image = self
            .art_dir
            .as_ref()
            .map(|d| d.join(format!("{}.png", art_for(t.illustration))))
            .filter(|p| p.exists());
        let xml = build_xml(t, image.as_ref().map(|p| p.to_string_lossy()).as_deref());
        let r = (|| -> windows::core::Result<()> {
            let doc = XmlDocument::new()?;
            doc.LoadXml(&HSTRING::from(xml.as_str()))?;
            let toast = ToastNotification::CreateToastNotification(&doc)?;
            toast.SetTag(&HSTRING::from(t.tag))?;
            toast.SetGroup(&HSTRING::from("echo"))?;
            notifier.Show(&toast)
        })();
        match r {
            Ok(()) => true,
            Err(e) => {
                echo_core::log_warn!("发送 Toast 失败（{}）：{e}", t.tag);
                false
            }
        }
    }
}
