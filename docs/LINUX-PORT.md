# Echo Linux 版开发方案

> **实现状态（2026-12-21 更新）**：本方案已落地为可编译、可运行的 Linux 版代码（daemon + UI + GNOME 扩展），并已打包为 `.deb` 安装到本机（见 §12）。
> 实现细节、与原方案的差异、构建测试与实机验证结果见文末 **§11 实现结果与使用说明**。

> 2026-12-21 · 基线 `wwq0327/echo` main @ `69aa04b`（v0.2.1，34 个提交）
> 目标机：**本机 walt-ubuntu**（Ubuntu 26.04.1 LTS "resolute"，内核 7.0.0-48-generic，x86_64，20 核，技嘉 B760M AORUS ELITE）
> 桌面：**GNOME Shell 50.1 + GDM3（`ubuntu-session`）**，活动会话 `Type=wayland`；`/usr/share/xsessions` 为空（**没有 Xorg 会话可选**），Xwayland 在跑
> 相关文档：[ARCHITECTURE.md](ARCHITECTURE.md) · [PRODUCT.md](PRODUCT.md) · [TESTING.md](TESTING.md)

## 0. 结论先行

1. **可行，而且比看起来容易。** echo-core（10,356 行，40 个文件）是纯 Rust 逻辑，在 Linux 上**实测 `cargo test -p echo-core` 113 个单测全部通过**；echo-ui 的 364 个依赖编译单元（slint 1.18.1、winit 0.30.13、femtovg / 软件渲染器、fontique）在 Linux 上**实测全部能编译通过**，只在 echo-ui 自己的 5 个文件上因 `std::os::windows` / `winit::platform::windows` 报 11 个名称解析错误（还没走到类型检查）。界面 9,741 行 `.slint` 和绝大部分页面逻辑不需要动。
2. **真正要重写的是两块「平台胶水」**：
   - `echo-daemon`：Win32 消息循环、Raw Input、前台窗口钩子、空闲检测、托盘、Toast、命名管道、锁屏/电源事件等，约 3,800 行（24 个文件里 18 个直接引用 `windows-sys` / `windows`）。
   - `echo-ui`：自绘标题栏窗口、DPI/多屏 placement、单实例激活、`echo://` 转发、WinHTTP 更新、另存为对话框、注册表自启、文件夹选择，约 2,800 行，集中在 12 个文件。
3. **目标机只有 Wayland，所以 Wayland 是主线，不是备选。** 本机探针（详见下方表格）给出的硬约束：
   - 键鼠计数用 **evdev** 直接读 `/dev/input/event*`（本机有 Keychron Link 键盘 `event6`、键盘鼠标 `event3`、ATK mouse `event7/8/9` 等）。**但当前用户 `walt` 读不了**：设备是 `root:input 660`、没有 logind uaccess ACL、`walt` 不在 `input` 组 → 安装时需要一次 `sudo usermod -aG input walt` 并重新登录（或加 udev 规则），见 §3.6。
   - 前台应用用 **GNOME Shell 扩展**（`global.display` 的 `focus-window-changed` → D-Bus 信号，GJS 约 150 行，同时上报全屏标志）。`org.gnome.Shell.Introspect.GetWindows` 实测返回 `AccessDenied: GetWindows is not allowed`，走不通。
   - 托盘 ✅：`org.kde.StatusNotifierWatcher` 在线（`ubuntu-appindicators@ubuntu.com` 等已装）；通知 ✅：`org.freedesktop.Notifications` 在线且 capabilities 含 `actions`；portal ✅：`org.freedesktop.portal.Desktop` 在线、`color-scheme` 可读；MPRIS ✅（已见 `org.mpris.MediaPlayer2.chromium…`）；logind ✅。
   - Wayland 下做不到的：**卡片小窗右下角定位**、**窗口位置记忆**、**单实例把已有窗口拉到前台**（协议不允许）→ 明确降级，不装假数据。
   - GNOME 不实现 `xdg-decoration`（没有服务端标题栏）→ **复用 UI 自带的 Slint 自绘标题栏是必做项**（不再是可选项），拖动/改大小用 winit 0.30.13 的 `drag_window()` / `drag_resize_window()`（已核对源码：Wayland 与 X11 均有实现）。
   - X11 路径（XInput2 + EWMH）本机用不上，代码里只留设计、不排期、不验收；以后要支持别的 X11 发行版再加。
4. **保持原项目的关键决策不变**：原生 Rust + Slint、不引 WebView / Electron、不引 tokio（D-Bus 用 zbus 自带的 async-io 线程，不拉 tokio）、极致轻量、只计数不记内容、唯一联网是检查更新。
5. **粗估工作量**（单人全职）：M0 剩余技术验证 0.5–1 天（本机环境已探明大半）→ M1 daemon（Wayland）5–8 天 → M1.5 GNOME Shell 扩展 1.5–3 天 → M2 UI 4–6 天 → M3 打包/CI/系统集成 2–3 天 → M4 联调验收 3–5 天。**约 3.5–4.5 周出 Wayland 可用版**。

### 实测记录（开发环境：Ubuntu 26.04，rustc 1.100.1，20 核）

| 命令 | 结果 |
|---|---|
| `cargo check -p echo-core --locked` | ✅ 通过（20 s） |
| `cargo test -p echo-core --locked` | ✅ 113 passed, 0 failed |
| `cargo check -p echo-ui --locked` | 依赖 364 个编译 / 检查单元全部通过（slint-build 成功编译 `app.slint`，仅 1 条 `easing` 属性警告）；`echo-ui` 自身 11 个错误：`pages/report/export.rs`、`pages/settings.rs`（`std::os::windows` / `from_wide` / `creation_flags` / `raw_arg`）、`window.rs`、`card/win.rs`（`winit::platform::windows`、`with_class_name`） |
| `git fsck --full --strict` | ✅ 仓库完整（受网络影响 clone 用了镜像 + 校验补齐，见 §8 备注） |

### 本机探针结果（2026-12-21，目标机 = 开发机）

| 项目 | 实测 |
|---|---|
| 系统 | Ubuntu 26.04.1 LTS (resolute)，内核 7.0.0-48-generic，x86_64 |
| 会话 / 桌面 | 活动图形会话 = seat0 tty2，`Service=gdm-password`，`Type=wayland`；图形进程只有 `gnome-shell` + `Xwayland`；`XDG_CURRENT_DESKTOP=ubuntu:GNOME`；GNOME Shell 50.1 |
| Xorg 会话 | 无：`/usr/share/xsessions/` 为空，只有 `/usr/share/wayland-sessions/ubuntu.desktop`（虽然装了 `/usr/lib/xorg/Xorg`） |
| 用户 | `walt` uid 1000，组 `sudo,adm,…`（**不含 `input`**）；`Linger=yes`；当前执行环境带 `no_new_privs`，sudo 不可用（需要你在终端执行一次） |
| 输入设备 | Keychron Link 键盘（`event6`）、Keychron Link 鼠标（`event3`）、ATK NK mouse NANO dongle（`event7/8/9`）等 |
| evdev 权限 | `/dev/input/event3` = `root:input 660`，无 ACL；`walt` 读取 → `Permission denied`；udev 属性只有 `ID_INPUT=1`/`ID_INPUT_MOUSE=1`，没有 uaccess 标签 |
| 前台追踪 | `org.gnome.Shell.Introspect.GetWindows` → `org.freedesktop.DBus.Error.AccessDenied: GetWindows is not allowed` |
| 托盘 | `org.kde.StatusNotifierWatcher` 在线；`/usr/share/gnome-shell/extensions` 含 `ubuntu-appindicators@ubuntu.com`、`ubuntu-dock@ubuntu.com`、`tiling-assistant@ubuntu.com` 等 |
| 通知 | `org.freedesktop.Notifications` 在线；`GetCapabilities` = `['actions','body','body-markup','icon-static','persistence','sound']` |
| portal | `org.freedesktop.portal.Desktop`（gnome / gtk 后端均已装）在线；`Settings.ReadOne(org.freedesktop.appearance, color-scheme)` 返回 `0`（无偏好） |
| MPRIS | 在线：`org.mpris.MediaPlayer2.chromium.instance…` |
| logind | 系统总线 `org.freedesktop.login1` 可达；活动会话 `Active=yes, State=active` |

---

## 1. 代码盘点：哪些能直接用，哪些要重写

### 1.1 echo-core（10,356 行 / 40 文件）——基本原样复用

数据库 schema、统计聚合、换算、成就、提醒状态机、报告数据、配置、导出、更新解析、IPC 协议全部与平台无关。

| 位置 | 现状 | Linux 处理 |
|---|---|---|
| `paths.rs` | 读 `%LOCALAPPDATA%\Echo` | 改为 XDG：`$XDG_DATA_HOME/Echo`（默认 `~/.local/share/Echo`），保留 `ECHO_DATA_DIR` 覆盖 |
| `ipc.rs` | 管道名 `\\.\pipe\Echo.<用户>`（读 `USERDOMAIN`/`USERNAME`） | 端点改为 Unix socket 路径 `$XDG_RUNTIME_DIR/echo/daemon<后缀>.sock`；**协议与编解码不动** |
| `daytime.rs` | `SystemTz`（time crate） | 直接用；daemon 的 `Win32Tz` 删除 |
| `update.rs` | `REPO = "Mystic-Stars/echo"`，资产名匹配 `Echo-Setup-*.exe` | 仓库/资产名按平台分（见 §3.16） |
| 其余 | — | 零改动 |

### 1.2 echo-daemon（5,443 行 / 24 文件）——纯逻辑 1,594 行可复用，其余重写

