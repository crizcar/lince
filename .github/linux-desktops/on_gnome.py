"""lince on GNOME Shell with Wayland, through its real shortcut."""
import subprocess, tempfile, time
from common import *
from gnome import Gnome

g = Gnome()
home = make_home(tempfile.mkdtemp())
env = lince_env(home, g.x11_env())
env["XDG_CONFIG_HOME"] = os.environ.get("XDG_CONFIG_HOME", os.path.expanduser("~/.config"))  # where dconf is
gsd_log = open(f"{OUT}/gsd.log", "w")
gsd = subprocess.Popen(["/usr/libexec/gsd-media-keys", "-v"], env={**g.x11_env(), "G_MESSAGES_DEBUG": "all"}, stdout=gsd_log, stderr=gsd_log)
other = subprocess.Popen(["gnome-text-editor", "--standalone"], env={**g.x11_env(), "GDK_BACKEND": "wayland"}, stderr=subprocess.DEVNULL)


def focus(): return g.focus().split("|")
def is_lince(): return focus()[0] == "lince"
def is_other(): return "Text Editor" in focus()[0]


check("another Wayland window has the focus", until(is_other, 15), focus())
l = Lince(env)
time.sleep(3)
l.memory("at start")
print("shortcuts:", sh("gsettings", "get", "org.gnome.settings-daemon.plugins.media-keys", "custom-keybindings", env=env))

check("the first run shows itself", until(is_lince, 3), focus()); g.shot("0-welcome")
l.remote("--toggle"); check("--toggle hides it", until(lambda: not is_lince(), 3), focus())
for i in range(5):
    l.remote("--toggle")
    ok = until(is_lince, 3)
    f = focus()
    check(f"--toggle shows it with the focus ({i})", ok, f)
    if ok: check(f"centered, a quarter down ({i})", f[1:4] == ["x11", "300", "200"], f)
    g.keys("h", "i")
    if i == 0: g.shot("1-toggle")
    g.activate("Text Editor")
    check(f"another window: it hides ({i})", until(lambda: "lince|" not in g.windows(), 3) and is_other(), focus())

fired = 0
for i in range(5):
    g.keys("space", hold=("ctrl", "alt"))
    if until(is_lince, 4): fired += 1
    else:
        print("  not shown:", focus(), "gsd", gsd.poll()); time.sleep(2); continue
    g.keys("i", "n", "f", "o", "r", "m", "e"); time.sleep(0.5)
    if i == 0: g.shot("2-shortcut-results"); l.memory("with results")
    g.keys("space", hold=("ctrl", "alt"))
    check(f"the shortcut hides it ({i})", until(lambda: not is_lince(), 3), focus())
    time.sleep(0.6)
    check(f"and it stays hidden ({i})", not is_lince(), focus())
check("the shortcut shows it every time", fired == 5, f"{fired} of 5")

g.keys("space", hold=("ctrl", "alt")); until(is_lince, 4)
g.keys("p", "r", "o", "b", "a", "d"); time.sleep(0.6); g.shot("3-app"); g.keys("enter")
check("Enter opens the app", until(lambda: os.path.exists(f"{home}/opened"), 4))
check("the focus goes back", until(is_other, 3), focus())

# Screen search: a list, since labels cannot be put over a Wayland window.
marks = open(f"{OUT}/demo.log", "w+")
def clicked(): return [x.strip() for x in open(marks.name) if x.startswith("CLICKED")]
for kit in ["3", "4"]:
    demo = subprocess.Popen(["/usr/bin/python3", os.path.dirname(os.path.abspath(__file__)) + "/demo_window.py", kit],
                            env={**g.x11_env(), "GDK_BACKEND": "wayland"}, stdout=marks, stderr=marks)
    if not check(f"GTK {kit}: the demo window opens", until(lambda: focus()[0] == "Demo", 10), focus()): continue
    time.sleep(1.5); g.keys("m", hold=("ctrl",))
    if check(f"GTK {kit}: the shortcut lists its buttons", until(is_lince, 6), focus()):
        time.sleep(0.5); g.shot(f"4-list-gtk{kit}")
        g.keys("d", "o", "s"); time.sleep(0.5); g.keys("enter")
        n = int(kit) - 2
        check(f"GTK {kit}: Enter clicks the one chosen", until(lambda: len(clicked()) == n and "Dos" in clicked()[-1], 4), clicked())
    demo.kill(); time.sleep(0.5)

time.sleep(4)
l.memory("at rest, after use")
l.end()
subprocess.run([LINCE, "--uninstall-autostart"], env=env)
left = sh("gsettings", "get", "org.gnome.settings-daemon.plugins.media-keys", "custom-keybindings", env=env)
check("uninstalling removes the shortcuts", "lince" not in left, left)
gsd.kill(); other.kill()
finish()
