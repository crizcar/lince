"""Throwaway X11 window that behaves like the launcher would. Commands on stdin."""
import os, select, sys
from Xlib import X, Xatom, display, protocol
from Xlib.protocol import event

mode = sys.argv[1]  # managed | override
d = display.Display()
s = d.screen()
at = d.intern_atom
W, H = 680, 300
x, y = (s.width_in_pixels - W) // 2, s.height_in_pixels // 4
w = s.root.create_window(x, y, W, H, 0, s.root_depth, X.InputOutput, X.CopyFromParent,
    background_pixel=0x3355aa, override_redirect=(mode == "override"),
    event_mask=X.KeyPressMask | X.FocusChangeMask | X.StructureNotifyMask | X.ExposureMask)
w.set_wm_name("probe-" + mode)
w.set_wm_class("probe", "probe")
w.set_wm_normal_hints(flags=1 | 2 | 4 | 8, min_width=W, min_height=H)  # US/P position+size
w.set_wm_hints(flags=1, input=1)
w.change_property(at("_MOTIF_WM_HINTS"), at("_MOTIF_WM_HINTS"), 32, [2, 0, 0, 0, 0])
w.change_property(at("_NET_WM_WINDOW_TYPE"), Xatom.ATOM, 32, [at("_NET_WM_WINDOW_TYPE_" + (sys.argv[2] if len(sys.argv) > 2 else "UTILITY"))])
w.change_property(at("_NET_WM_STATE"), Xatom.ATOM, 32, [at("_NET_WM_STATE_ABOVE"), at("_NET_WM_STATE_SKIP_TASKBAR")])
d.flush()

def say(*a): print(mode, *a, flush=True)

def show(token):
    if token:
        w.change_property(at("_NET_STARTUP_ID"), at("UTF8_STRING"), 8, token.encode())
    w.configure(x=x, y=y); w.map()
    if mode == "override":
        w.set_input_focus(X.RevertToParent, X.CurrentTime)
    else:
        ev = event.ClientMessage(window=w, client_type=at("_NET_ACTIVE_WINDOW"), data=(32, [2, 0, 0, 0, 0]))
        s.root.send_event(ev, event_mask=X.SubstructureRedirectMask | X.SubstructureNotifyMask)
    d.flush()

while True:
    while d.pending_events():
        e = d.next_event()
        if e.type == X.KeyPress: say("KEY", d.keycode_to_keysym(e.detail, 0), "state", e.state)
        elif e.type == X.FocusIn: say("FOCUSIN", e.mode, e.detail)
        elif e.type == X.FocusOut:
            say("FOCUSOUT", e.mode, e.detail)
            if e.mode in (0, 3): w.unmap(); d.flush(); say("HIDDEN")
        elif e.type == X.MapNotify: say("MAPPED")
        elif e.type == X.ConfigureNotify: say("AT", e.x, e.y, e.width, e.height)
    r, _, _ = select.select([d, sys.stdin], [], [], 1)
    if sys.stdin in r:
        line = sys.stdin.readline()
        if not line: break
        cmd, _, arg = line.strip().partition(" ")
        if cmd == "show": show(arg)
        elif cmd == "hide": w.unmap(); d.flush()