| 模块 | 行数 | 平台依赖 | Linux 方案 |
|---|---:|---|---|
| `recorder.rs` `recorder_tests.rs` | 413 + 349 | 无 | ✅ 原样复用（区间/离开/落盘状态机） |
| `counts.rs` | 227 | 无 | ✅ 复用（分钟桶/小时桶/快捷键桶） |
| `scheduler.rs` | 235 | 无 | ✅ 复用（只依赖 `dnd`/`rituals` 提供的输入） |
| `keys.rs` | 215 | 纯逻辑，但表是 Windows VK | 保留结构，加 evdev 键码规范化表（§3.6） |
| `png.rs` | 155 | 无 | ✅ 复用（32px 图标 PNG 编码） |
| `app.rs` | 411 | `HWND`、电源/会话通知注册、`GetTickCount64` | 拆分：状态机/落盘/成就留用，Win32 注册移到 `platform` |
| `events.rs` | 485 | 会话/电源常量、`CloseUiWindows`、`AllowSetForegroundWindow` | 入参改为自有枚举 `SessionChange/PowerChange`；窗口枚举换成 UI socket |
| `rituals.rs` | 205 | `AllowSetForegroundWindow` | 换 `platform::ui::spawn` |
| `win.rs` | 78 | UTF-16、`HANDLE` | Linux 只保留 `now_unix` / `sibling_exe` |
| `main.rs` | 338 | 消息循环、`CreateMutexW`、DPI、AUMID | 重写为 `main_linux.rs`（poll 事件循环，§3.4） |
| `input.rs` | 271 | Raw Input（`WM_INPUT`） | 重写：evdev 为主（本机 Wayland）；X11 XInput2 仅可选（§3.6） |
| `foreground.rs` | 111 | `SetWinEventHook` + UWP 子进程 | 重写：GNOME Shell 扩展（本机 Wayland）；EWMH 仅可选（§3.5） |
| `idle.rs` | 197 | `GetLastInputInfo` + WinRT SMTC + 全屏判断 | 重写：自身输入时间戳 + MPRIS + 扩展上报的全屏标志（§3.7） |
| `dnd.rs` | 28 | `SHQueryUserNotificationState` | 重写：全屏检测 + 桌面勿扰开关（§3.7） |
| `appinfo.rs` | 372 | 进程路径、`FileDescription`、`HICON`→PNG | 重写：`/proc/<pid>/exe` + `.desktop` + 图标主题（§3.14） |
| `tz.rs` | 93 | `GetDynamicTimeZoneInformation` | 删除，改用 `echo_core::daytime::SystemTz` |
| `pipe.rs` `client.rs` | 322 + 148 | 命名管道 + overlapped I/O | 重写：Unix domain socket + `poll`（§3.2/3.3） |
| `tray.rs` | 230 | `Shell_NotifyIconW` + 原生菜单 | 重写：StatusNotifierItem + DBusMenu（§3.10） |
| `toast.rs` | 242 | WinRT Toast XML | 重写：`org.freedesktop.Notifications`（§3.9） |
| `security.rs` | 233 | UAC、SID、安全描述符、`CreateProcessWithTokenW` | 删除；`spawn_ui` 退化为 `Command::spawn` |
| `build.rs` | — | 已有 `CARGO_CFG_TARGET_OS != windows` 早退 | ✅ 不用改 |

### 1.3 echo-ui（Rust 14,180 行 + Slint 9,741 行）——12 个文件要适配

| 文件 | 行数 | 依赖 | Linux 方案 |
|---|---:|---|---|
| `window.rs` | 521 | CBT 钩子、DWM 圆角/深色、`WM_NCCALCSIZE` 等 | 重写为 `window_linux.rs`（§3.12） |
| `placement.rs` | 371 | 显示器枚举、DPI、`GetWindowPlacement` | 重写：winit Monitor API + `ui-state.toml` 原格式（§3.12） |
| `card/win.rs` | 305 | 分层窗口、`WS_EX_TOOLWINDOW`、逐帧 `SetLayeredWindowAttributes` | 重写：无边框透明 + AlwaysOnTop + Slint 动画（§3.11） |
| `protocol.rs` | 233 | `WM_COPYDATA`、`FindWindowW` | 重写：UI 激活 socket（§3.3） |
| `single_instance.rs` | 81 | `CreateMutexW`、`FindWindowW` | 重写：flock + socket（§3.3） |
| `theme.rs` | 123 | 注册表、`SystemParametersInfoW` | 重写：xdg-desktop-portal Settings + gsettings（§3.12.4） |
| `ipc_client.rs` | 296 | 命名管道客户端 | 重写：`UnixStream`（§3.2） |
| `update/http.rs` | 223 | WinHTTP | 重写：`ureq` + rustls（§3.16） |
| `pages/report/export.rs` | 179 | COM `IFileSaveDialog`、`explorer.exe` | 重写：portal FileChooser / 默认目录 + `xdg-open`（§3.15） |
| `pages/settings.rs` | 830（约 150 行平台） | 注册表自启、`SHBrowseForFolderW`、`explorer.exe` | 只替换 `autostart`、`folder_picker`、`open` 三处（§3.13） |
| `pages/home.rs` | 328（约 20 行平台） | `IsIconic`、启动 `EchoDaemon.exe` | `window_visible()` 用 Slint 状态代替；子进程名按平台（§3.13） |
| `card/mod.rs` | 238（约 40 行平台） | `CreateMutexW`、`AllowSetForegroundWindow` | flock 互斥 + 普通 spawn |
| `fonts.rs` | 93 | 回退字体 `Microsoft YaHei UI` | 回退列表改为 Linux 中文字体（§3.12.4） |
| 其余页面/snapshot/app/ui_state/clock/ipc 逻辑 | ~11,000 | 无 | ✅ 复用 |
| `.slint` 全部 | 9,741 | 纯 Slint | ✅ 复用（仅标题栏一小块需要加开关） |

---

## 2. 总体方案

### 2.1 四条原则

1. **Windows 零回归**：不改 Windows 行为，`windows-latest` CI 继续绿；Linux 代码全部 `#[cfg(target_os = "linux")]` 或放在 `platform/linux/` 下。
2. **不强行抽象**：Win32 消息循环与 Linux `poll`+D-Bus 事件模型差异过大，不做跨平台 trait；**共享状态机不复制**（`recorder`、`counts`、`scheduler`、`echo-core` 全部复用），只把事件「翻译」成平台无关的枚举喂给 `Daemon`。
3. **用 freedesktop 标准设施**：D-Bus（logind / Notifications / MPRIS / portal / SNI）、XDG 目录与自启、evdev、EWMH。不引入 GTK / Qt / libappindicator 等 C 依赖，保持单二进制轻量。
4. **不引 tokio**：daemon 主循环是单线程 `poll(2)`；D-Bus 用 `zbus::blocking`（zbus 5 已因 Slint 的 Linux 后端出现在 `Cargo.lock` 里，复用它自带的 async-io 线程，不新增运行时）。evdev / 唤醒管道 / socket 都是普通 fd，直接进 `poll`（X11 可选路径同样）。

### 2.2 依赖变更

```toml
# [workspace.dependencies] 新增（仅 Linux 目标使用）
zbus   = { version = "5.19", features = ["blocking-api"] }   # 与 Cargo.lock 已有版本保持一致
x11rb  = { version = "0.13", features = ["xinput", "randr"] } # 可选：仅 X11 发行版（本机 Wayland 用不到）
evdev  = "0.13"   # Wayland/通用键鼠计数（版本以引入时最新 0.x 为准）
ureq   = { version = "3", default-features = false, features = ["rustls"] } # 仅检查更新（版本以引入时最新为准）
libc   = "0.2"                                                 # poll / signals / uid
```

同时把 Windows 专属依赖改成目标条件依赖，否则 Linux 上仍会拉一堆无用包：

```toml
# echo-daemon / echo-ui
[target.'cfg(windows)'.dependencies]
windows-sys.workspace = true
windows.workspace = true            # 仅 daemon
[target.'cfg(windows)'.build-dependencies]
embed-resource = "3"
[target.'cfg(target_os = "linux")'.dependencies]
zbus.workspace = true
x11rb.workspace = true
evdev.workspace = true
libc.workspace = true
```

### 2.3 目录结构（新增部分）

```
crates/echo-daemon/src/
  main.rs                 # 公共入口：参数、--quit/--replace、日志 → 调 platform::run()
  events.rs               # 事件处理（只收自有枚举：SessionEvent / PowerEvent / DisplayEvent / Request）
  platform/
    mod.rs                # 按 cfg 导出：input, focus, session, notify, tray, ipc, ui, icon …
    windows/              # 现有 Win32 实现原样搬入（input.rs foreground.rs tray.rs toast.rs pipe.rs …）
    linux/
      loop.rs             # poll 事件循环 + 定时 tick + 唤醒管道
      ipc.rs              # UnixListener 服务端（poll 驱动）+ 客户端（--quit / UI 用）
      input_evdev.rs      # /dev/input/event*（本机 Wayland 主路径；读取需 input 组）
      focus_gnome.rs      # 监听 GNOME Shell 扩展的 org.echo.Focus1.ActiveChanged 信号
      input_x11.rs        # （可选，仅 X11 发行版）XInput2 raw events
      focus_x11.rs        # （可选，仅 X11 发行版）EWMH _NET_ACTIVE_WINDOW + _NET_WM_PID
      session.rs          # logind: Lock/Unlock、PrepareForSleep；ScreenSaver 信号；时区变化
      media.rs            # MPRIS 播放状态
      notify.rs           # org.freedesktop.Notifications（含 ActionInvoked 处理）
      tray.rs             # StatusNotifierItem + com.canonical.dbusmenu（本机 watcher 在线）
      appinfo.rs          # /proc + .desktop + 图标主题
      desktop.rs          # desktop entry 解析、XDG 目录、autostart 工具（UI 也用）
      dnd.rs              # 全屏（来自扩展）+ 勿扰（gsettings show-banners）
crates/echo-ui/src/
  platform/               # 同上思路：linux/ 与 windows/ 各一份，其余文件只改 use 路径
    linux/{window.rs, placement.rs, card.rs, single_instance.rs, ipc.rs, theme.rs,
           http.rs, dialogs.rs, xdg.rs, fonts.rs}
    windows/…             # 现有代码搬入
```

> 实施时可以按文件就近放（`window_linux.rs` 与 `window.rs` 并列），但建议统一收进 `platform/`，避免 `#[cfg]` 散落 20 个文件。

### 2.4 daemon 事件循环（Linux）

```
                 ┌─────────────── 主线程 poll(2) ───────────────┐
 evdev fds ──────▶│  /dev/input/event*：EV_KEY 1 / EV_REL / BTN     │──▶ InputTracker（键鼠计数 + 空闲时间戳）
 wake pipe ──────▶│  D-Bus 线程投递：Lock/Unlock、PrepareForSleep、  │──▶ Daemon::on_session_event()
                 │  MPRIS、ActionInvoked、Tray 菜单项、           │──▶ Daemon::on_menu(cmd)
                 │  org.echo.Focus1.ActiveChanged（GNOME 扩展）   │──▶ Daemon::on_foreground()
 daemon.sock ────▶│  Unix domain socket 新连接 / 可读               │──▶ Daemon::handle_request()
                 └────────────── timeout = 到下一个 5s tick 的毫秒 ─┘
 （X11 可选路径：x11rb 连接 fd 进同一 poll，提供 XInput2 / EWMH）
 每 5s tick：Daemon::tick()（与 Windows 版 TIMER_TICK 完全一致）
 退出：socket 收到 Quit / SIGTERM / SIGINT → Daemon::shutdown(DaemonStop)
```

- D-Bus、托盘各跑一条阻塞线程（`zbus::blocking::Connection`），收到信号后写 wake pipe 唤醒主循环，**业务状态仍然只在主线程里改**，与 Windows 的「单线程消息泵」等价，避免锁和竞态。
- `before_event(now)` 的 `GAP_SECS=60` 挂起检测保留，作为漏掉 poll 事件的兜底。

