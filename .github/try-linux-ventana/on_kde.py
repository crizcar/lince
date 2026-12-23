"""lince on KWin (Plasma) with Wayland; shortcuts through the real portal."""
import subprocess, tempfile, time
from common import *

home = make_home(tempfile.mkdtemp())
env = lince_env(home)
env["XDG_CONFIG_HOME"] = f"{home}/.config"
term = subprocess.Popen(["foot", "-T", "otra"], stderr=subprocess.DEVNULL)
time.sleep(2)


def windows(): return sh("xdotool", "search", "--onlyvisible", "--name", "^lince$")
def is_lince(): return bool(windows()) and sh("xdotool", "getwindowfocus") == windows()
def bus(*a): return sh("gdbus", "call", "--session", *a)


print("portal:", bus("--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop",
                     "--method", "org.freedesktop.DBus.Properties.Get", "org.freedesktop.portal.GlobalShortcuts", "version"))
l = Lince(env)
check("the first run shows itself with the focus", until(is_lince, 5))
print(sh("xdotool", "getwindowgeometry", windows() or "0"))
sh("import", "-window", windows() or "root", f"{OUT}/0-welcome.png", timeout=8)
l.remote("--toggle"); check("--toggle hides it", until(lambda: not windows(), 3))
for i in range(3):
    l.remote("--toggle"); check(f"--toggle shows it with the focus ({i})", until(is_lince, 3))
    l.remote("--toggle"); check(f"and hides it ({i})", until(lambda: not windows(), 3))
l.remote("--toggle"); until(is_lince, 3)
other = subprocess.Popen(["foot", "-T", "nueva"], stderr=subprocess.DEVNULL)
check("a new window takes the focus: it hides", until(lambda: not windows(), 6))
time.sleep(3)
names = bus("--dest", "org.kde.kglobalaccel", "--object-path", "/kglobalaccel", "--method", "org.kde.KGlobalAccel.allComponents")
print("shortcut components:", names)
def shortcuts(p): return bus("--dest", "org.kde.kglobalaccel", "--object-path", p, "--method", "org.kde.kglobalaccel.Component.shortcutNames")
ours = next((p for p in re.findall(r"'(/component/[^']*)'", names) if "'toggle'" in shortcuts(p)), None)
if check("the portal has our shortcuts", ours, names):
    print(bus("--dest", "org.kde.kglobalaccel", "--object-path", ours, "--method", "org.kde.kglobalaccel.Component.shortcutNames"))
    print("keys:", bus("--dest", "org.kde.kglobalaccel", "--object-path", "/kglobalaccel", "--method", "org.kde.KGlobalAccel.shortcut", "['lince', 'toggle', 'lince', 'x']"))
    for i in range(3):
        bus("--dest", "org.kde.kglobalaccel", "--object-path", ours, "--method", "org.kde.kglobalaccel.Component.invokeShortcut", "toggle")
        check(f"the shortcut shows it ({i})", until(is_lince, 3))
        l.remote("--toggle"); until(lambda: not windows(), 3)
time.sleep(4); l.memory("at rest, after use")
l.end()
subprocess.run([LINCE, "--uninstall-autostart"], env=env)
names = bus("--dest", "org.kde.kglobalaccel", "--object-path", "/kglobalaccel", "--method", "org.kde.KGlobalAccel.allComponents")
check("uninstalling removes the shortcuts", ours and "'toggle'" not in shortcuts(ours), names)
term.kill(); other.kill()
finish()
