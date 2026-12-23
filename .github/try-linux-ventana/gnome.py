"""Drives a headless GNOME Shell: real key presses, focus queries, screenshots."""
import os, subprocess, sys, time
import gi
from gi.repository import Gio, GLib

OUT = os.environ.get("OUT", "out")
KEY = dict(esc=1, enter=28, ctrl=29, alt=56, space=57, shift=42, up=103, down=108,
           a=30, p=25, b=48, c=46, d=32, e=18, f=33, h=35, i=23, l=38, m=50, n=49, o=24,
           r=19, s=31, t=20, x=45, semicolon=39, apostrophe=40, backspace=14)


class Gnome:
    def __init__(self):
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        for _ in range(120):
            try:
                if self.eval("1+1") == "2":
                    break
            except GLib.Error:
                pass
            time.sleep(0.5)
        else:
            sys.exit("GNOME Shell did not start")
        # Touching the shell while it starts leaves it without shortcuts.
        for _ in range(120):
            if self.eval("Main.layoutManager._startingUp") == "false" and self.eval("Main.actionMode") != "0":
                break
            time.sleep(0.25)
        # The overview is open at login; real sessions close it at once.
        for _ in range(40):
            if self.eval("Main.overview.visible") == "false":
                break
            self.eval("Main.overview.hide()")
            time.sleep(0.5)
        time.sleep(1)
        print("shell ready, action mode", self.eval("Main.actionMode"), flush=True)
        self.rd = None

    def call(self, name, path, iface, method, args=None, sig=None):
        v = GLib.Variant(sig, args) if sig else None
        r = self.bus.call_sync(name, path, iface, method, v, None, 0, 15000, None)
        return r.unpack()

    def eval(self, js):
        ok, out = self.call("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell",
                            "Eval", (js,), "(s)")
        if not ok:
            raise RuntimeError(f"Eval failed: {js}: {out}")
        return out

    def focus(self):
        return self.eval("(()=>{let w=global.display.focus_window; if(!w) return 'none';"
                         "let r=w.get_frame_rect(); return [w.get_title(), w.get_client_type()==1?'x11':'wayland',"
                         "r.x,r.y,r.width,r.height].join('|')})()").strip('"')

    def windows(self):
        return self.eval("global.get_window_actors().map(a=>{let w=a.meta_window;let r=w.get_frame_rect();"
                         "return [w.get_title(),r.x,r.y,r.width,r.height,w.is_override_redirect(),a.visible].join('|')}).join('\\n')")

    def activate(self, title):
        self.eval("(()=>{let w=global.get_window_actors().map(a=>a.meta_window).find(w=>(w.get_title()||'').includes("
                  f"'{title}')); if(w) w.activate(global.get_current_time()); return !!w}})()")
        time.sleep(0.5)

    def keys(self, *names, hold=()):
        if self.rd is None:
            n = "org.gnome.Mutter.RemoteDesktop"
            self.rd = self.call(n, "/org/gnome/Mutter/RemoteDesktop", n, "CreateSession")[0]
            self.call(n, self.rd, n + ".Session", "Start")
            time.sleep(0.5)
        n = "org.gnome.Mutter.RemoteDesktop"
        def key(k, down):
            self.call(n, self.rd, n + ".Session", "NotifyKeyboardKeycode", (KEY[k], down), "(ub)")
            time.sleep(0.03)
        for k in hold: key(k, True)
        for k in names:
            key(k, True); key(k, False)
        for k in reversed(hold): key(k, False)
        time.sleep(0.4)

    def shot(self, name):
        path = os.path.abspath(f"{OUT}/{name}.png")
        self.call("org.gnome.Shell.Screenshot", "/org/gnome/Shell/Screenshot",
                  "org.gnome.Shell.Screenshot", "Screenshot", (False, False, path), "(bbs)")

    def x11_env(self):
        env = dict(os.environ)
        env["DISPLAY"] = self.eval("imports.gi.GLib.getenv('DISPLAY')||''").strip('"')
        env["XAUTHORITY"] = self.eval("imports.gi.GLib.getenv('XAUTHORITY')||''").strip('"')
        env["WAYLAND_DISPLAY"] = self.eval("imports.gi.GLib.getenv('WAYLAND_DISPLAY')||''").strip('"')
        return env
