//! 托盘图标与菜单（Linux：StatusNotifierItem + com.canonical.dbusmenu）。
//!
//! - 由桌面壳里的 StatusNotifierWatcher 托管：Ubuntu 自带 AppIndicator 扩展（`ubuntu-appindicators@ubuntu.com`）；
//!   没有 Watcher 时 `add()` 返回 `false` 并记一条提示，其余功能不受影响；
//! - 图标不走主题，直接用 `IconPixmap`（32 px，ARGB32 网络字节序），日夜两套来自 `assets/tray/*.png`；
//! - 菜单由 dbusmenu 随时查询，状态保存在共享内存里：每次 `refresh_tray` 时 daemon 调 `set_menu` 同步；
//! - 点击菜单项 / 左键 Activation 都只往主循环队列投递一个 `TrayCommand`，处理仍走共享的 `Daemon::on_menu`。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

use crate::queue::{self, Event};

const SNI_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const SNI_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";
const WATCHER_SERVICE: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

const ID_PAUSE_MENU: i32 = 100;
const ID_SEP1: i32 = 20;
const ID_SEP2: i32 = 21;

/// 托盘菜单命令（与 Windows 版 `tray.rs` 保持一致，共享的 `Daemon::on_menu` 按这些值分发）。
pub const CMD_OPEN: usize = 1;
pub const CMD_TODAY: usize = 2;
pub const CMD_PAUSE_30: usize = 10;
pub const CMD_PAUSE_60: usize = 11;
pub const CMD_PAUSE_TOMORROW: usize = 12;
pub const CMD_RESUME: usize = 13;
pub const CMD_ELEVATE: usize = 20;
pub const CMD_QUIT: usize = 99;

/// 菜单内容（由 daemon 状态生成）。
pub struct MenuModel {
    pub today: String,
    /// `Some(说明)` 表示暂停中
    pub paused: Option<String>,
    /// 当前是否以管理员身份运行（Linux 恒为 false）
    pub elevated: bool,
}

/// 「3小时12分」「12分」。
pub fn format_duration(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    let (h, m) = (mins / 60, mins % 60);
    if h > 0 {
        format!("{h}小时{m}分")
    } else {
        format!("{m}分")
    }
}

const IMG_DAY: &[u8] = include_bytes!("../../../../assets/tray/tray.png");
const IMG_NIGHT: &[u8] = include_bytes!("../../../../assets/tray/tray-night.png");

#[derive(Clone)]
struct MenuData {
    today: String,
    paused: Option<String>,
}

struct Shared {
    night: bool,
    tip: String,
    menu: MenuData,
    pix_day: Vec<(i32, i32, Vec<u8>)>,
    pix_night: Vec<(i32, i32, Vec<u8>)>,
    revision: AtomicU32,
}

pub struct Tray {
    shared: Arc<Mutex<Shared>>,
    conn: Option<Connection>,
    unique_name: String,
    registered: bool,
    is_night: bool,
    tip: String,
}

/// 解码 PNG 为 SNI 需要的 IconPixmap：`(宽, 高, ARGB32 网络字节序)`。
fn decode_pixmap(png_bytes: &[u8]) -> Vec<(i32, i32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else {
        return Vec::new();
    };
    let Some(buf_size) = reader.output_buffer_size() else {
        return Vec::new();
    };
    let mut buf = vec![0u8; buf_size];
    let Ok(info) = reader.next_frame(&mut buf) else {
        return Vec::new();
    };
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        _ => return Vec::new(),
    };
    let (w, h) = (info.width as usize, info.height as usize);
    let mut argb = Vec::with_capacity(w * h * 4);
    for px in buf[..w * h * channels].chunks_exact(channels) {
        let (r, g, b, a) = match channels {
            4 => (px[0], px[1], px[2], px[3]),
            3 => (px[0], px[1], px[2], 255),
            2 => (px[0], px[0], px[0], px[1]),
            _ => (px[0], px[0], px[0], 255),
        };
        // SNI spec: ARGB32 in network byte order（大端）
        argb.extend_from_slice(&[a, r, g, b]);
    }
    vec![(w as i32, h as i32, argb)]
}