---

## 3. 逐子系统方案

### 3.1 数据目录与路径

- `paths::data_dir()`：`ECHO_DATA_DIR` 优先；否则 `$XDG_DATA_HOME/Echo`，缺省 `~/.local/share/Echo`。`echo.db`、`config.toml`、`ui-state.toml`、`update.json`、`logs/` 结构不变（与 Windows 同构，便于对照文档与测试用例）。
- `instance_suffix()` 逻辑不动（路径小写 + FNV 哈希），仅 `trim_end_matches(['\\','/'])` 继续兼容两种分隔符。
- 日志目录 `logs/` 原样。

### 3.2 IPC：命名管道 → Unix domain socket

- 保持 `echo_core::ipc` 的**一行一个 JSON** 协议（`Request`/`Response`/`MAX_LINE_BYTES`）零改动；只把「端点」抽出来：
  - 端点路径：`$XDG_RUNTIME_DIR/echo/daemon<suffix>.sock`（`/run/user/1000/...`，远小于 `sun_path` 108 字节上限）；没有 `XDG_RUNTIME_DIR` 时回退 `/tmp/echo-$UID/daemon<suffix>.sock`（目录 0700）。
  - `ipc.rs` 的 `pipe_name*` 按 `#[cfg]` 分平台保留（Windows 语义/单测不动）；Linux 版新增 `socket_path_for_current_user()`（需要 uid → `libc::getuid`，或 `$EUID`）。
- **服务端**（`daemon/platform/linux/ipc.rs`）：`UnixListener::bind` + 非阻塞；`bind` 成功即代表单实例（`EADDRINUSE` = 已有实例，见 3.3）。每个连接读一行 → 交给 `Daemon::handle_request` → 写回一行 → 关闭（一问一答，与管道一致）。连接数极少（UI 轮询 + 偶发 `--quit`），在 `poll` 里直接 accept 即可，不需要连接池。
- **客户端**（`echo-ui::platform::ipc_client`、`daemon --quit`）：`UnixStream::connect` + `set_read_timeout`；超时/重试语义与 `client.rs`/`ipc_client.rs` 现有测试保持一致（`DEFAULT_TIMEOUT`、`ERROR_PIPE_BUSY` 重试换成 `WouldBlock`/`NotFound` 重试）。
- 安全：socket 文件权限 0600（`UnixListener::bind` 后 `set_permissions`），目录 0700。

### 3.3 单实例与进程控制

| 能力 | Windows 现状 | Linux 方案 |
|---|---|---|
| daemon 单实例 | 命名 Mutex `Local\EchoDaemon` | socket `bind` 本身 + `daemon<suffix>.lock` 上的 `flock(LOCK_EX|LOCK_NB)`；进程退出内核自动释放，无残留 |
| daemon `--quit` | 管道发 `Quit`，再等 Mutex 释放（最多 5 s） | socket 发 `Quit`，轮询 `kill(pid, 0)`/`flock` 直到释放（最多 5 s），退出码 0/1 不变 |
| daemon `--replace` | UAC 提权重启 | 不需要：删除提权逻辑；`--replace` 等价于 `--quit` 后自己启动（可保留开关） |
| UI 单实例 | `CreateMutexW("Local\Echo.UI")` | `$XDG_RUNTIME_DIR/echo/ui<suffix>.lock` `flock` |
| 激活已有 UI / 转发页面 | `FindWindowW` + `ShowWindow/SetForegroundWindow`；`WM_COPYDATA` 传页面名 | **UI 激活 socket** `ui<suffix>.sock`：已有实例时监听；第二个进程连上写一行 `open <page>` 或 `close` 后退出。接收端切页 + 激活窗口（X11：发 `_NET_ACTIVE_WINDOW` ClientMessage；Wayland：只能尽力，见 §4） |
| daemon 关闭 UI 窗口（退出/卸载） | `EnumWindows` 找两个窗口类发 `WM_CLOSE` | UI socket 发 `close`（UI 自己走 `on_close_requested` 保存状态并退出） |
| 卡片互斥 | `CreateMutexW("Local\Echo.UI.Card")` | `card<suffix>.lock` `flock` |

### 3.4 事件循环与 `Daemon` 结构

- 把 `Daemon` 里的 Win32 类型替换为平台无关类型：
  - `last_fg: HWND` → `last_fg: Option<ForegroundTarget { pid: u32, app_path: String }>`；
  - 删 `hwnd`、`display_notify`、`suspend_notify` 字段；`tray`/`toaster`/`pipe` 改为 `platform::Tray` / `platform::Notifier` / `platform::IpcServer`。
- `events.rs` 的 `on_session_change(code: u32)` / `on_power(event: u32)` 改为：
  ```rust
  pub enum SessionChange { Lock, Unlock }
  pub enum PowerChange { Suspend, Resume }
  pub fn on_session_change(&mut self, ev: SessionChange)
  pub fn on_power(&mut self, ev: PowerChange)
  ```
  Windows 侧在 `wndproc` 里把 `WTS_SESSION_LOCK` / `PBT_APMSUSPEND` 映射成枚举，行为不变。
- `GetTickCount64`（开机时间）→ Linux 读 `/proc/uptime`（`now - uptime`）。
- `AllowSetForegroundWindow(ASFW_ANY)`（让子进程拿到前台）→ Linux 无对应概念，删；X11 激活窗口用 `_NET_ACTIVE_WINDOW` + `_NET_WM_USER_TIME=0` 的约定消息。

### 3.5 前台应用追踪（Wayland = GNOME Shell 扩展）

本机实测 `org.gnome.Shell.Introspect.GetWindows` 被拒绝（`AccessDenied`），GNOME 50 Wayland 没有可用的公共 API，所以走**自写 GNOME Shell 扩展**（本机必装组件，不再放到 M5）：

- 扩展 `linux/gnome-extension/echo-focus@local`（GJS，ESM 写法，GNOME 45+ 规范；~150 行）：
  - `global.display.connect('focus-window-changed', …)`，取 `win.get_pid()`、`win.get_wm_class()`、`win.get_gtk_application_id()`（有则优先作 app_id）、`win.is_fullscreen()`；
  - 在 session bus 导出 `org.echo.Focus1`：`ActiveChanged(s app_id, u pid, s wm_class, b fullscreen)` + `GetActive()`（daemon 启动时先拉一次当前值）。**不发窗口标题**（守隐私红线）。
  - 顺带把「全屏」标志送出来，用于全屏豁免（§3.7）。
  - 触发：`focus-window-changed` + 前台窗口的 `notify::fullscreen` / `notify::app-id` 等属性变化；发信号前做 30 ms 去抖合并。
- daemon 侧 `platform/linux/focus_gnome.rs`（`zbus::blocking`）：订阅信号 → 得到 `(app_id, pid, wm_class, fullscreen)` → `/proc/<pid>/exe` → 调现有 `set_app_path(path, now)`，排除名单/白名单、切应用计时全部复用 `Recorder::set_foreground`。
  - pid 查不到 exe（Flatpak/Snap 沙箱）：回退用 `app_id`（即 `.desktop` id，如 `org.mozilla.firefox`）在 applications 目录里解析 `Exec` / 图标；仍不行就用 `wm_class` 当 `exe_name` 记录。
  - 过滤：自己进程（daemon/ui/card）、`gnome-shell` 自身、空 pid 不计。
- 安装 / 启用（要连会话总线；在 SSH 里执行需带 `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus` 和 `XDG_RUNTIME_DIR=/run/user/1000`）：
  - 拷贝到 `~/.local/share/gnome-shell/extensions/echo-focus@local/`（或系统目录 `/usr/share/gnome-shell/extensions/`，本机该目录已有 Ubuntu 自带扩展，可作参照），`gnome-extensions enable echo-focus@local`；若执行时没有图形会话就只拷贝并提示用户登录后启用。
  - 装了扩展但没启用 / 扩展报错：诊断日志写原因，界面按降级提示。
- **无扩展时的降级**：只记录「会话活跃总时长」（总键鼠与总时长仍准），不归属到具体应用；UI 主页 / 屏幕使用页显示提示「未检测到 Echo 前台追踪扩展（Wayland 需启用 GNOME Shell 扩展）」。不装假数据。
- 可选（不排期）：KDE KWin 适配、wlroots `wlr-foreign-toplevel-management`、Hyprland/Sway IPC；以及 X11 发行版的 EWMH 路径（`x11rb` 监听根窗口 `_NET_ACTIVE_WINDOW` → `_NET_WM_PID` → `/proc/<pid>/exe`，放 `focus_x11.rs` 仅作可选）。

### 3.6 键鼠输入采集

现有数据模型：`input_minute(minute_ts, app_id, keys, lclick, rclick, mclick, scroll, mouse_mm)`、`key_hour(hour_ts, vk, count)`、`shortcut_day(day, combo, count)`，**表结构不变**。

**键码口径**：Windows 存 1–254 的虚拟键码（`keys::normalize_vk`）。Linux 直接用 **evdev 键码**（`KEY_*`，常用键 1–248，正好放进现有 `vk: u8`）。同一个库只来自一台机器，不存在混用；`keys.rs` 保留共有逻辑（256 位按下状态、修饰键、白名单快捷键），只把键码表/规范化换成平台条件编译：
- `platform::keys::normalize(code) -> Option<u8>`：X11 的 keycode（8..255）要先经 `XKB` 映射到 evdev keycode（`x11rb` 读 `_XKB_RULES`/core keyboard mapping 表即可，或 `xkbcommon` 不引）；evdev 路径直接就是 keycode。
- 修饰键：`KEY_LEFTSHIFT/RIGHTSHIFT/LEFTCTRL/RIGHTCTRL/LEFTALT/RIGHTALT/LEFTMETA/RIGHTMETA` 与 Win VK 左右修饰键一一对应；`MOD_WIN` 在 Linux 表示 Super。
- 快捷键白名单（`SHORTCUTS`）：字母键 evdev 码与 VK 不同（`KEY_C=46` vs `VK_C=0x43`），在 `keys.rs` 用 `cfg` 给一张 evdev 版表（`KEY_*` 常量名，`evdev::KeyCode` 或自写数值）。
- UI 键盘热力图 `pages/keyboard/layout.rs`（`KeyDef.vks` 是 Windows VK）：新增 `layout_linux.rs`（或同一表加 `#[cfg]` 的 `vks` 列），把 evdev 码映射到同样的 ANSI 键位与标签；视觉组件 `keyboard-heatmap.slint` 不动。

**采集实现：evdev 为主（本机 Wayland），X11 XInput2 仅作可选兼容**

