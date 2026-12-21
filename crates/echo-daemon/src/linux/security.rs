//! Linux 没有 UAC / 提权重启：daemon 永远以当前用户运行。

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn is_elevated() -> bool {
    false
}

/// 启动界面进程（不等待、不继承标准输入输出）。
pub fn spawn_ui(exe: &Path, args: &[&str]) -> io::Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    echo_core::process::spawn_detached(&mut cmd)
}