impl Tray {
    pub fn new(_hwnd: crate::foreground::Handle) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            night: false,
            tip: "Echo".into(),
            menu: MenuData {
                today: String::new(),
                paused: None,
            },
            pix_day: decode_pixmap(IMG_DAY),
            pix_night: decode_pixmap(IMG_NIGHT),
            revision: AtomicU32::new(1),
        }));
        Tray {
            shared,
            conn: None,
            unique_name: String::new(),
            registered: false,
            is_night: false,
            tip: "Echo".into(),
        }
    }

    /// 注册 StatusNotifierItem / 菜单对象并向 Watcher 报到。返回是否成功注册到托盘。
    pub fn add(&mut self) -> bool {
        if self.conn.is_none() {
            match Connection::session() {
                Ok(conn) => {
                    {
                        let os = conn.object_server();
                        let _ = os.at(
                            SNI_PATH,
                            Sni {
                                shared: self.shared.clone(),
                            },
                        );
                        let _ = os.at(
                            MENU_PATH,
                            MenuBar {
                                shared: self.shared.clone(),
                            },
                        );
                    }
                    self.unique_name = conn
                        .unique_name()
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    self.conn = Some(conn);
                }
                Err(e) => {
                    echo_core::log_warn!("连接 session bus 失败（托盘不可用）：{e}");
                    return false;
                }
            }
        }
        let Some(conn) = &self.conn else {
            return false;
        };
        if self.register_with_watcher(conn) {
            self.registered = true;
            return true;
        }
        echo_core::log_info!(
            "未找到 StatusNotifierWatcher（托盘图标需要桌面启用 AppIndicator 支持，如 Ubuntu 的 ubuntu-appindicators@ubuntu.com）；稍后会在后台重试注册"
        );
        let conn = conn.clone();
        let unique = self.unique_name.clone();
        let _ = std::thread::Builder::new()
            .name("echo-tray-register".into())
            .spawn(move || {
                for _ in 0..120 {
                    std::thread::sleep(std::time::Duration::from_secs(15));
                    let r = conn.call_method(
                        Some(WATCHER_SERVICE),
                        WATCHER_PATH,
                        Some(WATCHER_SERVICE),
                        "RegisterStatusNotifierItem",
                        &(unique.as_str(),),
                    );
                    if r.is_ok() {
                        echo_core::log_info!("已注册到 StatusNotifierWatcher");
                        break;
                    }
                }
            });
        false
    }

    fn register_with_watcher(&self, conn: &Connection) -> bool {
        if self.unique_name.is_empty() {
            return false;
        }
        conn.call_method(
            Some(WATCHER_SERVICE),
            WATCHER_PATH,
            Some(WATCHER_SERVICE),
            "RegisterStatusNotifierItem",
            &(self.unique_name.as_str(),),
        )
        .is_ok()
    }

    pub fn remove(&mut self) {
        self.registered = false;
        // 连接关闭后 Watcher 会自动移除图标；对象服务器随连接一起销毁。
        self.conn = None;
    }

    pub fn set_night(&mut self, night: bool) {
        if night == self.is_night {
            return;
        }
        self.is_night = night;
        if let Ok(mut s) = self.shared.lock() {
            s.night = night;
        }
        self.emit("NewIcon");
        self.emit("NewToolTip");
    }

    pub fn set_tip(&mut self, tip: &str) {
        if tip == self.tip {
            return;
        }
        self.tip = tip.to_string();
        if let Ok(mut s) = self.shared.lock() {
            s.tip = tip.to_string();
        }
        self.emit("NewToolTip");
    }

    /// 同步菜单内容（今天合计 / 暂停状态），供 dbusmenu 随时查询。
    pub fn set_menu(&mut self, model: &MenuModel) {
        let rev = match self.shared.lock() {
            Ok(mut s) => {
                s.menu.today = model.today.clone();
                s.menu.paused = model.paused.clone();
                s.revision.fetch_add(1, Ordering::Relaxed) + 1
            }
            Err(_) => return,
        };
        if let Some(conn) = &self.conn {
            let _ = conn.emit_signal(
                None::<&str>,
                MENU_PATH,
                MENU_IFACE,
                "LayoutUpdated",
                &(rev, 0i32),
            );
        }
    }

    fn emit(&self, member: &str) {
        if let Some(conn) = &self.conn {
            let _ = conn.emit_signal(None::<&str>, SNI_PATH, SNI_IFACE, member, &());
        }
    }
}

struct Sni {
    shared: Arc<Mutex<Shared>>,
}

