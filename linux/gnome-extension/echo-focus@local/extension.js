// Echo Focus：把当前焦点窗口的应用 ID / PID / 窗口类名 / 是否全屏通过会话总线
// `org.echo.Focus1`（路径 `/org/echo/Focus1`）提供给 echo-daemon。
// 不发送窗口标题、不读取按键，只提供记录前台应用所需的最小信息。

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Shell from 'gi://Shell';

const IFACE_XML = `
<node>
  <interface name="org.echo.Focus1">
    <method name="GetActive">
      <arg type="s" name="app_id" direction="out"/>
      <arg type="u" name="pid" direction="out"/>
      <arg type="s" name="wm_class" direction="out"/>
      <arg type="b" name="fullscreen" direction="out"/>
    </method>
    <signal name="ActiveChanged">
      <arg type="s" name="app_id"/>
      <arg type="u" name="pid"/>
      <arg type="s" name="wm_class"/>
      <arg type="b" name="fullscreen"/>
    </signal>
  </interface>
</node>`;

const DEBOUNCE_MS = 30;

export default class EchoFocusExtension extends Extension {
    enable() {
        this._window = null;
        this._windowSignals = [];
        this._pending = 0;
        this._state = ['', 0, '', false];
        this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE_XML, this);
        this._dbus.export(Gio.DBus.session, '/org/echo/Focus1');
        this._focusId = global.display.connect('focus-window-changed', (_display, win) => {
            this._setWindow(win);
        });
        this._setWindow(global.display.get_focus_window());
    }

    disable() {
        if (this._pending) {
            GLib.source_remove(this._pending);
            this._pending = 0;
        }
        if (this._focusId) {
            global.display.disconnect(this._focusId);
            this._focusId = 0;
        }
        this._disconnectWindow();
        if (this._dbus) {
            this._dbus.unexport();
            this._dbus = null;
        }
    }

    // D-Bus 方法 org.echo.Focus1.GetActive()
    GetActive() {
        const next = this._compute();
        this._state = next;
        return next;
    }

    _disconnectWindow() {
        if (this._window) {
            for (const id of this._windowSignals) {
                try {
                    this._window.disconnect(id);
                } catch (_e) {
                    // 窗口可能已经销毁
                }
            }
        }
        this._windowSignals = [];
        this._window = null;
    }

    _setWindow(win, delay = DEBOUNCE_MS) {
        this._disconnectWindow();
        if (win) {
            this._window = win;
            for (const prop of ['notify::fullscreen', 'notify::wm-class', 'notify::gtk-application-id']) {
                try {
                    this._windowSignals.push(win.connect(prop, () => this._schedule()));
                } catch (_e) {
                    // 某些窗口类型没有这个属性
                }
            }
        }
        this._schedule(delay);
    }

    _schedule(delay = DEBOUNCE_MS) {
        if (this._pending)
            return;
        if (delay <= 0) {
            this._refresh();
            return;
        }
        this._pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, delay, () => {
            this._pending = 0;
            this._refresh();
            return GLib.SOURCE_REMOVE;
        });
    }

    _compute() {
        const win = this._window;
        if (!win)
            return ['', 0, '', false];

        let appId = '';
        try {
            appId = win.get_gtk_application_id?.() ?? '';
        } catch (_e) {
            appId = '';
        }
        if (!appId) {
            try {
                appId = win.get_sandboxed_app_id?.() ?? '';
            } catch (_e) {
                appId = '';
            }
        }
        if (!appId) {
            try {
                const app = Shell.WindowTracker.get_default().get_window_app(win);
                appId = app ? app.get_id() : '';
            } catch (_e) {
                appId = '';
            }
        }
        appId = String(appId || '').replace(/\.desktop$/i, '').toLowerCase();

        let wmClass = '';
        try {
            wmClass = win.get_wm_class?.() ?? '';
        } catch (_e) {
            wmClass = '';
        }
        wmClass = String(wmClass || '').toLowerCase();

        let pid = 0;
        try {
            pid = win.get_pid?.() ?? 0;
        } catch (_e) {
            pid = 0;
        }

        let fullscreen = false;
        try {
            fullscreen = Boolean(win.is_fullscreen?.());
        } catch (_e) {
            fullscreen = false;
        }

        return [appId, pid >>> 0, wmClass, fullscreen];
    }

    _refresh() {
        const next = this._compute();
        const prev = this._state;
        if (next[0] === prev[0] && next[1] === prev[1] &&
            next[2] === prev[2] && next[3] === prev[3])
            return;
        this._state = next;
        this._dbus?.emit_signal('ActiveChanged', new GLib.Variant('(susb)', next));
    }
}
