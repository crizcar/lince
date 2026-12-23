import os, subprocess, time, sys
from gnome import Gnome, OUT
g = Gnome()
print(subprocess.run(['gnome-shell','--version'],text=True,capture_output=True).stdout)
env = g.x11_env()
print("x11", env["DISPLAY"], env["XAUTHORITY"], "wayland", env["WAYLAND_DISPLAY"])
other = subprocess.Popen(["gnome-text-editor", "--standalone"], env={**env, "GDK_BACKEND": "wayland"})
time.sleep(6)
print("focus with a Wayland window:", g.focus())
home = g.focus().split("|")[0]
g.shot("probe-0")
for mode, kind in [("managed", "UTILITY"), ("override", "UTILITY")]:
    print(f"\n== {mode} {kind}", flush=True)
    log = open(f"{OUT}/probe-{mode}-{kind}.log", "w+")
    p = subprocess.Popen([sys.executable, os.path.dirname(os.path.abspath(__file__)) + "/probe_window.py", mode, kind], stdin=subprocess.PIPE,
                         stdout=log, stderr=subprocess.STDOUT, text=True, env=env)
    time.sleep(1.5)
    for n in range(3):
        g.keys("a")  # the user was typing elsewhere just now
        p.stdin.write("show\n"); p.stdin.flush(); time.sleep(0.7)
        print(f"  show {n}: focus {g.focus()}")
        g.keys("h", "i")
        g.shot(f"probe-{mode}-{kind}-{n}")
        g.activate(home)
        print(f"  after focusing the other window: {g.focus()}")
        time.sleep(0.3)
        p.stdin.write("hide\n"); p.stdin.flush(); time.sleep(0.3)
    p.stdin.close(); p.wait(5)
    log.seek(0); print("  " + log.read().replace("\n", "\n  "), flush=True)

# Through a custom shortcut, like `lince --toggle`: is there an activation token?
print("\n== custom shortcut")
fifo = os.path.abspath(f"{OUT}/fifo"); os.mkfifo(fifo)
hold = os.open(fifo, os.O_RDWR)
log = open(f"{OUT}/probe-shortcut.log", "w+")
probe = subprocess.Popen([sys.executable, os.path.dirname(os.path.abspath(__file__)) + "/probe_window.py", "managed"], stdin=open(fifo), stdout=log, stderr=subprocess.STDOUT, text=True, env=env)
script = os.path.abspath(f"{OUT}/hook.sh")
with open(script, "w") as f:
    f.write(f"#!/bin/sh\nenv | grep -E 'STARTUP|ACTIVATION|DISPLAY|XDG_' > {os.path.abspath(OUT)}/hook.env\necho show > {fifo}\n")
os.chmod(script, 0o755)
base = "org.gnome.settings-daemon.plugins.media-keys"
path = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/lince0/"
def gs(*a): print("  gsettings", a[0], a[2:], subprocess.run(["gsettings", *a], text=True, capture_output=True))
gs("set", base, "custom-keybindings", f"['{path}']")
for k, v in [("name", "lince"), ("command", script), ("binding", "<Control><Alt>space")]:
    gs("set", f"{base}.custom-keybinding:{path}", k, v)
gsd = subprocess.Popen(["/usr/libexec/gsd-media-keys"], env=env)
time.sleep(4)
g.keys("space", hold=("ctrl", "alt"))
time.sleep(1)
print("  focus after the shortcut:", g.focus())
g.keys("h", "i"); g.shot("probe-shortcut"); g.activate(home); time.sleep(0.3)
log.seek(0); print("  " + log.read().replace("\n", "\n  ")); probe.kill(); os.remove(fifo)
p = f"{OUT}/hook.env"
print("  shortcut ran:", os.path.exists(p), "\n", open(p).read() if os.path.exists(p) else "")
gsd.kill(); other.kill()
