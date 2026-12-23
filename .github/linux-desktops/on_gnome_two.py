"""GNOME with two monitors: lince opens on the one with the pointer."""
import subprocess, tempfile, time
from common import *
from gnome import Gnome

g = Gnome()
env = lince_env(make_home(tempfile.mkdtemp()), g.x11_env())
env["XDG_CONFIG_HOME"] = os.path.expanduser("~/.config")
g.keys("esc")  # starts the remote control session
n = "org.gnome.Mutter.RemoteDesktop"
def move(dx, dy): g.call(n, g.rd, n + ".Session", "NotifyPointerMotionRelative", (dx, dy), "(dd)"); time.sleep(0.05)
print("monitors", g.eval("JSON.stringify(Main.layoutManager.monitors.map(m=>[m.x,m.y,m.width,m.height]))"))
l = Lince(env); until(lambda: g.focus().startswith("lince|"), 5); l.remote("--toggle"); time.sleep(0.5)
for _ in range(8): move(-200.0, 0.0)  # to the left edge
for side, step in [("left", 0.0), ("right", 200.0), ("left", -200.0), ("right", 200.0)]:
    for _ in range(8): move(step, 0.0)  # small steps: a long one stops at the edge
    print("pointer", g.eval("global.get_pointer().join()"), "current monitor", g.eval("global.display.get_current_monitor()"))
    l.remote("--toggle")
    until(lambda: g.focus().startswith("lince|"), 3); time.sleep(0.5)
    x = int((g.focus().split("|") + ["0"] * 6)[2])
    want = 300 if side == "left" else 1580
    check(f"on the {side} monitor", x == want, g.focus())
    g.shot(f"two-{side}")
    l.remote("--toggle"); time.sleep(0.5)

# Logging out: the shell goes away, and lince must not stay behind.
sh("pkill", "-KILL", "-x", "gnome-shell")
try: code = l.p.wait(10)
except subprocess.TimeoutExpired: code = "still running"; l.p.kill()
check("lince ends with the session", code == 0, code)
finish()