| 路径 | 适用 | 方式 |
|---|---|---|
| **evdev（主路径）** | 本机 GNOME Wayland | 打开 `/dev/input/event*`（`O_RDONLY|O_NONBLOCK`），`EVIOCGBIT` 判断键盘（`EV_KEY`+字母键范围）/鼠标（`EV_REL`+`REL_X`+`BTN_LEFT`）；`read` 出 `input_event`：`EV_KEY value==1` 才计数（`value==2` 是长按重复，忽略，对齐 Raw Input 语义）；`EV_REL REL_WHEEL/HWHEEL` 算滚动格；`REL_X/REL_Y` 累加算里程；跳过 `event0/1/2`（电源/睡眠按钮）。热插拔用 inotify 看 `/dev/input`（或每次重扫后按 inode 去重重开） |
| X11 XInput2 raw events | 可选：Xorg 发行版 | `x11rb` `xinput`：`XI_RawKeyPress/…/XI_RawMotion`；`detail`=键码/按钮号，valuators=相对位移；不抢焦点、不需要 root |

- **本机权限实测与解法**：`/dev/input/event*` 是 `root:input 660`、无 uaccess ACL，`walt` 现在读不了。两条路任选其一（都要 sudo；当前执行环境带 `no_new_privs` 做不了，需要你在终端跑一次）：
  1. `sudo usermod -aG input walt` → 重新登录（或重启）生效；最简单，推荐。
  2. 写 `/etc/udev/rules.d/70-echo-input.rules`：`SUBSYSTEM=="input", KERNEL=="event*", TAG+="uaccess"`（或 `MODE="0660", GROUP="input"`）→ `sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=input`（uaccess 由 logind 授给当前座席用户）。
  - 程序启动时自检：能打开键盘/鼠标设备 → 正常；全部 `Permission denied` → 日志 + UI 提示「缺少 /dev/input 读取权限，请把用户加入 input 组后重新登录」。**daemon 绝不以 root 运行。**
- 鼠标距离：`mouse_mm` 用与 Windows 锁定光标相同的 800 CPI 估算（`counts / 800 * 25.4`）。触摸板只计点击/滚动，不计里程（首版）。
- 隐私：与 Windows 完全一致，只累加计数，不保存键序、不读 `KEY_*` 以外的任何字符内容；代码评审重点检查。
- 空闲：`idle::last_input_ts` 直接复用我们自己的输入事件时间戳（收到任何键鼠事件就更新），不再需要 `GetLastInputInfo`。注意：evdev 只统计本地物理键鼠，远程桌面 / 虚拟键盘注入的输入不计（文档写明）。

### 3.7 空闲豁免、全屏、免打扰（DND）

- **视频豁免**：`idle.rs` 的 WinRT SMTC → **MPRIS**：监听 session bus 上 `org.mpris.MediaPlayer2.*` 的 `PropertiesChanged(PlaybackStatus)`，`Playing` 时记下 `DesktopEntry`/`Identity`；前台应用与之匹配才延长计时（保留现有「后台播放不豁免其他应用」的规则）。无法识别的播放器按普通空闲处理（与 Windows 一致）。
- **全屏游戏/演示豁免**：本机由 GNOME 扩展在 `ActiveChanged` 里带上 `fullscreen` 标志（§3.5），daemon 直接消费；X11 发行版才读 `_NET_WM_STATE_FULLSCREEN`（可选路径）。
- **DND**（`dnd::query()` → `DndInput`）：
  - 全屏同上 → 等同 `QUNS_RUNNING_D3D_FULL_SCREEN`；
  - GNOME 勿扰：`org.gnome.desktop.notifications show-banners=false`（通过 `gsettings` D-Bus `org.freedesktop.DBus.Properties` 读 `org.gnome.desktop.notifications`）；KDE：`org.kde.notificationd` 或读 `~/.config/plasmanotifyrc`（实现时确认）；
  - 安静时段仍由 `echo-core` 的 `ReminderState` 处理，不变。

### 3.8 锁屏 / 睡眠 / 熄屏 / 时区变化

| 事件 | 来源（Linux） |
|---|---|
| 锁屏 / 解锁 | systemd-logind session 对象 `Lock`/`Unlock` 信号（`Manager.GetSession("auto")` → `org.freedesktop.login1.Session`）；GNOME 补充监听 `org.gnome.ScreenSaver.ActiveChanged` 作为兼容（视版本） |
| 睡眠 / 唤醒 | `org.freedesktop.login1.Manager.PrepareForSleep(b)`：`true` = 即将睡眠（→ `SysEventKind::Sleep`，落盘），`false` = 唤醒（→ `Wake`） |
| 熄屏 / 亮屏 | 可选：GNOME `org.gnome.ScreenSaver` / KDE `org.kde.screensaver` 信号；拿不到就只靠「空闲 60s 回溯 + `GAP_SECS` 挂起检测」兜底（不阻塞首发） |
| 时区变化 | 不用监听：`SystemTz` 每次查询即「当时的」偏移（`time` crate 读 `/etc/localtime`/`TZ`）；为省开销按分钟缓存、每 tick 对比缓存偏移即可触发 `on_time_change()` |
| 开机事件 | 启动时用 `/proc/uptime` 算 `boot_ts`，写 `SysEventKind::Boot`（逻辑照搬 `app.rs`） |

对应 `Daemon` 方法 `on_session_change` / `on_power` / `on_display` 的业务逻辑零改动，只换触发源。

### 3.9 提醒与通知（Toast → freedesktop Notifications）

- 协议：`org.freedesktop.Notifications.Notify(app_name="Echo", replaces_id, app_icon=<缓存目录里波波 PNG 绝对路径>, summary, body, actions, hints, expire_timeout)`；实现 `GetCapabilities` 检查 `actions`/`body`。
- `toast.rs` 现有 `art_for(illustration)`（插画映射）与把嵌入 PNG 释放到 `cache/` 的逻辑复用；`build_xml`（Windows XML 拼接）保留在 windows 分支，Linux 只取字段。
- **按钮/点击**：actions 形如 `[("default","打开"), ("snooze:15","稍后提醒"), ("open:screen","查看屏幕使用")]`。daemon 的 D-Bus 线程调 `Notify` 后返回 id，记住 `id → 提醒上下文`；监听 `ActionInvoked(id, key)`：
  - `snooze:*` → 直接调 `Daemon::snooze(...)`（等价原 `echo://snooze` 转发，不绕 UI）；
  - `open:*` → `spawn` UI `--page/echo://open/...` 或 `open_echo()`。
- 差异与降级（要在验收里写清楚）：GNOME Shell 的通知默认只支持「点一下 = default action」，不显示多个按钮；KDE / dunst / xfce4-notifyd 支持按钮。因此把「稍后提醒」同时保留在 UI 通知页与卡片小窗入口，Toast 在 GNOME 上退化成「点击打开」。
- 所有失败只记日志，绝不影响采集（与 Windows 同约定）。

### 3.10 托盘（StatusNotifierItem + DBusMenu）

- 不引 GTK/libappindicator：在 session bus 注册 `org.kde.StatusNotifierItem` 对象（`Id="echo"`, `Title="Echo"`, `Status`, `IconName="echo"` 或 `IconPixmap`，`Menu` 对象路径），另注册 `com.canonical.dbusmenu` 提供菜单（GetLayout / Event / AboutToShow）。
- 菜单项与 Windows `tray::MenuModel` 对齐：打开 Echo、暂停 30 分钟 / 1 小时 / 到明天、恢复记录、今日已记录 xx（禁用态）、退出。
- 操作映射：`Activate`（左键）→ `open_echo()`；`Event("clicked", item_id)` → 转成现有 `MenuModel` 的命令号调 `Daemon::on_menu(cmd)`，逻辑完全复用；`set_night` / `set_tip` 改 Properties 更新（`NewIcon`/`NewToolTip` 信号）。
- 图标：包内安装 hicolor 主题 `echo` 图标（从 `assets/tray/tray.ico`/`assets/logo.svg` 导出 PNG 16–256）；夜间图标用 `echo-night` 通过 `IconName` 切换。
- 降级：GNOME 默认没有托盘宿主（需要 AppIndicator 扩展）。没有 `org.kde.StatusNotifierWatcher` 时记日志并跳过，功能不丢（UI 内都有）；`.deb` 的 Recommends 建议装扩展。

### 3.11 仪式卡片小窗

- `card/mod.rs`：`Echo --card <kind> ...` 入口、`CardArgs` 解析、8 秒自动收起、悬停暂停逻辑保留；Win32 mutex → `flock`；`AllowSetForegroundWindow` 删除。
- `card/win.rs` → `platform/linux/card.rs`：
  - winit 窗口属性：`with_decorations(false)`、`with_transparent(true)`、`with_window_level(WindowLevel::AlwaysOnTop)`、`with_active(false)`、`with_resizable(false)`；类名/窗口类型（X11 的 `_NET_WM_WINDOW_TYPE_NOTIFICATION`）用 `with_x11_window_type` 只在 X11 可选分支里编（Wayland 路径不需要）。
  - 位置：本机是 Wayland，**客户端不能定位窗口**（`set_position` / `with_position` 被合成器忽略）→ 首版卡片以居中小窗出现（或直接退回普通通知）；「主显示器工作区右下角」的 `winit::monitor` + `_NET_WORKAREA` 算法保留给未来的 X11 分支。
  - 淡入上移 / 淡出：不再逐帧调 `SetLayeredWindowAttributes`，改为 Slint 自身 `opacity` + `y` 属性动画（`CardWindow` 根节点加动画属性即可），透明窗口背景交给合成器；`Theme.system_reduce_motion` 照旧生效。
  - 圆角/边框：Slint 里画圆角背景（透明窗口），不需要 DWM；阴影首版可省。
  - 悬停暂停：Slint `TouchArea` `entered/exited` 或 `PointerEvent` 替代 `TrackMouseEvent`。

### 3.12 UI 窗口层

#### 3.12.1 标题栏（本机必做：复用 Slint 自绘标题栏）

- 本机 GNOME 50 Wayland **不实现 `xdg-decoration`（无服务端标题栏）**，`with_decorations(true)` 等不到 GNOME 画的标题栏（winit 最多给简易客户端兜底甚至没有），所以直接走「无边框 + 复用 DESIGN.md 的自绘标题栏」：
  - 窗口 `with_decorations(false)`；Slint 现有标题栏（`Chrome` 的 minimize / toggle-maximize / close 三个回调）接到 Slint 公开 API：`ui.window().set_minimized(true)`、`set_maximized(!is_maximized())`、`hide()` / 关闭流程；最大化图标状态读 `ui.window().is_maximized()`。
  - 拖动：标题栏区域 `TouchArea` 按下并移动 → `WinitWindowAccessor::with_winit_window(|w| w.drag_window())`（winit 0.30.13 在 Wayland 与 X11 都实现，已核对源码）；双击 → `set_maximized(!is_maximized())`。
  - 改大小：窗口四边/四角放 6–8 个不可见 `TouchArea` → `with_winit_window(|w| w.drag_resize_window(ResizeDirection::East / North / …))`（Wayland 走 `xdg_toplevel.resize`，X11 走 `_NET_WM_MOVERESIZE`，均有实现）。
  - 标题栏按钮尺寸/命中区沿用 Windows 版布局即可（DESIGN.md 的自绘标题栏本来就是为无边框窗口设计的）。