impl Sni {
    fn tooltip_tuple(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let (pix, tip) = match self.shared.lock() {
            Ok(s) => (
                if s.night {
                    s.pix_night.clone()
                } else {
                    s.pix_day.clone()
                },
                s.tip.clone(),
            ),
            Err(_) => (Vec::new(), "Echo".into()),
        };
        (String::new(), pix, "Echo".into(), tip)
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Sni {
    #[zbus(property)]
    fn category(&self) -> String {
        "ApplicationStatus".into()
    }

    #[zbus(property)]
    fn id(&self) -> String {
        "echo".into()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        "Echo".into()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "Active".into()
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> String {
        String::new()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let Ok(s) = self.shared.lock() else {
            return Vec::new();
        };
        if s.night {
            s.pix_night.clone()
        } else {
            s.pix_day.clone()
        }
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> zbus::zvariant::OwnedObjectPath {
        zbus::zvariant::OwnedObjectPath::try_from(MENU_PATH)
            .expect("static menu path is a valid object path")
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        self.tooltip_tuple()
    }

    fn activate(&self, _x: i32, _y: i32) {
        queue::post(Event::TrayCommand(CMD_OPEN));
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        queue::post(Event::TrayCommand(CMD_OPEN));
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: String) {}
}

/// dbusmenu 的菜单节点：`(ia{sv}av)`（在 D-Bus 签名里子节点是 variant，不是递归结构）。
#[derive(Clone, Debug, serde::Serialize, zbus::zvariant::Type)]
pub struct LayoutItem {
    id: i32,
    properties: HashMap<String, zbus::zvariant::Value<'static>>,
    children: Vec<zbus::zvariant::Value<'static>>,
}

#[derive(Clone)]
enum PropVal {
    Str(String),
    Bool(bool),
}

impl PropVal {
    fn to_value(&self) -> zbus::zvariant::Value<'static> {
        match self {
            PropVal::Str(s) => zbus::zvariant::Value::from(s.clone()),
            PropVal::Bool(b) => zbus::zvariant::Value::from(*b),
        }
    }
}

#[derive(Clone)]
struct MenuNode {
    id: i32,
    props: Vec<(&'static str, PropVal)>,
    children: Vec<MenuNode>,
}

impl MenuNode {
    fn props_map(&self, names: &[String]) -> HashMap<String, zbus::zvariant::Value<'static>> {
        let mut map = HashMap::new();
        for (k, v) in &self.props {
            if names.is_empty() || names.iter().any(|n| n == k) {
                map.insert((*k).to_string(), v.to_value());
            }
        }
        map
    }

    fn to_value(&self, depth: i32, names: &[String]) -> zbus::zvariant::Value<'static> {
        let props = self.props_map(names);
        let children: Vec<zbus::zvariant::Value<'static>> = if depth == 0 {
            Vec::new()
        } else {
            self.children
                .iter()
                .map(|c| c.to_value(if depth > 0 { depth - 1 } else { -1 }, names))
                .collect()
        };
        zbus::zvariant::Value::Structure(
            zbus::zvariant::StructureBuilder::new()
                .add_field(self.id)
                .add_field(props)
                .add_field(children)
                .build()
                .expect("layout item fields are valid"),
        )
    }

    fn to_layout(&self, depth: i32, names: &[String]) -> LayoutItem {
        let children: Vec<zbus::zvariant::Value<'static>> = if depth == 0 {
            Vec::new()
        } else {
            self.children
                .iter()
                .map(|c| c.to_value(if depth > 0 { depth - 1 } else { -1 }, names))
                .collect()
        };
        LayoutItem {
            id: self.id,
            properties: self.props_map(names),
            children,
        }
    }
}

fn item(id: i32, label: &str, enabled: bool, children: Vec<MenuNode>) -> MenuNode {
    let mut props = vec![
        ("label", PropVal::Str(label.to_string())),
        ("enabled", PropVal::Bool(enabled)),
        ("visible", PropVal::Bool(true)),
        ("type", PropVal::Str("standard".into())),
    ];
    if !children.is_empty() {
        props.push(("children-display", PropVal::Str("submenu".into())));
    }
    MenuNode {
        id,
        props,
        children,
    }
}

fn separator(id: i32) -> MenuNode {
    MenuNode {
        id,
        props: vec![
            ("type", PropVal::Str("separator".into())),
            ("visible", PropVal::Bool(true)),
        ],
        children: Vec::new(),
    }
}

fn build_layout(menu: &MenuData) -> MenuNode {
    let today = if menu.today.is_empty() {
        "今天 —".to_string()
    } else {
        format!("今天 {}", menu.today)
    };
    let mut children = vec![
        item(CMD_OPEN as i32, "打开 Echo", true, Vec::new()),
        item(CMD_TODAY as i32, &today, false, Vec::new()),
        separator(ID_SEP1),
    ];
    match &menu.paused {
        Some(info) => {
            children.push(item(0, info, false, Vec::new()));
            children.push(item(CMD_RESUME as i32, "继续记录", true, Vec::new()));
        }
        None => {
            let sub = vec![
                item(CMD_PAUSE_30 as i32, "30 分钟", true, Vec::new()),
                item(CMD_PAUSE_60 as i32, "1 小时", true, Vec::new()),
                item(CMD_PAUSE_TOMORROW as i32, "直到明天", true, Vec::new()),
            ];
            children.push(item(ID_PAUSE_MENU, "暂停记录", true, sub));
        }
    }
    children.push(separator(ID_SEP2));
    // Linux 下没有 UAC 提权，Windows 的“以管理员身份重启”一项不出现（CMD_ELEVATE 仍保留常量）。
    let _ = CMD_ELEVATE;
    children.push(item(CMD_QUIT as i32, "退出", true, Vec::new()));
    MenuNode {
        id: 0,
        props: Vec::new(),
        children,
    }
}

