# Echo Focus（GNOME Shell 扩展）

Wayland 下普通进程拿不到「当前前台窗口是哪个应用」，Echo 用这个本地扩展补上这一块信息。
扩展只通过会话总线 `org.echo.Focus1`（`/org/echo/Focus1`）暴露：应用 ID、PID、窗口类名、是否全屏，
**不发送窗口标题**。

## 安装

```bash
mkdir -p ~/.local/share/gnome-shell/extensions
cp -r linux/gnome-extension/echo-focus@local ~/.local/share/gnome-shell/extensions/
gnome-extensions enable echo-focus@local
```

Wayland 会话里新装的扩展需要**注销并重新登录**后才会被 GNOME Shell 加载；登录后确认：

```bash
gnome-extensions list --enabled | grep echo-focus
gdbus call --session --dest org.echo.Focus1 --object-path /org/echo/Focus1 \
  --method org.echo.Focus1.GetActive
```

没装扩展时 Echo 仍能运行（键鼠计数、提醒、托盘正常），只是不记录「用了哪些应用」。