- 保留 `Theme.system_decorations` 开关（默认 false），给未来 X11 / 其他环境留口子。
- 备选（不推荐）：`with_decorations(true)` 依赖 winit 的客户端兜底边框——外观不可控、与 DESIGN.md 不一致，且 GNOME 上行为随版本可能变化。

#### 3.12.2 位置、多屏、DPI（`placement.rs` → linux）

- 用 winit：`primary_monitor()`、`available_monitors()`（`position()`、`size()`、`scale_factor()`）；`ui-state.toml` 的 `WindowState { x, y, width, height, dpi, maximized }` 格式不变（Linux 上 `x/y` 只写不读）。
- **Wayland 下不能定位窗口**（`set_position` / `with_position` 被合成器忽略）→ 首版只恢复 `width/height/maximized`，`x/y` 不生效，首次打开的位置由 GNOME 决定（一般居中）；检测到 `XDG_SESSION_TYPE=wayland` 时跳过位置逻辑，`is_sane` 等矩形容错留给 X11 分支。
- 尺寸 / 最小尺寸 960×640：winit `with_min_inner_size`（逻辑像素）+ `set_size` 恢复上次大小——这块 Wayland 可用。
- 多屏 / 缩放：`scale_factor()`、`size()` 在 Wayland 可用，用于恢复尺寸与报告出图；「鼠标所在屏 / 扣面板工作区」只在 X11 可选路径里用；Wayland 不定位，不需要工作区。

#### 3.12.3 单实例激活 / `echo://` 协议

- `echo://` 注册：`echo-ui.desktop` 写 `MimeType=x-scheme-handler/echo;`，`Exec=echo-ui %u`；安装脚本执行 `xdg-mime default echo-ui.desktop x-scheme-handler/echo` 与 `update-desktop-database`。GIO/桌面 portal 会把 URI 作为 argv[1] 传入，`protocol::from_args()` 原样可用。
- 转发：取代 `WM_COPYDATA` 的 UI 激活 socket（§3.3）。`install_receiver` 改为「启动时先 bind ui.sock 并监听」；收到 `open <page>` → 调现有 `protocol::navigate(&ui, page)`；收到 `close` → 走关闭流程。
- 激活已有窗口：X11 用 `x11rb` 给主窗口发 `_NET_ACTIVE_WINDOW`（source=2, timestamp=0, active window=0）；winit 可拿 X11 window id（`raw-window-handle` 的 `RawWindowHandle::Xlib`）。Wayland：尝试 winit `Window::focus_window()`（若后端支持 xdg-activation 则生效），否则只能跳过并日志。

#### 3.12.4 字体与主题

- `fonts.rs`：首选 HarmonyOS Sans SC 规则不变；`FALLBACK_FAMILY` 改为按平台：`cfg!(windows) = "Microsoft YaHei UI"`，Linux 回退列表 `["Noto Sans CJK SC", "Source Han Sans SC", "WenQuanYi Micro Hei"]`（用 fontique 查询系统已注册字体名，取第一个存在者；都没有就让 fontique 默认回退）。`.deb` 依赖 `fonts-noto-cjk`。
- `theme.rs`：深色偏好 → `org.freedesktop.portal.Settings.ReadOne("org.freedesktop.appearance", "color-scheme")`（`1`=dark、`2`=light；GNOME/KDE 均实现该 portal 后端），读不到按浅色，并监听 `SettingChanged`；减少动效 → `org.gnome.desktop.interface enable-animations` 或 `Settings.AnimationsEnabled`（KDE portal 无标准键，默认 false）。`set_dark_frame` 删（无 DWM）。
- 标题栏/卡片圆角在 Slint 里自己画，不再需要 `DWMWA_WINDOW_CORNER_PREFERENCE`。

#### 3.12.5 离屏出图（报告 PNG）

`pages/report/render.rs` 的自定义 `Platform` + `MinimalSoftwareWindow` + `take_snapshot()` 是纯 Slint 软件渲染，**理论零改动**（Linux 已能编过）。M2 验收里用 `echo-ui --render-report` 实际跑一遍、对照 Windows 同数据出图（像素级目视一致）。

### 3.13 设置页的系统集成（`pages/settings.rs` 的 3 个小模块）

| 功能 | Windows | Linux |
|---|---|---|
| 开机自启 | 注册表 `HKCU\...\Run` 值 `Echo` | 写/删 `~/.config/autostart/echo-daemon.desktop`：`Type=Application` / `Exec=<当前 echo-daemon 绝对路径>` / `X-GNOME-Autostart-enabled=true`；`is_enabled()` = 文件存在且不含 `Hidden=true`；`daemon_path()` 用同级 `echo-daemon` |
| 选择导出位置（`folder_picker`） | `SHBrowseForFolderW` | 首选 xdg-desktop-portal `org.freedesktop.portal.FileChooser.SelectFolder`（zbus，按 `Request` 响应路径拿结果）；portal 不可用时回退：默认 `$XDG_DATA_HOME/Echo/exports`（或 `~/Documents`）直接使用 + 提示可在设置里手改路径 |
| 打开数据/日志目录、打开 export 目录、打开 URL | `explorer.exe <path>` | `xdg-open <path|url>`（`Command::new("xdg-open").arg(...)`，失败提示「未找到 xdg-open」） |
| 主页「启动后台」 | spawn 同级 `EchoDaemon.exe` | spawn 同级 `echo-daemon`（常量 `platform::DAEMON_BIN`） |
| `window_visible()`（自动刷新是否暂停） | `IsWindowVisible && !IsIconic` | Slint 窗口 `is_visible()` + `window().is_minimized()`（经 `WinitWindowAccessor` 或 Slint `Window`） |
| 应用选择器提示文案 `.exe` | 硬编码 `Code.exe` | 改为平台占位符（Linux 用 `firefox` / `code`），文案与匹配逻辑（`ends_with(".exe")`）按平台；`exe_name` 在 Linux 是进程名，不含扩展名 |

### 3.14 应用信息与图标（`appinfo.rs`）

- 进程路径：`readlink("/proc/<pid>/exe")`（权限不足读 `/proc/<pid>/comm` 回退）；`file_name` 用 `Path::file_name`。
- 显示名 + 图标：解析 `.desktop`（`$XDG_DATA_HOME/applications`、`$XDG_DATA_DIRS/applications`，以及 `/var/lib/flatpak/exports/share/applications`、`~/.local/share/flatpak/...`、`/var/lib/snapd/desktop/applications`）：
  - 匹配：按 exe 路径/文件名找 `Exec=` 首项 basename，或 `StartupWMClass`，或 desktop id 与 `WM_CLASS` 近似匹配；
  - `Name[zh_CN]` 优先 → `Name` → 进程名；
  - `Icon=`：按 freedesktop Icon Theme 规则（hicolor 优先，`apps/`、`png`/`svg`，尺寸 32/48/64…取最接近 32 的 PNG）；找到 PNG 直接存库；只有 SVG 或无图标时用「首字母色块」占位（与 Windows 无图标时一致）。
  - 自写解析（INI 风格，`[Desktop Entry]` 段，`Name[zh_CN]` 的语言后缀、`Exec` 去 `%U %F` 占位）约 150 行，不引新库。
- 输出仍为 `echo_core::model::NewApp { exe_path, exe_name, display_name, icon: Option<Vec<u8>> }`，`db.rs`/统计/UI 零改动。

### 3.15 报告导出与「打开文件夹」（`pages/report/export.rs`）

- 另存为：优先 xdg-desktop-portal `FileChooser.SaveFile`（`filters` 带 `image/png`，`current_name` = 默认文件名，`directory` 默认图片目录）；用户取消 = `None`；portal 不可用（无桌面 portal 的环境）回退：直接存到 `$XDG_PICTURES_DIR/Echo/<默认名>`（默认 `~/图片`）并返回该路径。
- 子进程出图：`Command::new(current_exe()).args(["--render-report", ...])`（去掉 `creation_flags(CREATE_NO_WINDOW)`，Linux 无控制台弹窗问题）。
- 「打开所在文件夹」：`xdg-open <父目录>`；「查看更新内容」：`xdg-open <url>`。

### 3.16 检查更新

- `update/http.rs` → `ureq`（rustls，纯 Rust 无 OpenSSL 链接；自动跟随重定向、10/15/30/60 s 超时同现有）；`get_text` 限长 512 KB 不变。`update/mod.rs` 的节流 `update.json`、版本比较、`STATE_FILE` 逻辑零改动。
- `is_installed()`：Windows 看 `unins000.exe`；Linux 改为「可执行文件位于 `/usr/bin`、`/usr/local/bin`、`/opt/echo` 或 `APPIMAGE` 环境变量存在」。
- 仓库与资产：`echo_core::update::REPO` 现指向上游 `Mystic-Stars/echo`（没有 Linux 包）。**决策点见 §10**：
  - 默认建议：Linux 构建的 `REPO` 用 fork（`wwq0327/echo`，`#[cfg]` 常量），资产匹配新增 Linux 命名（`echo_<ver>_amd64.deb`、`echo-<ver>-linux-x86_64.tar.gz`）；
  - 首版 `auto_install` 只对「已安装的 .deb 且版本一致」启用：下载到 `$XDG_CACHE_HOME/Echo/update/` → 校验 `SHA256SUMS.txt` → `pkexec apt-get install -y ./<deb>`；其他情况只提示并 `xdg-open` Releases 页。对不上资产就只提示新版本，不自动装。

### 3.17 安全模块裁剪

- `security.rs` 整文件删除（UAC、SID、MEDIUM 完整性标签、`CreateProcessWithTokenW` 在 Linux 无对应物）。`spawn_ui` 用 `std::process::Command`；daemon 与 UI 以同一用户普通权限运行。
- evdev 权限问题通过用户组/udev 解决，不靠提权守护进程。

---

## 4. Wayland 专题（本机唯一会话类型）

本机探针结论（2026-12-21）：`Type=wayland`（GNOME Shell 50.1 / GDM3 / `ubuntu-session`），`/usr/share/xsessions` 为空，只有 `wayland-sessions/ubuntu.desktop`；Xwayland 在跑，但原生 Wayland 应用的输入与窗口事件不经过它，所以 X11 路径在本机不能用。

