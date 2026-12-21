#!/usr/bin/env bash
# Install Echo for the current user without root privileges.
#
# Usage:
#   linux/install-user.sh [path/to/echo_<version>_<arch>.deb]
#
# Files are installed under ${PREFIX:-$HOME/.local}:
#   lib/echo/echo-{ui,daemon}              binaries
#   bin/echo-{ui,daemon}                   symlinks on PATH
#   share/applications/echo.desktop        desktop launcher
#   share/icons/hicolor/.../apps/echo.png  app icons
#   share/gnome-shell/extensions/echo-focus@local/  focus tracking extension
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
UUID="echo-focus@local"

if [ $# -ge 1 ]; then
    DEB="$1"
else
    DEB="$(ls -t "$ROOT"/dist/echo_*.deb 2>/dev/null | head -1 || true)"
    if [ -z "$DEB" ]; then
        echo ">> no package in dist/, building one first"
        if [ -x "$ROOT/target/release/echo-ui" ] && [ -x "$ROOT/target/release/echo-daemon" ]; then
            DEB="$("$ROOT/linux/build-deb.sh" --skip-build)"
        else
            DEB="$("$ROOT/linux/build-deb.sh")"
        fi
    fi
fi
[ -f "$DEB" ] || { echo "error: package not found: $DEB" >&2; exit 1; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
dpkg-deb -x "$DEB" "$TMP"

install -d \
    "$PREFIX/lib/echo" \
    "$PREFIX/bin" \
    "$PREFIX/share/applications" \
    "$PREFIX/share/icons/hicolor" \
    "$PREFIX/share/gnome-shell/extensions/$UUID" \
    "$PREFIX/share/doc/echo"
PREFIX="$(cd "$PREFIX" && pwd)"

install -m755 "$TMP/usr/lib/echo/echo-daemon" "$PREFIX/lib/echo/echo-daemon"
install -m755 "$TMP/usr/lib/echo/echo-ui" "$PREFIX/lib/echo/echo-ui"
ln -sfn ../lib/echo/echo-daemon "$PREFIX/bin/echo-daemon"
ln -sfn ../lib/echo/echo-ui "$PREFIX/bin/echo-ui"

# A per-user launcher must not rely on ~/.local/bin being in the desktop
# session's PATH, so point Exec/TryExec at the installed absolute path.
python3 - "$TMP/usr/share/applications/echo.desktop" \
    "$PREFIX/share/applications/echo.desktop" "$PREFIX/lib/echo/echo-ui" <<'PY'
import sys
src, dst, exe = sys.argv[1:4]
text = open(src, encoding="utf-8").read()
text = text.replace("Exec=echo-ui", f"Exec={exe}", 1)
text = text.replace("TryExec=echo-ui", f"TryExec={exe}", 1)
open(dst, "w", encoding="utf-8").write(text)
PY
chmod 644 "$PREFIX/share/applications/echo.desktop"

cp -a "$TMP/usr/share/icons/hicolor/." "$PREFIX/share/icons/hicolor/"
install -m644 "$TMP/usr/share/gnome-shell/extensions/$UUID/metadata.json" \
    "$PREFIX/share/gnome-shell/extensions/$UUID/metadata.json"
install -m644 "$TMP/usr/share/gnome-shell/extensions/$UUID/extension.js" \
    "$PREFIX/share/gnome-shell/extensions/$UUID/extension.js"
install -m644 "$TMP/usr/share/doc/echo/README.md" "$PREFIX/share/doc/echo/README.md"
install -m644 "$TMP/usr/share/doc/echo/LINUX-PORT.md" "$PREFIX/share/doc/echo/LINUX-PORT.md"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "$PREFIX/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" || true
fi

# Pre-enable the GNOME Shell extension. GNOME only scans new extensions at
# session start, so this takes effect after the next login.
if command -v gsettings >/dev/null 2>&1; then
    python3 - "$UUID" <<'PY' || echo "warning: 未能自动启用 GNOME 扩展；重新登录后请运行: gnome-extensions enable $UUID" >&2
import ast, subprocess, sys
uuid = sys.argv[1]
cur = subprocess.check_output(
    ["gsettings", "get", "org.gnome.shell", "enabled-extensions"],
    text=True, stderr=subprocess.DEVNULL).strip()
items = ast.literal_eval(cur) if cur else []
if uuid not in items:
    items.append(uuid)
    value = "[" + ", ".join(repr(x) for x in items) + "]"
    subprocess.check_call(
        ["gsettings", "set", "org.gnome.shell", "enabled-extensions", value])
PY
fi

echo "Echo 已安装到 $PREFIX"
echo "  启动命令: $PREFIX/bin/echo-ui"
echo "  桌面入口: $PREFIX/share/applications/echo.desktop"
echo "  GNOME 扩展: $PREFIX/share/gnome-shell/extensions/$UUID"
echo "提示：请注销并重新登录一次，让 GNOME 扩展生效；"
echo "      键鼠计数还需执行 sudo usermod -aG input \$USER 并重新登录。"