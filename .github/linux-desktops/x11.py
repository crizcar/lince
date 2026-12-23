"""lince on an X server: bare, or with the window manager given."""
import os, subprocess, sys, tempfile, time
from common import *

wm = sys.argv[1] if len(sys.argv) > 1 else ""
W, H = 1600, 900
here = os.path.dirname(os.path.abspath(__file__))
desk_log = open(f"{OUT}/desk.log", "w+")
desk = subprocess.Popen(["/usr/bin/python3", f"{here}/fakedesk.py"], stdin=subprocess.PIPE, stdout=desk_log, text=True)
if wm:
    subprocess.Popen([wm], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
if wm: check("the window manager is ready", until(lambda: "0x" in sh("xprop", "-root", "_NET_SUPPORTING_WM_CHECK"), 15))
subprocess.run(["xsetroot", "-solid", "#35507a"])
time.sleep(1.5)
base = tempfile.mkdtemp()
home = make_home(base)
env = lince_env(home)
env.pop("WAYLAND_DISPLAY", None)


def desk_said(word):
    with open(desk_log.name) as f:
        return [l.strip() for l in f if l.startswith(word)]


def key(*k): sh("xdotool", "key", "--clearmodifiers", *k); time.sleep(0.12)
def visible(): return sh("xdotool", "search", "--onlyvisible", "--name", "^lince$")
def focused(): return visible() and sh("xdotool", "getwindowfocus") == visible()
times = []
def shown():
    t = time.time(); ok = bool(until(focused, 3, 0.005)); times.append((time.time() - t) * 1000)
    return ok
def hidden(): return until(lambda: not visible(), 3) is True
def shot(name): time.sleep(0.35); sh("import", "-window", "root", f"{OUT}/{name}.png")
def clip(): return sh("timeout", "3", "xclip", "-selection", "clipboard", "-o")
def query():
    key("ctrl+a", "ctrl+c"); q = clip(); key("End"); return q


l = Lince(env)
check("the tray icon is registered", until(lambda: desk_said("TRAY"), 5), desk_said("TRAY"))
time.sleep(2)
start = l.memory("at start")

check("the first run shows itself", shown()); shot("0-welcome"); l.remote("--toggle"); check("--toggle hides it", hidden())
l.remote("--toggle")
check("--toggle shows it", shown())
geo = dict(p.split("=") for p in sh("xdotool", "getwindowgeometry", "--shell", visible() or "0").splitlines() if "=" in p)
check("centered, a quarter down", (geo.get("X"), geo.get("Y")) == (str((W - 680) // 2), str(H // 4)), geo)
check("it has the focus", until(lambda: sh("xdotool", "getwindowfocus") == visible(), 2))
shot("1-empty-dark")
sh("xdotool", "type", "informe"); time.sleep(0.8)
shot("2-results-dark")
l.memory("with results")
key("Down"); key("Down"); shot("3-third-selected")
sh("setxkbmap", "es"); time.sleep(0.5)
key("ctrl+a"); key("BackSpace"); l.remote("--toggle"); hidden(); l.remote("--toggle"); shown()
key("a", "ntilde", "o", "space", "dead_acute", "a", "dead_diaeresis", "u", "dead_acute", "E", "at")
check("ñ, accents and AltGr", query() == "año áüÉ@", query())
key("Escape")
p = subprocess.Popen(["xclip", "-selection", "clipboard", "-i"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True)
p.communicate("pegado ñandú\nsegunda línea"); time.sleep(0.3)
key("ctrl+v"); time.sleep(0.3)
check("paste", query() == "pegado ñandú", query())
key("Escape"); key("Escape")
check("Escape clears, then hides", hidden())
sh("setxkbmap", "us"); time.sleep(0.5)

key("ctrl+alt+space"); check("the shortcut shows it", shown())
key("ctrl+alt+space"); check("the shortcut hides it", hidden())
sh("xdotool", "key", "Num_Lock"); key("ctrl+alt+space")
check("also with Num Lock", shown()); sh("xdotool", "key", "Num_Lock")
sh("xdotool", "type", "probad"); time.sleep(0.8); shot("4-app")
key("Return")
check("Enter opens the app", until(lambda: os.path.exists(f"{home}/opened"), 4))
check("and hides lince", hidden())
l.remote("--toggle"); shown(); key("ctrl+a"); sh("xdotool", "type", "foto"); time.sleep(0.8)
key("End"); key("ctrl+c")
check("Ctrl+C copies the path", clip() == f"{home}/Pictures/informe foto.png", clip())
check("and hides lince", hidden())

term = subprocess.Popen(["xterm", "-geometry", "60x10+20+20", "-T", "otra"])
until(lambda: sh("xdotool", "search", "--onlyvisible", "--name", "^otra$"), 5)
other = sh("xdotool", "search", "--onlyvisible", "--name", "^otra$").split("\n")[0]
for i in range(3):
    sh("xdotool", "windowfocus", "--sync", other); time.sleep(0.2)
    l.remote("--toggle")
    ok = shown() and until(lambda: sh("xdotool", "getwindowfocus") == visible(), 2)
    check(f"takes the focus from another window ({i})", ok)
    sh("xdotool", "windowfocus", other)
    check(f"hides when it loses the focus ({i})", hidden())
term.kill()

# Mouse: hover and click the first row.
l.remote("--toggle"); shown(); key("ctrl+a"); sh("xdotool", "type", "probad"); time.sleep(0.8)
os.remove(f"{home}/opened")
sh("xdotool", "mousemove", str(W // 2), str(H // 4 + 60 + 8 + 26), "click", "1")
check("a click opens the app", until(lambda: os.path.exists(f"{home}/opened"), 4))

desk.stdin.write("scheme 2\n"); desk.stdin.flush(); time.sleep(0.5)
for dpi in [96, 120, 144, 192]:
    sh("xrdb", "-merge", input=f"Xft.dpi: {dpi}\n")
    l.remote("--toggle"); shown(); key("ctrl+a"); sh("xdotool", "type", "informe"); time.sleep(0.8)
    shot(f"5-light-{dpi}")
    key("ctrl+a"); sh("xdotool", "type", "zzqq"); time.sleep(0.6)
    if dpi == 96: shot("6-no-results")
    l.remote("--toggle"); hidden()
sh("xrdb", "-merge", input="Xft.dpi: 96\n")

# The menu, as a panel uses it.
name = desk_said("TRAY")[-1].split()[1] if desk_said("TRAY") else ":0"
def bus(method, *a, path="/MenuBar"):
    return sh("gdbus", "call", "--session", "--dest", name, "--object-path", path, "--method", method, *a)
t = time.time(); bus("com.canonical.dbusmenu.GetLayout", "0")
check("a malformed call gets an answer", time.time() - t < 5)
layout = bus("com.canonical.dbusmenu.GetLayout", "0", "1", "@as []")
check("the menu has its entries", "Abrir lince" in layout and "Salir" in layout, layout[:300])
props = bus("org.freedesktop.DBus.Properties.GetAll", "org.kde.StatusNotifierItem", path="/StatusNotifierItem")
check("the icon has its properties", "IconPixmap" in props and "ToolTip" in props, len(props))
bus("com.canonical.dbusmenu.Event", "1", "clicked", "<0>", "uint32 0")
check("the menu opens lince", shown())
key("Escape"); key("Escape"); hidden()
bus("com.canonical.dbusmenu.Event", "6", "clicked", "<0>", "uint32 0")
auto = f"{home}/.config/autostart/lince.desktop"
check("start at login on", until(lambda: os.path.exists(auto), 3), open(auto).read() if os.path.exists(auto) else "")
bus("com.canonical.dbusmenu.Event", "6", "clicked", "<0>", "uint32 0")
check("start at login off", until(lambda: not os.path.exists(auto), 3))
print("notifications:", desk_said("NOTIFY"))

print("ms from asking to having the focus:", [round(t) for t in times])

# Screen search: labels over a GTK window, clicked by typing.
demo = subprocess.Popen(["/usr/bin/python3", f"{here}/demo_window.py"], stdout=desk_log, stderr=desk_log, text=True)
if until(lambda: sh("xdotool", "search", "--onlyvisible", "--name", "^Demo$"), 20):
    time.sleep(1.5); sh("xdotool", "windowfocus", "--sync", sh("xdotool", "search", "--onlyvisible", "--name", "^Demo$").split("\n")[0])
    for turn in range(12):
        key("ctrl+m"); time.sleep(2 if turn == 0 else 0.8); turn in (0, 1, 11) and shot(f"7-labels-{turn}")
        # Top to bottom, left to right: "a" is the first button.
        key("a"); time.sleep(0.6)
        check(f"typing a label clicks ({turn})", until(lambda: len(desk_said("CLICKED Uno")) == turn + 1, 3), desk_said("CLICKED"))
    key("ctrl+m"); time.sleep(1.2); key("Escape"); time.sleep(0.3)
    before = len(desk_said("CLICKED")); key("space"); time.sleep(0.3)
    check("Escape takes the labels away and gives the keyboard back", len(desk_said("CLICKED")) == before + 1)
    shot("8-after-labels")
else:
    check("the demo window opens", False)
demo.kill()

time.sleep(4)  # the icon thread ends after 3 s
rest = l.memory("at rest, after use")
check("under 30 MB at rest", rest < 30, f"{rest:.1f}")
c = l.cpu(); time.sleep(5)
check("no CPU at rest", l.cpu() - c < 0.03, f"{l.cpu() - c:.2f} s in 5 s")
second = subprocess.run([LINCE], env=env, timeout=10).returncode
check("a second lince shows the first", second == 0 and shown())
l.end()
# Closing it by command, and closing none.
l = Lince(env)
check("it starts again", until(l.alive, 3))
time.sleep(1.5)
quit = subprocess.run([LINCE, "--quit"], env=env, timeout=10).returncode
check("--quit closes the running one", quit == 0 and until(lambda: not l.alive(), 5))
quit = subprocess.run([LINCE, "--quit"], env=env, timeout=10).returncode
check("--quit without any starts none", quit == 0)
desk.kill()
finish()