| 能力 | 本机 Wayland + GNOME 50 | 说明 / 依据 |
|---|---|---|
| 键鼠计数（按键/点击/滚轮/里程） | ✅ evdev（**需先加 input 组**） | 实测 `/dev/input/event*` 为 `root:input 660`、无 ACL，`walt` 读取被拒 |
| 空闲 / 离开判定 | ✅ 自身事件时间戳 | 替代 `GetLastInputInfo` |
| 前台应用归属 | ✅ **自写 GNOME Shell 扩展**（必装） | `org.gnome.Shell.Introspect.GetWindows` 实测 `AccessDenied`，不可用 |
| 锁屏 / 解锁 / 睡眠 / 唤醒 | ✅ logind（`GetSession("auto")`、`PrepareForSleep`） | 系统总线可达 |
| 视频豁免 | ✅ MPRIS（已见 chromium 实例在线） | 浏览器 / 播放器都走 MPRIS |
| 全屏豁免 / 勿扰 | ✅ 扩展带 `fullscreen` 标志；DND 读 `org.gnome.desktop.notifications show-banners` | 扩展里实现 |
| 通知 | ✅ `org.freedesktop.Notifications`（capabilities 含 `actions`）；GNOME 只显示「点击 = default」，不展示多按钮 | 「稍后提醒」另在 UI 通知页 / 卡片提供 |
| 托盘 | ✅ `org.kde.StatusNotifierWatcher` 在线（`ubuntu-appindicators@ubuntu.com` 已装）→ SNI 可用 | 不用装额外扩展 |
| 主题 / 动效 / portal | ✅ portal `Settings.ReadOne` 可读（当前返回 0 = 无偏好）；portal FileChooser 可用（gnome 后端已装） | |
| 卡片右下角定位 / 窗口位置恢复 | ❌ 协议不允许客户端定位 → 卡片居中或退回通知；窗口只恢复尺寸 | |
| 单实例「把已有窗口拉到前台」 | ❌ 协议不允许抢焦点 → 尽力（winit `focus_window`），通常不生效 | UI 刷新走 socket，不依赖置前 |
| 自绘标题栏（CSD） | ✅ **必须自绘**：GNOME 无服务端标题栏；winit `drag_window` / `drag_resize_window` 已核对在 Wayland 实现 | 复用 UI 现有 Slint 标题栏 |
| 系统级全局快捷键 | 不需要（本程序无全局热键需求） | |

**结论**：本机路线 = **evdev（键鼠） + GNOME Shell 扩展（前台 / 全屏） + logind / MPRIS / Notifications / SNI / portal（系统集成） + 自绘标题栏**。X11 的 EWMH / XInput2 只作为可选代码路径保留，不排期、不验收。

---

## 5. 分阶段计划（按本机 Wayland + GNOME 50 排）

| 阶段 | 内容 | 交付物 / 验收 | 估时 |
|---|---|---|---|
| **M0 剩余技术验证** | 本机环境已探明（§0 探针表）。只剩：① 最小 Slint 窗口在 GNOME Wayland 起窗（femtovg 与 `SLINT_BACKEND=winit-software` 两种），验证 `with_decorations(false)` + `drag_window` / `drag_resize_window`；② 加 `input` 组后 `evdev` 读到键盘 / 鼠标（需要你做一次 sudo，见 §10）；③ `gnome-extensions` 装一个 hello-world 扩展并发出 D-Bus 信号；④ zbus 发一条桌面通知并收到 `ActionInvoked`；⑤ SNI 托盘图标出现在 Ubuntu 顶栏 | `docs/spikes-linux.md` 记录每项结论 | 0.5–1 d |
| **M1 daemon（Wayland）** | echo-core 路径 / 端点改造；`platform/linux/*`：poll 循环、socket 服务端 + 客户端、单实例、evdev 输入（键盘 / 鼠标 / 热插拔 / 权限自检）、logind（锁屏 / 睡眠 / 时区 / boot）、MPRIS、Notifications（actions / 点击 / 稍后提醒）、SNI 托盘、appinfo（/proc + .desktop + 图标）、`Daemon` 去 HWND 化；`--quit` / 暂停 / 恢复 / 提醒 / 仪式 / 落盘全链路 | 无 UI 时 `echo-daemon` 单独跑：`echo.db` 有输入 / 键位 / 事件数据（前台归属等扩展到位后补）；`--quit` 5 s 内落盘退出；`cargo test --workspace` 绿；RSS 实测记录 | 5–8 d |
| **M1.5 GNOME Shell 扩展** | `echo-focus@local`：前台窗口 `(app_id, pid, wm_class, fullscreen)` → `org.echo.Focus1.ActiveChanged` + `GetActive()`；去抖；daemon `focus_gnome.rs` 消费；安装 / 启用脚本（需带会话总线地址）；降级提示 | 扩展启用后切应用，`echo.db` 的前台应用时间与真实一致；禁用扩展后只记总时长且界面有提示 | 1.5–3 d |
| **M2 UI** | `platform/linux/*`：window（**无边框 + 复用 Slint 自绘标题栏**，拖动 / 缩放 / 最小化 / 最大化 / 关闭）、placement（Wayland 只恢复尺寸）、单实例 + 激活 socket、echo:// 协议与转发、theme（portal color-scheme）、ipc_client、xdg-open、自启、文件夹选择（portal FileChooser）、另存为、ureq 更新、字体回退、home 启动 daemon | `echo-ui` 在 GNOME Wayland 正常打开：四页 + 设置 + 报告导出 PNG + 卡片小窗（居中）+ 来自 daemon 的提醒可点；标题栏可拖可缩放 | 4–6 d |
| **M3 打包 / CI / 系统集成** | `cargo-deb` 出 `.deb`；`.desktop`（含 `x-scheme-handler/echo`）、hicolor 图标、autostart 模板、GNOME 扩展随包安装与启用、input 组提示；`scripts/check.sh`；CI 加 ubuntu job；release-linux workflow | 干净 Ubuntu 26.04（Wayland GNOME）安装 → 自启、托盘、通知、卸载、升级全过 | 2–3 d |
| **M4 联调与验收** | 对照 `docs/TESTING.md` 做 Linux 验收清单；性能采样（RSS / CPU / 日写入）；修 bug | `docs/TESTING-LINUX.md` 逐项打勾 + perf 记录 | 3–5 d |
| **M5 可选 / 后置** | X11 发行版适配（XInput2 + EWMH）、KDE / wlroots 前台适配、扩展增强（多屏 / 工作区）、AppImage | 另议 | — |

**里程碑出口标准（M1–M4）**：Windows CI（fmt/clippy/test）仍绿；Linux `cargo clippy --workspace --all-targets -- -D warnings` 绿；`echo-core` 113 测 + Linux 新平台模块单测全过。

---

## 6. 文件级改动清单

**修改（小改）**
- `Cargo.toml`（workspace 依赖新增 + Windows 依赖按 target 收敛）
- `crates/echo-core/src/paths.rs`（XDG 数据目录）、`src/ipc.rs`（端点命名分平台，协议不动）、`src/update.rs`（REPO / 资产名按平台）
- `crates/echo-daemon/Cargo.toml`、`src/app.rs`（去 HWND / 平台事件）、`src/events.rs`（枚举化入参；`spawn` 换平台）、`src/keys.rs`（evdev 表，条件编译）、`src/rituals.rs`（spawn/前台次要）
- `crates/echo-ui/Cargo.toml`、`src/main.rs`（平台初始化顺序）、`src/fonts.rs`（回退字体）、`src/pages/settings.rs`（autostart/folder_picker/open 三块）、`src/pages/home.rs`、`src/pages/app_picker.rs`（`.exe` 文案与匹配）、`src/pages/notifications/fill.rs`（`.exe` 比较）、`src/card/mod.rs`
- `crates/echo-ui/ui/*.slint`：仅卡片根节点动画属性，必要时给标题栏补 `system_decorations` 开关 / 命中区细节（**其余零改动**）
- `.github/workflows/ci.yml`、`release.yml`（加 Linux job / 独立 workflow）
- `README.md`、`docs/`（新增本文件、`spikes-linux.md`、`TESTING-LINUX.md`）

**新增**
- `crates/echo-daemon/src/platform/{mod.rs, linux/*}`（§2.3 树）
- `crates/echo-daemon/src/main_linux.rs`
- `crates/echo-ui/src/platform/{mod.rs, linux/*}`
- `packaging/linux/{echo-ui.desktop, echo-daemon-autostart.desktop, icons/, echo-daemon.service(可选), udev-notes.md}`
- `linux/gnome-extension/echo-focus@local/{metadata.json, extension.js}`（M1.5 必做）
- `scripts/check.sh`、`scripts/package-linux.sh`

**删除（Linux 不编译，用 cfg 隔离；Windows 文件保留）**
- Linux 侧对应：`tz.rs`、`security.rs`、`dnd.rs`、`toast.rs`、`tray.rs`、`pipe.rs`、`client.rs`、`win.rs` 的 Win32 部分；UI 的 `window.rs/placement/...` 原文件归入 `platform/windows/`。

**二进制命名（需确认，见 §10）**
- 建议：`[[bin]]` 统一改为 `echo-daemon` / `echo-ui`，同步改 `installer/echo.iss`、`scripts/*.ps1`、`release.yml` 里的 `EchoDaemon.exe` / `Echo.exe` 引用，以及代码里的 `sibling_exe("Echo.exe")`、`EchoDaemon.exe` 常量（约 10 处）。好处：两端一致、Linux 包名规范。
- 备选（零 Windows 改动）：Cargo 里仍叫 `EchoDaemon` / `Echo`，Linux 打包时 `mv` 成小写，代码里用 `cfg` 常量 `platform::UI_BIN` / `DAEMON_BIN` 解析同级可执行文件。

---

## 7. 测试与 CI

1. **单测**：`echo-core` 113 个（现状绿）；新增 Linux 模块的纯逻辑单测（`normalize` 键码表、desktop entry 解析、socket 帧读写、autostart 文件生成、菜单模型映射等），平台 I/O 用接口隔离成纯函数。
2. **CI**（`.github/workflows/ci.yml` 增加 job）：
   - `ubuntu-24.04`：`cargo fmt --check` → `cargo clippy --workspace --all-targets --locked -- -D warnings` → `cargo test -p echo-core --locked` → `cargo check --workspace --locked`；`apt` 装 `libxkbcommon-dev libwayland-dev libx11-dev libfontconfig1-dev`（实测本机这些齐备即可编过依赖）。
   - `windows-latest` 现有 job 原样保留（回归门）。
