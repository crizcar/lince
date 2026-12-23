"""What every desktop test needs: a home folder, lince, checks, memory."""
import os, re, signal, subprocess, sys, time

OUT = os.path.abspath(os.environ.get("OUT", "out"))
LINCE = os.path.abspath(os.environ.get("LINCE", "lince"))
failed = []


def sh(*a, env=None, input=None, timeout=20):
    try:
        r = subprocess.run(a, text=True, capture_output=True, env=env, input=input, timeout=timeout)
    except subprocess.TimeoutExpired:
        print("  too slow:", *a[:2], flush=True)
        return ""
    return r.stdout.strip()


def check(name, ok, detail=""):
    print(("ok    " if ok else "FAIL  ") + name + (f"   [{detail}]" if detail != "" else ""), flush=True)
    if not ok:
        failed.append(name)
    return ok


def until(f, seconds=5, step=0.05):
    end = time.time() + seconds
    while True:
        v = f()
        if v or time.time() > end:
            return v
        time.sleep(step)


def finish():
    print(f"\n{len(failed)} failed: {failed}" if failed else "\nall passed", flush=True)
    sys.exit(bool(failed))


def make_home(base):
    """A home with a few files and one app that leaves a mark when opened."""
    home = os.path.join(base, "home")
    for d in ["Documents/Año nuevo", "Pictures", ".local/share/applications", ".config/lince"]:
        os.makedirs(os.path.join(home, d), exist_ok=True)
    for f in ["Documents/Informe año 2026.odt", "Documents/informe final.pdf", "Documents/Año nuevo/lista.txt",
              "Pictures/informe foto.png", "Documents/" + "informe con un nombre muy largo que no cabe " * 3 + ".md"]:
        open(os.path.join(home, f), "w").close()
    with open(os.path.join(home, ".local/share/applications/probador.desktop"), "w") as f:
        f.write(f"[Desktop Entry]\nType=Application\nName=Probador\nComment=Leaves a mark\nExec=touch {home}/opened\nIcon=probador\n")
    icons = os.path.join(home, ".local/share/icons/hicolor/scalable/apps")
    os.makedirs(icons, exist_ok=True)
    with open(os.path.join(icons, "probador.svg"), "w") as f:
        f.write('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><rect width="48" height="48" rx="10" fill="#7c3aed"/><circle cx="24" cy="24" r="12" fill="#fde047"/></svg>')
    return home


def lince_env(home, env=None):
    e = dict(env or os.environ)
    e.update(HOME=home, LANG="es_CL.UTF-8")
    for k in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "LC_ALL"]:
        e.pop(k, None)
    return e


class Lince:
    def __init__(self, env, *args):
        self.env = env
        self.log = open(f"{OUT}/lince.log", "a")
        self.p = subprocess.Popen([LINCE, *args], env=env, stdout=self.log, stderr=self.log)

    def remote(self, option):
        t = time.time()
        code = subprocess.run([LINCE, option], env=self.env, timeout=10).returncode
        check(f"lince {option} hands over", code == 0, f"{(time.time() - t) * 1000:.0f} ms")

    def memory(self, when):
        v = {}
        with open(f"/proc/{self.p.pid}/smaps_rollup") as f:
            for line in f:
                m = re.match(r"(\w+):\s+(\d+) kB", line)
                if m: v[m[1]] = int(m[2]) / 1024
        priv = v["Private_Dirty"] + v["Private_Clean"]
        print(f"memory {when}: private {priv:.1f} MB (dirty {v['Private_Dirty']:.1f}, clean {v['Private_Clean']:.1f}), "
              f"rss {v['Rss']:.1f}, threads {len(os.listdir(f'/proc/{self.p.pid}/task'))}", flush=True)
        return priv

    def cpu(self):
        with open(f"/proc/{self.p.pid}/stat") as f:
            s = f.read().rsplit(")", 1)[1].split()
        return (int(s[11]) + int(s[12])) / os.sysconf("SC_CLK_TCK")

    def alive(self):
        return self.p.poll() is None

    def end(self):
        self.p.send_signal(signal.SIGTERM)
        try:
            code = self.p.wait(5)
        except subprocess.TimeoutExpired:
            self.p.kill(); code = "killed"
        check("SIGTERM ends it cleanly", code == 0, code)
