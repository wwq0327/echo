//! Linux 入口与主循环：`poll(2)` 同时等事件队列唤醒 fd、IPC 监听 socket 和 evdev 输入设备；
//! 每 5 秒做一次 `Daemon::tick()`、媒体状态刷新、输入设备重扫与时区偏移检查。

use std::cell::RefCell;
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use echo_core::daytime::TimeZone;
use echo_core::ipc::{self, Response};
use echo_core::model::SysEventKind;
use echo_core::{Db, paths};

use crate::app::Daemon;
use crate::queue::{self, Event};
use crate::win::now_unix;

const TICK_EVERY: Duration = Duration::from_secs(5);

thread_local! {
    static DAEMON: RefCell<Option<Daemon>> = const { RefCell::new(None) };
}

/// 短暂借用 daemon 状态；每次借用前先做 `before_event`（检测挂起）。
fn with_daemon<R>(f: impl FnOnce(&mut Daemon) -> R) -> Option<R> {
    DAEMON.with(|c| {
        let mut g = c.try_borrow_mut().ok()?;
        let d = g.as_mut()?;
        d.before_event(now_unix());
        Some(f(d))
    })
}

pub fn main() {
    if let Ok(dir) = paths::logs_dir() {
        echo_core::log::init(&dir, "daemon");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a.eq_ignore_ascii_case("--quit")) {
        std::process::exit(crate::client::quit_running());
    }
    if let Err(e) = ipc::ensure_runtime_dir() {
        echo_core::log_error!("创建运行时目录失败：{e}");
        std::process::exit(1);
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--replace")) {
        // Linux 没有 UAC：`--replace` 只表示「让已有实例退出后接管」（忽略 /取消 旧参数）
        if crate::client::quit_running() != 0 {
            echo_core::log_warn!("--replace 未能停止原实例");
            std::process::exit(1);
        }
    }
    std::process::exit(run());
}

fn run() -> i32 {
    // 单实例：daemon 全程持有锁文件上的排他 flock；进程退出（含被 kill）时内核自动释放。
    let lock_path = ipc::lock_path_for_current_user("daemon");
    if let Some(dir) = lock_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let lock_file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
    {
        Ok(f) => f,
        Err(e) => {
            echo_core::log_error!("打开单实例锁文件失败（{}）：{e}", lock_path.display());
            return 1;
        }
    };
    if !crate::client::try_lock_exclusive(&lock_file) {
        echo_core::log_info!("已有实例在运行，退出");
        return 0;
    }
    echo_core::log_info!("echo-daemon {} 启动（Linux）", env!("CARGO_PKG_VERSION"));

    if let Err(e) = paths::ensure_dirs() {
        echo_core::log_error!("创建数据目录失败：{e}");
        return 1;
    }
    let (Ok(db_path), Ok(config_path)) = (paths::db_path(), paths::config_path()) else {
        return 1;
    };
    let config = echo_core::config::Config::load_or_default(&config_path);
    let db = match Db::open(&db_path) {
        Ok(db) => db,
        Err(e) => {
            echo_core::log_error!("打开数据库失败：{e}");
            return 1;
        }
    };

    let wake_fd = queue::init();
    if wake_fd.is_none() {
        echo_core::log_warn!("初始化事件队列失败，后台事件将无法送达主循环");
    }
    DAEMON.with(|c| {
        *c.borrow_mut() = Some(Daemon::new(Default::default(), db, config, config_path));
    });
    with_daemon(|d| d.start());

    message_loop(wake_fd);

    with_daemon(|d| {
        d.shutdown(SysEventKind::DaemonStop);
        if let Some(pipe) = d.pipe.as_mut() {
            pipe.cleanup();
        }
    });
    DAEMON.with(|c| c.borrow_mut().take());
    let _ = &lock_file; // 持有到退出
    0
}

#[derive(Clone, Copy)]
enum Slot {
    Wake,
    Pipe,
    Input(usize),
}