3. **Linux 手工验收清单**（写进 `docs/TESTING-LINUX.md`，对照 `TESTING.md`）：
   - 采集：切应用计时准确；5 分钟无输入算离开、回来回溯；暂停/恢复；排除名单与白名单；睡眠/唤醒/锁屏各一次；键鼠计数与键位热力图、快捷键榜、鼠标里程量级合理。
   - 通知与仪式：早安/收工卡片、久坐/护眼/深夜提醒、额度提醒、Toast 点击、稍后提醒。
   - UI：首次启动、窗口位置记忆、多屏/缩放 125%/150%、单实例激活与 `echo://open/screen`、深浅色跟随系统、强调色、报告周/月/年出图 PNG 与长图、导出数据 CSV/JSON、删除全部数据、自启开关。
   - 安装：干净系统 deb 安装→登录自启→覆盖升级→卸载（保留/删除数据）。
4. **性能预算（需重定，实测后写入 `docs/perf.md`）**：Windows 目标 daemon 工作集 <8 MB / CPU <0.1%。Linux 下 zbus 连接 + evdev 线程 + 几个缓冲区预计 RSS 会略高，建议 M1 先实测，把 Linux 目标定为「RSS < 20 MB、平均 CPU < 0.2%」并记录依据（界面预算不变：冷启动 <400 ms、内存 <60 MB）。

---

## 8. 打包、发布与系统集成

- **产物**：`echo-daemon`、`echo-ui`；`.deb`（`cargo-deb` 或 `nfpm`），可选 `.tar.zst` / AppImage。
- **包内容**：
  - `/usr/bin/echo-daemon`、`/usr/bin/echo-ui`
  - `/usr/share/applications/echo-ui.desktop`（`Name=Echo`、`Icon=echo`、`StartupWMClass=echo-ui`、`MimeType=x-scheme-handler/echo;`、`Exec=echo-ui %u`、`Categories=Utility;`）
  - `/usr/share/icons/hicolor/{16..256}/apps/echo.png`、`echo-night`、`echo-symbolic`（托盘）
  - `/usr/lib/systemd/user/echo-daemon.service`（可选，与 XDG autostart 二选一；默认用 `~/.config/autostart`，与 Windows「按用户自启」语义一致、且设置页能开关）
  - `/usr/share/gnome-shell/extensions/echo-focus@local/`：GNOME 前台追踪扩展（装在系统扩展目录，用户在「扩展」里启用，或登录会话里 `gnome-extensions enable echo-focus@local`）
  - `postinst`: `update-desktop-database`，`xdg-mime default echo-ui.desktop x-scheme-handler/echo`（按当前登录用户）、启用 GNOME 扩展（找到图形会话 uid，带 `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/<uid>/bus` 执行；找不到就打印提示）；`prerm`: 调 `echo-daemon --quit`
  - `Depends`: `libc6`, `fonts-noto-cjk`（或 Recommends）, `xdg-utils`；`gnome-shell` 作 Recommends；不依赖 GTK/Qt
- **evdev 权限**：本机实测 `/dev/input/event*` = `root:input 660`、无 uaccess ACL → 安装必须做一步 `sudo usermod -aG input <用户>` 并重新登录（postinst 可代为执行 `usermod -aG input`，但组变更要重新登录才生效；README、安装完成提示、首次启动自检三处都要写清楚）。
- **发布 CI**：`release.yml` 增加或新增 `release-linux.yml`：推 `v*` 标签 → `ubuntu-24.04` 构建 release → 打包 `.deb` + `SHA256SUMS.txt` → GitHub Release；资产命名与 `update.rs` 的匹配规则一致。
- **fork 备注**：本机到 github.com 的 git 协议非常慢且 TLS 易断（本次 clone 用了镜像 + 按 sha1 校验逐个补 blob，最终 `git fsck --full --strict` 通过、34 个提交完整）。后续 `git fetch` 若失败可换镜像或重试；仓库已是完整普通仓库，无需特殊配置。

---

## 9. 风险登记表

| 风险 | 影响 | 概率 | 对策 |
|---|---|---|---|
| 目标机是 Wayland，没有前台窗口 API（**已确认**：本机 GNOME 50 Wayland，Introspect 被拒） | 屏幕时间无法归属到应用 | 高 | 写 GNOME Shell 扩展（M1.5）补前台归属；扩展不可用就只记总时长并明确降级提示 |
| **已发生**：`walt` 不在 `input` 组、`/dev/input/event*` 无 uaccess ACL，evdev 读不了 | 输入计数为 0 | 高 | 安装步骤 `sudo usermod -aG input walt` + 重新登录（§3.6）；启动自检：设备打不开就在日志 + UI 提示；daemon 不以 root 跑 |
| GNOME 通知不显示多按钮、卡片不能定位、窗口不能置前 | 提醒交互比 Windows 少、卡片居中 | 已确认 | GNOME 托盘本机可用（watcher 在线）；通知降级为「点击打开」+ UI 通知页 / 卡片兜底；文档写明限制 |
| daemon 引入 D-Bus 后内存超过 8 MB 预算 | 违背「极致轻量」卖点 | 中 | M1 实测；可裁剪：仅订阅必要信号、zbus 连接单例、不常驻多余线程；预算按实测修订并写理由 |
| 快捷键/键位映射用 evdev 码，和 Windows VK 不同 | 键盘热力图空白/错位、快捷键识别失效 | 中 | 专门一张 evdev→键位表 + 单测（覆盖 `KEY_A..KEY_Z`、修饰键、功能键、小键盘）；两种口径不混存 |
| 图标/显示名从 `.desktop` 解析，flatpak/snap 路径多样 | 应用名丢失、图标缺失 | 中 | 解析失败用进程名+首字母占位；列表覆盖常见 applications 目录；优先用桌面标准规则 |
| 自绘标题栏在 Wayland 下不能自定位/置前 | 窗口位置记忆、单实例激活失效 | 中 | M2 先系统标题栏；Wayland 标「尽力而为」，文档写明限制 |
| 更新指向 fork 后 GitHub 资产命名变化 | 自动更新找不到包 | 低 | 资产名与 `update.rs` 的匹配规则在同一处维护并加单测；匹配不到只提示 |
| Windows 回归（共享代码改动引起） | 现版本被弄坏 | 低 | 平台差异全部 `cfg` 隔离；Windows CI 保留；`events.rs` 枚举化有对应单测 |

---

## 10. 需要你确认 / 配合的事项

1. **（已答）目标机**：本机 Ubuntu 26.04.1，GNOME 50.1 Wayland（无 Xorg 会话）。方案已按 Wayland 主线改排（§0 / §4 / §5）。
2. **evdev 权限怎么给**（唯一需要你现在动手的）：本执行环境带 `no_new_privs`，sudo 用不了。二选一并在终端执行一次：
   - 推荐：`sudo usermod -aG input walt` → 之后**重新登录桌面**（或重启）生效；
   - 或写 udev 规则（§3.6 第 2 条）并 `udevadm reload/trigger`。
   做完告诉我，M0 第 ② 步即可验证；若你不希望改系统权限，也可以退回「只统计总时长、不按应用归属键鼠」的方案（但前台应用时间仍然来自 GNOME 扩展，不受影响）。
3. **GNOME 扩展的启用方式**：接受随 deb 安装系统级扩展并在安装脚本里尝试启用（找不到图形会话时提示用户登录后 `gnome-extensions enable echo-focus@local`），还是只放用户目录、由你手动启用？
4. **更新源**：检查更新继续指向上游 `Mystic-Stars/echo`（Linux 只提示、不下载），还是改成你的 fork `wwq0327/echo` 并由你发 Linux release（含 `.deb`）？首版是否先关掉 `auto_install`？
5. **二进制命名**：统一改成 `echo-daemon` / `echo-ui`（同步改 Windows 安装脚本，约 10 处引用），还是保持 `EchoDaemon.exe` / `Echo.exe` 仅打包时改名？
6. **包格式**：`.deb` 优先即可，还是同时要 AppImage / tarball？

> 第 2 项就绪后即可进入 M0 剩余验证，接着 M1；本方案文档建议随代码入库（`docs/LINUX-PORT.md`）。


---

## 11. 实现结果与使用说明（最终状态）

> 对应代码：`/home/walt/Projects/echo` 工作区（未 commit）。基线 `69aa04b`（v0.2.1）。
> 首轮目标：**先不打包，把 Linux 版代码写出来，做好测试，确保能用**；后续已完成打包与安装（§12）。

### 11.1 已完成

| 模块 | 文件 | 说明 |
|---|---|---|
| echo-core | `crates/echo-core/src/{paths,ipc}.rs`、`Cargo.toml` | XDG 数据目录；Unix socket / flock 锁路径；`daemon` / `ui` / `card` / `updater` 运行时地址 |
| echo-daemon | `crates/echo-daemon/src/linux/*.rs`（15 个） | 主循环（`poll(2)`）、Unix socket IPC、flock 单实例、GNOME 扩展前台追踪、evdev 键鼠计数、MPRIS 豁免、freedesktop 通知、SNI + DBusMenu 托盘、logind 锁屏/睡眠（+ ScreenSaver 兜底）、时区、空闲/全屏/DND |
| echo-daemon 共享层 | `app.rs` / `events.rs` / `idle.rs` / `rituals.rs` / `tray.rs` / `toast.rs` / `toast_common.rs` / `tz.rs` / `Cargo.toml` | 平台差异用 `cfg(windows)` / `cfg(target_os="linux")` 隔离；Windows 原有逻辑保留 |
| echo-ui | `src/linux/{window,placement,card_win}.rs` | Wayland 无边框窗口 + Slint 自绘标题栏（拖动、双击最大化、四边/四角缩放、最小化/最大化/关闭）；尺寸/最大化记忆；卡片小窗（无边框、置顶、不抢焦点） |
| echo-ui 共享层 | `main.rs`、`single_instance.rs`、`protocol.rs`、`ipc_client.rs`、`theme.rs`、`fonts.rs`、`card/mod.rs`、`update/{mod,http,page}.rs`、`pages/{home,settings,report/export}.rs`、`ui/{app.slint,components/nav.slint}` | Linux：flock 单实例 + UI socket（`activate` / `open <page>` / `close`）、Unix socket IPC、portal/gsettings 深浅色与减弱动画、系统 CJK 字体回退、zenity 文件/目录选择、`~/.config/autostart` 自启、`xdg-open`、curl 检查更新 |
| GNOME 扩展 | `linux/gnome-extension/echo-focus@local/` | 导出 `org.echo.Focus1` 的 `GetActive()` 与 `ActiveChanged` 信号，只上报 app_id / pid / wm_class / fullscreen，不读窗口标题 |
| 资源 | `assets/tray/{tray,tray-night}.png`、`assets/app-256.png` | 托盘图标与窗口图标（PNG，Linux 原生） |

### 11.2 与原方案的主要差异 / 降级

