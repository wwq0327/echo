#!/usr/bin/env bash
# Build a Debian package for Echo on Linux (Ubuntu/Debian x86_64).
#
# Usage:
#   linux/build-deb.sh [--skip-build] [--offline] [--output DIR]
#
# Environment:
#   CARGO_GLOBAL_ARGS   Extra global cargo arguments placed before `build`
#                       (e.g. mirror `--config` options on restricted networks)
#   DEB_VERSION         Override package version (default: Cargo version + "-1")
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_BUILD=0
OFFLINE=0
OUT_DIR="$ROOT/dist"

while [ $# -gt 0 ]; do
    case "$1" in
        --skip-build) SKIP_BUILD=1 ;;
        --offline) OFFLINE=1 ;;
        --output)
            shift
            [ $# -gt 0 ] || { echo "error: --output requires a directory" >&2; exit 2; }
            OUT_DIR="$1"
            ;;
        -h|--help)
            sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            exit 2
            ;;
    esac
    shift
done

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || { echo "error: cannot read version from Cargo.toml" >&2; exit 1; }
DEB_VERSION="${DEB_VERSION:-${VERSION}-1}"
ARCH="$(dpkg --print-architecture)"
PKG="echo"
STAGE="$ROOT/build/deb/${PKG}_${DEB_VERSION}_${ARCH}"

if [ "$SKIP_BUILD" -eq 0 ]; then
    cargo_cmd=(cargo)
    if [ -n "${CARGO_GLOBAL_ARGS:-}" ]; then
        read -r -a extra_args <<< "$CARGO_GLOBAL_ARGS"
        cargo_cmd+=("${extra_args[@]}")
    fi
    build_args=(build --release --locked -p echo-daemon -p echo-ui)
    if [ "$OFFLINE" -eq 1 ]; then
        build_args+=(--offline)
    fi
    echo ">> ${cargo_cmd[*]} ${build_args[*]}"
    (cd "$ROOT" && "${cargo_cmd[@]}" "${build_args[@]}")
fi

for bin in echo-daemon echo-ui; do
    [ -x "$ROOT/target/release/$bin" ] || {
        echo "error: missing $ROOT/target/release/$bin (run without --skip-build)" >&2
        exit 1
    }
done

rm -rf "$STAGE"
install -d \
    "$STAGE/DEBIAN" \
    "$STAGE/usr/bin" \
    "$STAGE/usr/lib/echo" \
    "$STAGE/usr/share/applications" \
    "$STAGE/usr/share/gnome-shell/extensions/echo-focus@local" \
    "$STAGE/usr/share/doc/echo"

# Binaries live in /usr/lib/echo so echo-ui can find its sibling echo-daemon,
# with stable commands exposed in /usr/bin.
install -m755 "$ROOT/target/release/echo-daemon" "$STAGE/usr/lib/echo/echo-daemon"
install -m755 "$ROOT/target/release/echo-ui" "$STAGE/usr/lib/echo/echo-ui"
ln -s ../lib/echo/echo-daemon "$STAGE/usr/bin/echo-daemon"
ln -s ../lib/echo/echo-ui "$STAGE/usr/bin/echo-ui"

# Desktop entry, icons, GNOME Shell focus-tracking extension.
install -m644 "$ROOT/linux/echo.desktop" "$STAGE/usr/share/applications/echo.desktop"
for icon in "$ROOT"/linux/icons/hicolor/*/apps/echo.png; do
    size_dir="$(basename "$(dirname "$(dirname "$icon")")")"
    install -D -m644 "$icon" "$STAGE/usr/share/icons/hicolor/$size_dir/apps/echo.png"
done
install -m644 "$ROOT/linux/gnome-extension/echo-focus@local/metadata.json" \
    "$STAGE/usr/share/gnome-shell/extensions/echo-focus@local/metadata.json"
install -m644 "$ROOT/linux/gnome-extension/echo-focus@local/extension.js" \
    "$STAGE/usr/share/gnome-shell/extensions/echo-focus@local/extension.js"

# Documentation.
install -m644 "$ROOT/README.md" "$STAGE/usr/share/doc/echo/README.md"
install -m644 "$ROOT/docs/LINUX-PORT.md" "$STAGE/usr/share/doc/echo/LINUX-PORT.md"
cat > "$STAGE/usr/share/doc/echo/copyright" <<'EOF'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Echo
Source: https://github.com/wwq0327/echo
Files: *
Copyright: Echo contributors
License: GPL-3.0+
EOF
{
    printf '%s (%s) unstable; urgency=medium\n\n' "$PKG" "$DEB_VERSION"
    printf '  * Linux port package (%s).\n\n' "$VERSION"
    printf ' -- walt <walt@localhost>  %s\n' "$(date -R)"
} | gzip -9n > "$STAGE/usr/share/doc/echo/changelog.Debian.gz"

# Shared library dependencies, with a safe fallback.
DEPENDS="libc6, libgcc-s1"
if command -v dpkg-shlibdeps >/dev/null 2>&1; then
    dep_dir="$(mktemp -d)"
    mkdir -p "$dep_dir/debian"
    printf 'Source: echo\n\nPackage: echo\nArchitecture: any\n' > "$dep_dir/debian/control"
    computed="$(cd "$dep_dir" && dpkg-shlibdeps -O \
        "$ROOT/target/release/echo-ui" "$ROOT/target/release/echo-daemon" 2>/dev/null \
        | sed -n 's/^shlibs:Depends=//p' || true)"
    rm -rf "$dep_dir"
    if [ -n "$computed" ]; then
        DEPENDS="$computed"
    fi
fi

INSTALLED_SIZE="$(du -sk "$STAGE" | cut -f1)"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: $PKG
Version: $DEB_VERSION
Section: utils
Priority: optional
Architecture: $ARCH
Maintainer: walt <walt@localhost>
Installed-Size: $INSTALLED_SIZE
Depends: $DEPENDS
Recommends: curl, zenity, xdg-utils, gnome-shell
Homepage: https://github.com/wwq0327/echo
Description: 数字生活记录与专注统计工具
 Echo 记录前台应用使用时间、键鼠活动与每日/每周报告，
 只统计不记录内容，所有数据保存在本地。
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi

if [ "$1" = "configure" ]; then
    echo ""
    echo "Echo 已安装。"
    echo "  * 请注销并重新登录 GNOME 会话，然后启用前台追踪扩展："
    echo "      gnome-extensions enable echo-focus@local"
    echo "  * 键鼠计数需要读取 /dev/input/event*，请将当前用户加入 input 组："
    echo "      sudo usermod -aG input \$USER"
    echo "    （重新登录后生效；没有该权限时仍可统计屏幕时间）"
    echo ""
fi
EOF

cat > "$STAGE/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
EOF
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"

install -d "$OUT_DIR"
OUT_FILE="$OUT_DIR/${PKG}_${DEB_VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT_FILE" >/dev/null
echo "$OUT_FILE"