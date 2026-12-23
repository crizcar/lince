"""lince on Sway without a screen."""
import json, subprocess, tempfile, time
from common import *

home = make_home(tempfile.mkdtemp())
env = lince_env(home)
term = subprocess.Popen(["foot", "-T", "otra"], stderr=subprocess.DEVNULL)


def tree():
    return json.loads(sh("swaymsg", "-t", "get_tree") or "{}")
def walk(n):
    yield n
    for c in n.get("nodes", []) + n.get("floating_nodes", []): yield from walk(c)
def focused(): return next((n for n in walk(tree()) if n.get("focused")), {})
def is_lince(): return focused().get("name") == "lince"


check("a Wayland window has the focus", until(lambda: focused().get("name") == "otra", 10), focused().get("name"))
l = Lince(env); time.sleep(3)
l.memory("at start")
check("the first run shows itself", until(is_lince, 3)); l.remote("--toggle"); time.sleep(0.5)
for i in range(3):
    l.remote("--toggle")
    ok = until(is_lince, 3)
    check(f"--toggle shows it with the focus ({i})", ok, focused().get("name"))
    if ok: print("  at", focused()["rect"], "floating", focused().get("type"))
    sh("wtype", "informe"); time.sleep(0.8)
    if i == 0: sh("grim", f"{OUT}/1-toggle.png")
    sh("swaymsg", '[title="otra"]', "focus")
    check(f"another window: it hides ({i})", until(lambda: not any(n.get("name") == "lince" for n in walk(tree())), 3))
fired = 0
for i in range(3):
    sh("wtype", "-M", "ctrl", "-M", "alt", "-k", "space", "-m", "alt", "-m", "ctrl")
    if until(is_lince, 3): fired += 1; l.remote("--toggle"); time.sleep(0.3)
check("the shortcut shows it", fired == 3, f"{fired} of 3")
time.sleep(4); l.memory("at rest, after use")
l.end(); term.kill()
finish()