1. **二进制名**：Linux 为 `echo-daemon` / `echo-ui`（原方案默认项）；Windows 侧安装脚本/CI 仍写 `EchoDaemon.exe` / `Echo.exe`，尚未同步改名。
2. **仪式卡片**：Wayland 不允许客户端定位顶层窗口，也无法设置整窗透明度，所以 Linux 卡片**不做右下角定位、淡入淡出和悬停暂停**；保留无边框/置顶/不抢焦点、8 秒自动收起、点击按钮打开主窗口。卡片内容与点击逻辑与 Windows 共用。
3. **窗口位置**：Wayland 不保存 x/y（写 0 占位，兼容 `ui-state.toml` 结构），只保存逻辑宽高 / DPI / 最大化；位置由合成器决定。
4. **主窗口激活**：`activate` 走 UI socket 让已有进程 `show()` + `focus_window()`；Wayland 下合成器可能拒绝抢焦点（协议限制），属尽力而为。
5. **自动更新**：Linux 只检查新版本（`curl`），`is_installed()` 恒为 false，不下载/安装 Windows 安装包；设置页会提示去 Releases 手动更新。
6. **托盘 / 通知**：SNI + DBusMenu、freedesktop Notifications 已实现并编译通过；实机未逐项点击验证（见 11.4）。
7. **Windows 侧**：所有共享文件改动均保留 `cfg(windows)` 原逻辑，并为 Windows `window.rs` 补齐共用 helper（`sibling_exe` / `window_visible` / `open_url` / `open_dir`）；本机没有 Windows 工具链，**未做 Windows 交叉编译回归验证**。

### 11.3 构建与运行（Ubuntu 26.04 / 本机）

所有 cargo 命令在本机需带 USTC 镜像配置（离线时加 `--offline`）：

```bash
cd /home/walt/Projects/echo
CARGO="cargo --config 'source.crates-io.replace-with=\"ustc\"' --config 'source.ustc.registry=\"sparse+https://mirrors.ustc.edu.cn/crates.io-index/\"'"
eval "$CARGO" build -p echo-daemon -p echo-ui --offline
# 产物：target/debug/echo-daemon、target/debug/echo-ui（两个文件放在同一目录）
```

**首次使用准备（二选一 / 按需）**

1. **键鼠计数权限**（daemon 需要读 `/dev/input/event*`；当前 `walt` 不在 `input` 组）：
   ```bash
   sudo usermod -aG input walt   # 然后注销并重新登录
   ```
   或写 udev uaccess 规则；没有权限时 daemon 仍能记录前台应用时间与总时长，只是键鼠计数为 0，并在日志里给出提示。
2. **GNOME 前台追踪扩展**（已复制并写入自动启用列表，Wayland 需重新登录一次才加载）：
   ```bash
   # 已执行：cp -r linux/gnome-extension/echo-focus@local ~/.local/share/gnome-shell/extensions/
   # 已在 gsettings org.gnome.shell enabled-extensions 里追加 echo-focus@local
   # 重新登录后验证：
   gdbus call --session --dest org.echo.Focus1 --object-path /org/echo/Focus1 \
     --method org.echo.Focus1.GetActive
   ```
   若未自动启用：`gnome-extensions enable echo-focus@local`（需在新会话里执行）。扩展未加载时 daemon 只记录总时长并在日志里提示，不影响其他功能。

**启动**

```bash
# 方式一：界面会自动拉起同目录的 echo-daemon（与 Windows 行为一致）
./target/debug/echo-ui
# 方式二：手动先后台记录程序，再开界面
./target/debug/echo-daemon &
./target/debug/echo-ui
# 退出后台记录程序（同时通知界面退出）：
./target/debug/echo-daemon --quit
# 单实例：第二次运行 echo-ui（可带 echo://open/settings 等 URI）会转发给已有窗口并退出
./target/debug/echo-ui "echo://open/settings"
```

### 11.4 测试与实机冒烟结果

- 单元测试（2026-12-21 本机实测，`--offline`）：
  - `echo-core`：**113 passed**
  - `echo-daemon`：**44 passed**
  - `echo-ui`：**87 passed**，1 ignored（需要联网的 GitHub API 测试）
- 实机冒烟（隔离数据目录 `/tmp/echo-smoke`，真实 Wayland 会话 `wayland-0` + session D-Bus）：
  - daemon 启动正常，生成数据库/日志/缓存，Unix socket 权限 `0600`；
  - IPC `Status`、`GetLiveDelta` 连续 5 轮均在 0 ms 级返回；`echo-daemon --quit` 返回 0 并退出；
  - UI 在 Wayland（GNOME 50.1）创建无边框窗口成功；字体自动回退到 **Noto Sans CJK SC**；
  - UI socket `activate` / `open settings` / `open screen` / `close` 均返回 `ok`；第二次运行 `echo-ui "echo://open/report/weekly"` 立即转发并以 0 退出；
  - 界面关闭时正确写入 `ui-state.toml`（记录宽高/DPI/最大化）；
  - **daemon `--quit` 会通过 UI socket 的 `close` 命令让 UI 保存状态并退出**（两端联动验证通过）。
- 冒烟中发现并修复的 bug：daemon 主循环 `poll(2)` 最初只监听监听 socket，不监听已 `accept` 的客户端连接，导致「连上后立刻发请求」偶发超时（`GetLiveDelta` 8 秒无响应）。已在 `linux/pipe.rs` 增加 `conn_fds()` 并把客户端连接 fd 加入 `poll(2)` 集合，修复后复测通过。
- 尚未实机逐项验证（需桌面交互或重新登录）：托盘菜单点击、通知按钮回调、锁屏/睡眠事件、GNOME 扩展加载后的前台应用归因（当前会话尚未重新登录，日志会提示扩展不可用）、卡片小窗外观。这些模块均已编译通过且有对应单元测试 / 共享逻辑测试。

### 11.5 已知限制与后续待办

- 需要用户重新登录后 GNOME 扩展与 `input` 组权限才生效；`sudo` 在本执行环境中不可用，权限项需用户在终端自行执行一次。
- 未做 `.deb` 打包、`.desktop` 文件、图标主题安装、CI Ubuntu job（按用户要求「先不打包」）。
- Windows 侧安装脚本/CI 的二进制名尚未同步（Linux 用 `echo-daemon` / `echo-ui`）。
- `echo-daemon` 仍有约 28 条 Linux 侧未用代码的 `dead_code` 警告（共享模块里留给 Windows 的接口），不影响构建。


---

## 12. 打包与安装（Ubuntu 26.04）

### 12.1 打包脚本与产物

- 打包脚本：`linux/build-deb.sh`（构建 release 二进制并组装 `.deb`，`--skip-build` 可复用已有 `target/release` 产物；本机离线构建可传 `CARGO_GLOBAL_ARGS` 指向 USTC 镜像）。
- 免 root 用户级安装脚本：`linux/install-user.sh [deb]`，解包 `.deb` 到 `~/.local` 并安装桌面入口、图标、GNOME 扩展，同时把 `echo-focus@local` 写入 `org.gnome.shell enabled-extensions`。
- 桌面入口：`linux/echo.desktop`（`Exec=echo-ui %U`、`Icon=echo`、`StartupWMClass=echo`、声明 `x-scheme-handler/echo`）。
- 图标：`linux/icons/hicolor/{16,24,32,48,64,128,256}/apps/echo.png`，由 `assets/app-256.png` 生成。
- 这次生成的安装包：`dist/echo_0.2.1-1_amd64.deb`（约 10 MB，安装后约 27 MB）。

包内容：

| 路径 | 内容 |
|---|---|
| `/usr/lib/echo/echo-daemon`、`/usr/lib/echo/echo-ui` | release 二进制（放在同一目录，UI 才能找到同目录 daemon） |
| `/usr/bin/echo-daemon`、`/usr/bin/echo-ui` | 指向 `/usr/lib/echo/*` 的符号链接 |
| `/usr/share/applications/echo.desktop` | 应用菜单入口 + `echo://` URI 处理 |
| `/usr/share/icons/hicolor/*/apps/echo.png` | 7 种尺寸图标 |
| `/usr/share/gnome-shell/extensions/echo-focus@local/` | 前台窗口追踪扩展 |
| `/usr/share/doc/echo/` | README、本方案、copyright、changelog |

`Depends` 由 `dpkg-shlibdeps` 计算：`libc6 (>= 2.43), libfontconfig1 (>= 2.12.6), libgcc-s1 (>= 4.2)`（Ubuntu 26.04 基线）；`Recommends: curl, zenity, xdg-utils, gnome-shell`。`postinst`/`postrm` 刷新桌面数据库与图标缓存，并提示重新登录启用扩展、加入 `input` 组。

### 12.2 本机安装结果

执行环境带 `no_new_privs`，`sudo` 不可用，因此本次用 `linux/install-user.sh` 完成**当前用户级安装**（无需 root，已实际可用）：

- 二进制：`~/.local/lib/echo/{echo-ui,echo-daemon}`，命令软链：`~/.local/bin/{echo-ui,echo-daemon}`（`~/.local/bin` 已在 PATH 中）
- 桌面入口：`~/.local/share/applications/echo.desktop`（`Exec` 指向 `/home/walt/.local/lib/echo/echo-ui`，`desktop-file-validate` 通过）
- 图标：`~/.local/share/icons/hicolor/*/apps/echo.png`（已刷新用户图标缓存）
- 扩展：`~/.local/share/gnome-shell/extensions/echo-focus@local/`，已写入 `org.gnome.shell enabled-extensions`

若需要系统级安装（注册到 dpkg 数据库、所有用户可用），在终端执行一次即可：

```bash
sudo apt install /home/walt/Projects/echo/dist/echo_0.2.1-1_amd64.deb
```

> 注意：系统级安装与用户级安装同时存在时，用户目录下的扩展/桌面文件优先；一般二者保留其一即可。

### 12.3 安装后验证

- 通过用户桌面入口 `gtk-launch echo` 在隔离目录与实际 Wayland 会话中启动 release 版：UI 进程与自动拉起的 daemon 均正常运行；daemon IPC `Status` 返回 `{"version":"0.2.1","protocol":1,...}`；`echo-daemon --quit` 能关闭 daemon 并让 UI 写入 `ui-state.toml` 后退出。
- `desktop-file-validate ~/.local/share/applications/echo.desktop` 通过。
- 日志提示了两项待用户操作后生效的能力：`/dev/input/event*` 无权限（需 `sudo usermod -aG input walt` 并重新登录）；GNOME 扩展尚未加载（需重新登录 Wayland 会话）。
- 重新登录后可验证扩展：`gdbus call --session --dest org.echo.Focus1 --object-path /org/echo/Focus1 --method org.echo.Focus1.GetActive`。

### 12.4 启动方式

- 应用菜单中搜索 “Echo” 打开；或终端执行 `echo-ui`（自动拉起同目录 `echo-daemon`）。
- 停止后台记录：`echo-daemon --quit`（同时通知界面保存状态并退出）。
- 数据位置：`~/.local/share/Echo/`（`echo.db`、`logs/`、`ui-state.toml`）。