fn message_loop(wake_fd: Option<RawFd>) {
    let mut next_tick = Instant::now() + TICK_EVERY;
    let mut last_offset: Option<i32> = with_daemon(|d| d.tz.offset_at(now_unix()));
    loop {
        let mut fds: Vec<libc::pollfd> = Vec::new();
        let mut slots: Vec<Slot> = Vec::new();
        if let Some(fd) = wake_fd {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            slots.push(Slot::Wake);
        }
        if let Some((listener_fd, conn_fds)) = with_daemon(|d| {
            d.pipe
                .as_ref()
                .map(|p| (p.listener_fd(), p.conn_fds()))
        })
        .flatten()
        {
            fds.push(libc::pollfd {
                fd: listener_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            slots.push(Slot::Pipe);
            // 已 accept 但请求还没到的连接：等它可读，避免「连上后马上发请求」时的竞态
            for fd in conn_fds {
                fds.push(libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                slots.push(Slot::Pipe);
            }
        }
        let input_fds = with_daemon(|d| d.input.fds()).unwrap_or_default();
        for (idx, fd) in input_fds.into_iter().enumerate() {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            slots.push(Slot::Input(idx));
        }

        let wait = next_tick.saturating_duration_since(Instant::now());
        let timeout_ms = wait.as_millis().min(1_000) as i32;
        // SAFETY: fds 在本次调用期间有效且长度如实传入；timeout_ms 合法
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            echo_core::log_error!("poll 失败：{err}");
            break;
        }

        let mut quit = false;
        if n > 0 {
            for (pfd, slot) in fds.iter().zip(slots.iter()) {
                if pfd.revents == 0 {
                    continue;
                }
                match *slot {
                    Slot::Wake => {
                        queue::drain_wake();
                        while let Some(ev) = queue::try_recv() {
                            if dispatch(ev) {
                                quit = true;
                                break;
                            }
                        }
                    }
                    Slot::Pipe => {
                        if pump_pipe() {
                            quit = true;
                        }
                    }
                    Slot::Input(idx) => {
                        with_daemon(|d| {
                            let Daemon {
                                input,
                                rec,
                                tz,
                                config,
                                ..
                            } = d;
                            let now = now_unix();
                            let idle_secs = i64::from(config.record.idle_secs());
                            input.read_fd(idx, rec, tz, now, idle_secs);
                        });
                    }
                }
                if quit {
                    break;
                }
            }
        }
        if quit {
            break;
        }

        if Instant::now() >= next_tick {
            next_tick = Instant::now() + TICK_EVERY;
            let now = now_unix();
            let offset = with_daemon(|d| d.tz.offset_at(now));
            if offset != last_offset {
                last_offset = offset;
                with_daemon(|d| d.on_time_change());
            }
            // 输入设备热插拔 / 权限恢复：重新扫描 `/dev/input/event*`
            with_daemon(|d| d.input.rescan(now));
            with_daemon(|d| d.tick());
        }
    }
}

fn dispatch(ev: Event) -> bool {
    match ev {
        Event::Focus(info) => {
            with_daemon(|d| d.apply_focus(info));
            false
        }
        Event::Lock => {
            with_daemon(|d| d.handle_lock());
            false
        }
        Event::Unlock => {
            with_daemon(|d| d.handle_unlock());
            false
        }
        Event::Suspend => {
            with_daemon(|d| d.handle_suspend());
            false
        }
        Event::Resume => {
            with_daemon(|d| d.handle_resume());
            false
        }
        Event::ToastAction { id, key } => {
            with_daemon(|d| d.handle_toast_action(id, &key)).unwrap_or(false)
        }
        Event::TrayCommand(cmd) => {
            if cmd == 0 || cmd == crate::tray::CMD_ELEVATE {
                return false;
            }
            with_daemon(|d| d.on_menu(cmd)).unwrap_or(false)
        }
    }
}

/// 处理 IPC socket 上就绪的请求；返回 `true` 表示收到 Quit、主循环应退出。
fn pump_pipe() -> bool {
    let Some(items) = with_daemon(|d| d.pipe.as_mut().map(|p| p.poll_ready())).flatten() else {
        return false;
    };
    for (id, req) in items {
        let (resp, quit) = with_daemon(|d| match req {
            Ok(req) => d.handle_request(req),
            Err(message) => (Response::Error { message }, false),
        })
        .unwrap_or_else(|| {
            (
                Response::Error {
                    message: "daemon 忙".into(),
                },
                false,
            )
        });
        let line = resp.to_line();
        if quit {
            with_daemon(|d| {
                if let Some(p) = d.pipe.as_mut() {
                    p.reply_blocking(id, line);
                }
            });
            return true;
        }
        with_daemon(|d| {
            if let Some(p) = d.pipe.as_mut() {
                p.reply(id, line);
            }
        });
    }
    false
}

// 让 `AsRawFd` 导入在只使用 RawFd 的构建里不报警告（某些平台 lint 配置下）。
#[allow(dead_code)]
fn _fd_of(file: &std::fs::File) -> RawFd {
    file.as_raw_fd()
}