fn find_node<'a>(root: &'a MenuNode, id: i32) -> Option<&'a MenuNode> {
    if root.id == id {
        return Some(root);
    }
    for c in &root.children {
        if let Some(n) = find_node(c, id) {
            return Some(n);
        }
    }
    None
}

fn all_nodes<'a>(root: &'a MenuNode, out: &mut Vec<&'a MenuNode>) {
    out.push(root);
    for c in &root.children {
        all_nodes(c, out);
    }
}

fn collect_props(
    layout: &MenuNode,
    ids: &[i32],
    names: &[String],
) -> Vec<(i32, HashMap<String, zbus::zvariant::Value<'static>>)> {
    if ids.is_empty() {
        let mut nodes = Vec::new();
        all_nodes(layout, &mut nodes);
        return nodes
            .iter()
            .map(|n| (n.id, n.props_map(names)))
            .collect();
    }
    ids.iter()
        .filter_map(|id| find_node(layout, *id).map(|n| (*id, n.props_map(names))))
        .collect()
}

struct MenuBar {
    shared: Arc<Mutex<Shared>>,
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl MenuBar {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> String {
        "ltr".into()
    }

    #[zbus(property)]
    fn status(&self) -> String {
        "normal".into()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, LayoutItem) {
        let Ok(s) = self.shared.lock() else {
            return (
                0,
                LayoutItem {
                    id: 0,
                    properties: HashMap::new(),
                    children: Vec::new(),
                },
            );
        };
        let rev = s.revision.load(Ordering::Relaxed);
        let root = build_layout(&s.menu);
        let node = find_node(&root, parent_id).unwrap_or(&root);
        (rev, node.to_layout(recursion_depth, &property_names))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, zbus::zvariant::Value<'static>>)> {
        let Ok(s) = self.shared.lock() else {
            return Vec::new();
        };
        let root = build_layout(&s.menu);
        collect_props(&root, &ids, &property_names)
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let s = self
            .shared
            .lock()
            .map_err(|_| zbus::fdo::Error::Failed("menu busy".into()))?;
        let root = build_layout(&s.menu);
        let node = find_node(&root, id)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("no item {id}")))?;
        let map = node.props_map(std::slice::from_ref(&name));
        let value = map
            .into_values()
            .next()
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("no property {name} on {id}")))?;
        value
            .try_to_owned()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    fn event(
        &self,
        id: i32,
        event_id: String,
        _data: OwnedValue,
        _timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        if event_id == "clicked" {
            queue::post(Event::TrayCommand(id.max(0) as usize));
        }
        Ok(())
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in events {
            if event_id == "clicked" {
                queue::post(Event::TrayCommand(id.max(0) as usize));
            }
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        true
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_like_windows() {
        assert_eq!(format_duration(0), "0分");
        assert_eq!(format_duration(59), "0分");
        assert_eq!(format_duration(12 * 60 + 5), "12分");
        assert_eq!(format_duration(3 * 3600 + 12 * 60), "3小时12分");
        assert_eq!(format_duration(-5), "0分");
    }

    #[test]
    fn layout_has_expected_ids_both_states() {
        let running = build_layout(&MenuData {
            today: "3小时12分".into(),
            paused: None,
        });
        assert!(find_node(&running, CMD_OPEN as i32).is_some());
        assert!(find_node(&running, CMD_PAUSE_30 as i32).is_some());
        assert!(find_node(&running, CMD_RESUME as i32).is_none());
        assert!(find_node(&running, CMD_QUIT as i32).is_some());

        let paused = build_layout(&MenuData {
            today: "3小时12分".into(),
            paused: Some("已暂停，15:30 恢复".into()),
        });
        assert!(find_node(&paused, CMD_RESUME as i32).is_some());
        assert!(find_node(&paused, CMD_PAUSE_30 as i32).is_none());
        let label = find_node(&paused, CMD_OPEN as i32).and_then(|n| {
            n.props.iter().find_map(|(k, v)| match (k, v) {
                (&"label", PropVal::Str(s)) => Some(s.clone()),
                _ => None,
            })
        });
        assert_eq!(label.as_deref(), Some("打开 Echo"));
    }

    #[test]
    fn decodes_icon_pixmap_as_argb() {
        let pix = decode_pixmap(IMG_DAY);
        assert_eq!(pix.len(), 1);
        let (w, h, data) = &pix[0];
        assert_eq!((*w, *h), (32, 32));
        assert_eq!(data.len(), 32 * 32 * 4);
    }
}
