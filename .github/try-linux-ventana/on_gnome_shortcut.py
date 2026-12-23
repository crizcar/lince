"""One new GNOME session: does the shortcut work, and if not, why?"""
import subprocess, tempfile, time
from common import *
from gnome import Gnome

g = Gnome()
env = lince_env(make_home(tempfile.mkdtemp()), g.x11_env())
env["XDG_CONFIG_HOME"] = os.path.expanduser("~/.config")
log = open(f"{OUT}/gsd.log", "w")
gsd = subprocess.Popen(["/usr/libexec/gsd-media-keys", "-v"], env={**g.x11_env(), "G_MESSAGES_DEBUG": "media-keys-plugin"}, stdout=log, stderr=log)
time.sleep(2)
l = Lince(env); lince = lambda: g.focus().startswith("lince|")
time.sleep(3)
if lince(): l.remote("--toggle"); time.sleep(1)
ok = 0
for i in range(2):
    g.keys("space", hold=("ctrl", "alt"))
    if until(lince, 2): ok += 1; l.remote("--toggle"); time.sleep(0.4)
if not check("the shortcut works", ok == 2, f"{ok} of 2"):
    print(open(log.name).read()[-2500:])
    print("focus", g.focus(), "mode", g.eval("Main.actionMode"), "overview", g.eval("Main.overview.visible"), "gsd", gsd.poll())
    g.keys("a"); g.keys("space", hold=("ctrl", "alt")); print("  after another key:", until(lince, 2))
    g.shot("failed")
l.end(); subprocess.run([LINCE, "--uninstall-autostart"], env=env, stderr=subprocess.DEVNULL); gsd.kill()
finish()
