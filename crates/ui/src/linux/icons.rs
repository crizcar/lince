//! Icons of apps, files and folders, from the user's icon theme.
//! <https://specifications.freedesktop.org/icon-theme-spec/latest/>
//!
//! What is read from disk to find them is kept between icons and dropped by
//! [`release`].

use std::env;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use resvg::usvg;
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

use crate::icons::Pixels;

/// Larger files are not icons.
const MAX_FILE: u64 = 8 * 1024 * 1024;
/// Largest side of a PNG.
const MAX_SIDE: u32 = 2048;
/// Drawing an SVG is recursive; only the part in use takes memory.
const SVG_STACK: usize = 4 * 1024 * 1024;

struct State {
    /// Set by [`set_theme`]; otherwise what the toolkits' settings say.
    chosen: Option<String>,
    themes: Option<Themes>,
}

static STATE: Mutex<State> = Mutex::new(State {
    chosen: None,
    themes: None,
});

/// The icon for `key`, the path of a `.desktop` file, another file or a
/// folder, in a square of `size` pixels.
pub(crate) fn load(key: &str, size: u32) -> Option<Pixels> {
    if size == 0 || size > MAX_SIDE {
        return None;
    }
    let names = names_for(Path::new(key));
    let mut state = STATE.lock();
    let State { chosen, themes } = &mut *state;
    let themes = themes.get_or_insert_with(|| Themes::load(chosen.as_deref()));
    names
        .iter()
        .find_map(|name| draw(&themes.find(name, size)?, size))
}

/// The name of the icon theme, as the desktop's settings give it.
pub(crate) fn set_theme(name: &str) {
    let mut state = STATE.lock();
    if state.chosen.as_deref() != Some(name) {
        state.chosen = Some(name.to_string());
        state.themes = None;
    }
}

/// Free what is kept to find icons; the next one reads it again.
pub(crate) fn release() {
    STATE.lock().themes = None;
}

/// Icon names (or paths) to try for a file, best first.
fn names_for(path: &Path) -> Vec<String> {
    let own = |names: &[&str]| names.iter().map(|s| s.to_string()).collect();
    let Ok(meta) = fs::metadata(path) else {
        return own(&["text-x-generic"]);
    };
    if meta.is_dir() {
        return own(&["folder", "inode-directory"]);
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".desktop") {
        let mut out: Vec<String> = desktop_icon(path).into_iter().collect();
        out.extend(own(&["application-x-executable"]));
        return out;
    }
    let mut out = mime_dirs()
        .iter()
        .find_map(|d| mime_names(d, &name.to_lowercase()))
        .unwrap_or_default();
    if out.is_empty() && meta.permissions().mode() & 0o111 != 0 {
        out.push("application-x-executable".into());
    }
    out.push("text-x-generic".into());
    out
}

fn read(path: &Path) -> Option<Vec<u8>> {
    // Opening a pipe would wait forever.
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let mut out = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_FILE)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

fn read_text(path: &Path) -> Option<String> {
    Some(String::from_utf8_lossy(&read(path)?).into_owned())
}

/// The value of `key` in group `[group]`.
fn ini_value<'a>(text: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(g) = line.strip_prefix('[') {
            inside = g.strip_suffix(']') == Some(group);
        } else if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim_end() == key
        {
            return Some(v.trim_start()).filter(|v| !v.is_empty());
        }
    }
    None
}

fn desktop_icon(path: &Path) -> Option<String> {
    let text = read_text(path)?;
    Some(ini_value(&text, "Desktop Entry", "Icon")?.replace("\\s", " "))
}

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn data_dirs() -> Vec<PathBuf> {
    let home = home();
    let mut out = vec![
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share")),
    ];
    let system = env::var_os("XDG_DATA_DIRS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    out.extend(env::split_paths(&system).filter(|p| p.is_absolute()));
    out.push(home.join(".local/share/flatpak/exports/share"));
    out.push("/var/lib/flatpak/exports/share".into());
    out.push("/var/lib/snapd/desktop".into());
    let mut seen: Vec<PathBuf> = Vec::new();
    out.retain(|p| {
        let new = !seen.contains(p);
        seen.push(p.clone());
        new
    });
    out
}

fn mime_dirs() -> Vec<PathBuf> {
    data_dirs().iter().map(|d| d.join("mime")).collect()
}

/// Icon names for the type of a file called `name` (lowercase), according to
/// the shared MIME database in `dir`.
fn mime_names(dir: &Path, name: &str) -> Option<Vec<String>> {
    let globs = read_text(&dir.join("globs2"))?;
    // Lines are `weight:type:pattern`, by descending weight. Of the patterns
    // `*.ext` that match, the longest says most (`*.tar.gz`).
    let mut best: Option<(&str, usize)> = None;
    for line in globs.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(_), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let pattern = pattern.split(':').next().unwrap_or(pattern);
        let matches = match pattern.strip_prefix('*') {
            Some(end) => !end.contains(['*', '[', '?']) && name.ends_with(end),
            None => pattern == name,
        };
        if matches && best.is_none_or(|(_, len)| pattern.len() > len) {
            best = Some((mime, pattern.len()));
        }
    }
    let mime = best?.0;
    let mut out = vec![mime.replace('/', "-")];
    if let Some(text) = read_text(&dir.join("generic-icons"))
        && let Some(icon) = text
            .lines()
            .find_map(|l| l.strip_prefix(mime)?.strip_prefix(':'))
    {
        out.push(icon.to_string());
    }
    if let Some((media, _)) = mime.split_once('/') {
        out.push(format!("{media}-x-generic"));
    }
    Some(out)
}

/// A folder of a theme: which sizes it is for.
#[derive(Debug, PartialEq, Eq)]
struct Dir {
    /// `apps/48`, relative to the theme.
    path: String,
    /// In pixels, scale included.
    min: u32,
    max: u32,
}

impl Dir {
    /// How far its icons are from `size`. Enlarging looks worse than reducing.
    fn distance(&self, size: u32) -> u32 {
        if size < self.min {
            self.min - size
        } else {
            size.saturating_sub(self.max).saturating_mul(4)
        }
    }
}

struct Theme {
    /// Where it is; one theme can be spread over several folders.
    roots: Vec<PathBuf>,
    dirs: Vec<Dir>,
}

struct Themes {
    list: Vec<Theme>,
    /// Folders with loose icons.
    loose: Vec<PathBuf>,
}

impl Themes {
    fn load(chosen: Option<&str>) -> Themes {
        let name = match chosen {
            Some(name) => name.to_string(),
            None => theme_from_settings(),
        };
        let mut bases = vec![home().join(".icons")];
        bases.extend(data_dirs().iter().map(|d| d.join("icons")));
        let mut loose = bases.clone();
        loose.push("/usr/share/pixmaps".into());
        Themes {
            list: chain(&bases, &name),
            loose,
        }
    }

    /// The file for icon `name`, which can also be a path.
    fn find(&self, name: &str, size: u32) -> Option<PathBuf> {
        if name.starts_with('/') {
            return Some(name.into());
        }
        // Some entries give a file name, against the specification.
        let name = [".png", ".svg", ".xpm"]
            .iter()
            .find_map(|e| name.strip_suffix(e))
            .unwrap_or(name);
        if name.is_empty() || name.contains('/') {
            return None;
        }
        for theme in &self.list {
            let mut dirs: Vec<&Dir> = theme.dirs.iter().collect();
            dirs.sort_by_key(|d| d.distance(size));
            for dir in dirs {
                for root in &theme.roots {
                    if let Some(file) = with_extension(&root.join(&dir.path), name) {
                        return Some(file);
                    }
                }
            }
        }
        self.loose.iter().find_map(|d| with_extension(d, name))
    }
}

fn with_extension(dir: &Path, name: &str) -> Option<PathBuf> {
    ["png", "svg", "svgz"]
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|f| f.is_file())
}

/// `name`, the themes it inherits from, `hicolor` (where apps put their
/// icons) and then the common ones, for what the others lack.
fn chain(bases: &[PathBuf], name: &str) -> Vec<Theme> {
    let mut names = vec![name.to_string()];
    let mut out = Vec::new();
    let mut at = 0;
    let mut ended = false;
    // Themes that inherit in circles are listed once.
    while at < names.len() && at < 32 {
        let (theme, parents) = read_theme(bases, &names[at]);
        out.extend(theme);
        for p in parents {
            // Always the last one.
            if p != "hicolor" && !names.contains(&p) {
                names.push(p);
            }
        }
        at += 1;
        if at == names.len() && !ended {
            ended = true;
            for last in ["hicolor", "Adwaita", "breeze"] {
                if !names.iter().any(|n| n == last) {
                    names.push(last.into());
                }
            }
        }
    }
    out
}

/// A theme and the names of those it inherits from.
fn read_theme(bases: &[PathBuf], name: &str) -> (Option<Theme>, Vec<String>) {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return (None, Vec::new());
    }
    let roots: Vec<PathBuf> = bases
        .iter()
        .map(|b| b.join(name))
        .filter(|r| r.is_dir())
        .collect();
    if roots.is_empty() {
        return (None, Vec::new());
    }
    let index = roots.iter().find_map(|r| read_text(&r.join("index.theme")));
    let (dirs, parents) = match index {
        Some(text) => parse_index(&text),
        // Without the package that brings its index, apps still use it.
        None if name == "hicolor" => (usual_dirs(), Vec::new()),
        None => return (None, Vec::new()),
    };
    (Some(Theme { roots, dirs }), parents)
}

fn usual_dirs() -> Vec<Dir> {
    let mut out: Vec<Dir> = [16, 22, 24, 32, 48, 64, 96, 128, 192, 256, 512]
        .into_iter()
        .map(|n| Dir {
            path: format!("{n}x{n}/apps"),
            min: n,
            max: n,
        })
        .collect();
    out.push(Dir {
        path: "scalable/apps".into(),
        min: 1,
        max: MAX_SIDE,
    });
    out
}

fn parse_index(text: &str) -> (Vec<Dir>, Vec<String>) {
    let mut dirs = Vec::new();
    let mut parents = Vec::new();
    let mut group = "";
    // Size, scale, minimum, maximum, threshold, type.
    let mut v = (0u32, 1u32, 0u32, 0u32, 2u32, "Threshold");
    let mut finish = |group: &str, v: (u32, u32, u32, u32, u32, &str)| {
        let (size, scale, min, max, threshold, kind) = v;
        // The group with the theme's own keys has no size.
        if size == 0 || group.starts_with('/') || group.split('/').any(|p| p == "..") {
            return;
        }
        let or = |n: u32| if n == 0 { size } else { n };
        let (min, max) = match kind {
            "Fixed" => (size, size),
            "Scalable" => (or(min), or(max)),
            _ => (size.saturating_sub(threshold), size + threshold.min(size)),
        };
        dirs.push(Dir {
            path: group.to_string(),
            min: min.saturating_mul(scale),
            max: max.saturating_mul(scale),
        });
    };
    for line in text.lines().map(str::trim) {
        if let Some(g) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            finish(group, v);
            group = g;
            v = (0, 1, 0, 0, 2, "Threshold");
        } else if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            let n = value.parse().unwrap_or(0).min(4096);
            match key.trim() {
                "Inherits" if group == "Icon Theme" => {
                    parents = value.split(',').map(|s| s.trim().to_string()).collect();
                }
                "Size" => v.0 = n,
                "Scale" => v.1 = n.max(1),
                "MinSize" => v.2 = n,
                "MaxSize" => v.3 = n,
                "Threshold" => v.4 = n,
                "Type" => v.5 = value,
                _ => {}
            }
        }
    }
    finish(group, v);
    (dirs, parents)
}

/// The theme set for KDE or GTK apps, in the files they keep it in.
fn theme_from_settings() -> String {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".config"));
    let kde = env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"));
    let get = |file: &str, group: &str, key: &str| {
        let text = read_text(&config.join(file))?;
        Some(ini_value(&text, group, key)?.to_string())
    };
    let from_kde = || get("kdeglobals", "Icons", "Theme");
    let from_gtk = || {
        ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"]
            .into_iter()
            .find_map(|f| get(f, "Settings", "gtk-icon-theme-name"))
    };
    if kde {
        from_kde().unwrap_or_else(|| "breeze".into())
    } else {
        from_gtk().unwrap_or_else(|| "Adwaita".into())
    }
}

/// Draw an icon file into a square of `size` pixels, keeping its proportions.
fn draw(file: &Path, size: u32) -> Option<Pixels> {
    let data = read(file)?;
    let map = if data.starts_with(b"\x89PNG") {
        draw_png(&data, size)?
    } else {
        std::thread::Builder::new()
            .name("lince-svg".into())
            .stack_size(SVG_STACK)
            .spawn(move || draw_svg(&data, size))
            .ok()?
            .join()
            .ok()??
    };
    let mut data = map.take();
    for p in data.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Pixels {
        width: size,
        height: size,
        data,
    })
}

/// Scale and offsets that center `w` x `h` in a square of `size`.
fn fit(w: f32, h: f32, size: u32) -> Option<Transform> {
    let size = size as f32;
    let scale = size / w.max(h);
    (scale.is_finite() && scale > 0.0).then(|| {
        Transform::from_row(
            scale,
            0.0,
            0.0,
            scale,
            (size - w * scale) / 2.0,
            (size - h * scale) / 2.0,
        )
    })
}

fn draw_png(data: &[u8], size: u32) -> Option<Pixmap> {
    // Width and height are at a fixed place: check them before decoding.
    let side = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    if side(16)? > MAX_SIDE || side(20)? > MAX_SIDE {
        return None;
    }
    let mut map = Pixmap::decode_png(data).ok()?;
    if map.width() == size && map.height() == size {
        return Some(map);
    }
    while map.width().min(map.height()) >= size * 2 {
        map = halve(&map)?;
    }
    let mut out = Pixmap::new(size, size)?;
    let paint = PixmapPaint {
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    let place = fit(map.width() as f32, map.height() as f32, size)?;
    out.draw_pixmap(0, 0, map.as_ref(), &paint, place, None);
    Some(out)
}

/// Half the size, each pixel the average of four.
fn halve(map: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (map.width() / 2, map.height() / 2);
    let mut out = Pixmap::new(w, h)?;
    let row = map.width() as usize * 4;
    let src = map.data();
    for (i, p) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % w as usize, i / w as usize);
        let at = y * 2 * row + x * 8;
        for (c, v) in p.iter_mut().enumerate() {
            let sum: u32 = [at, at + 4, at + row, at + row + 4]
                .iter()
                .map(|a| u32::from(src[a + c]))
                .sum();
            *v = ((sum + 2) / 4) as u8;
        }
    }
    Some(out)
}

fn draw_svg(data: &[u8], size: u32) -> Option<Pixmap> {
    let mut resolvers = usvg::Resolvers::default();
    // An icon has no business reading other files.
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &resolvers).ok()?;
    let place = fit(tree.size().width(), tree.size().height(), size)?;
    let mut out = Pixmap::new(size, size)?;
    resvg::render(&tree, place, &mut out.as_mut());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(tag: &str) -> Temp {
            let dir = env::temp_dir().join(format!("lince-icons-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
        fn write(&self, path: &str, data: impl AsRef<[u8]>) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            path
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const RED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
        <rect width="10" height="10" fill="#ff0000"/></svg>"##;

    fn png(side: u32) -> Vec<u8> {
        let mut map = Pixmap::new(side, side).unwrap();
        map.fill(tiny_skia::Color::from_rgba8(0, 0, 255, 255));
        map.encode_png().unwrap()
    }

    #[test]
    fn png_and_svg_become_bgra_of_the_size_asked() {
        let t = Temp::new("draw");
        let svg = t.write("a.svg", RED);
        let got = draw(&svg, 32).unwrap();
        assert_eq!((got.width, got.height, got.data.len()), (32, 32, 4096));
        assert_eq!(got.data[..4], [0, 0, 255, 255], "red, blue first");
        for side in [16, 32, 48, 300] {
            let got = draw(&t.write("b.png", png(side)), 32).unwrap();
            assert_eq!(got.data.len(), 4096);
            let mid = (16 * 32 + 16) * 4;
            assert_eq!(got.data[mid..mid + 4], [255, 0, 0, 255], "from {side}");
        }
        // Wide icons are centered, not stretched.
        let wide = t.write("c.svg", RED.replace("height=\"10\">", "height=\"5\">"));
        let got = draw(&wide, 32).unwrap();
        assert_eq!(got.data[..4], [0, 0, 0, 0]);
        assert_eq!(got.data[16 * 32 * 4 + 2], 255);
    }

    #[test]
    fn bad_files_are_no_icon() {
        let t = Temp::new("bad");
        assert!(draw(&t.write("a.svg", "<svg"), 32).is_none());
        assert!(draw(&t.write("b.png", &png(16)[..40]), 32).is_none());
        assert!(draw(&t.write("c.png", b"\x89PNG"), 32).is_none());
        // Claims to be 65535 pixels wide.
        let mut huge = png(16);
        huge[16..20].copy_from_slice(&65535u32.to_be_bytes());
        assert!(draw(&t.write("d.png", huge), 32).is_none());
        assert!(draw(&t.0.join("missing"), 32).is_none());
        assert!(draw(&t.0, 32).is_none());
    }

    #[test]
    fn svg_cannot_read_other_files() {
        let t = Temp::new("href");
        let other = t.write("other.svg", RED);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
            <image width="10" height="10" href="{}"/></svg>"#,
            other.display()
        );
        let got = draw(&t.write("a.svg", svg), 8).unwrap();
        assert!(got.data.iter().all(|&b| b == 0));
    }

    #[test]
    fn theme_index() {
        let (dirs, parents) = parse_index(
            "[Icon Theme]\nName=X\nInherits=Y, hicolor\nDirectories=a,b,c\n\
             [apps/48]\nSize=48\nType=Fixed\n[apps/24@2]\nSize=24\nScale=2\n\
             [apps/scalable]\nSize=64\nMinSize=8\nMaxSize=512\nType=Scalable\n\
             [../../etc]\nSize=48\n",
        );
        assert_eq!(parents, ["Y", "hicolor"]);
        let got: Vec<_> = dirs.iter().map(|d| (&*d.path, d.min, d.max)).collect();
        assert_eq!(
            got,
            [
                ("apps/48", 48, 48),
                ("apps/24@2", 44, 52),
                ("apps/scalable", 8, 512)
            ]
        );
        assert!(dirs[0].distance(32) < dirs[0].distance(64));
        assert_eq!(dirs[2].distance(100), 0);
    }

    #[test]
    fn finds_the_nearest_size_and_falls_back() {
        let t = Temp::new("find");
        let index =
            "[Icon Theme]\nInherits=Parent\n[16]\nSize=16\nType=Fixed\n[64]\nSize=64\nType=Fixed\n";
        t.write("icons/Mine/index.theme", index);
        t.write("icons/Parent/index.theme", index.replace("Parent", "Mine"));
        t.write("icons/Mine/16/app.png", "");
        t.write("more/Mine/64/app.png", "");
        t.write("icons/Parent/16/other.svg", "");
        t.write("icons/hicolor/48x48/apps/third.png", "");
        t.write("icons/loose.png", "");
        let bases = [t.0.join("icons"), t.0.join("more")];
        let themes = Themes {
            list: chain(&bases, "Mine"),
            loose: bases.to_vec(),
        };
        let find = |name: &str, size| {
            let f = themes.find(name, size)?;
            Some(f.strip_prefix(&t.0).unwrap().to_str().unwrap().to_string())
        };
        assert_eq!(find("app", 16).unwrap(), "icons/Mine/16/app.png");
        assert_eq!(find("app", 32).unwrap(), "more/Mine/64/app.png");
        assert_eq!(find("other", 32).unwrap(), "icons/Parent/16/other.svg");
        assert_eq!(
            find("third.png", 32).unwrap(),
            "icons/hicolor/48x48/apps/third.png"
        );
        assert_eq!(find("loose", 32).unwrap(), "icons/loose.png");
        assert_eq!(find("nothing", 32), None);
        assert_eq!(find("../loose", 32), None);
    }

    #[test]
    fn types_come_from_the_mime_database() {
        let t = Temp::new("mime");
        t.write(
            "globs2",
            "# x\n50:application/gzip:*.gz\n50:application/x-tar-gz:*.tar.gz\n\
             50:text/x-makefile:makefile\n50:application/pdf:*.pdf\n",
        );
        t.write("generic-icons", "application/pdf:x-office-document\n");
        let names = |n: &str| mime_names(&t.0, n).unwrap_or_default();
        assert_eq!(names("a.tar.gz")[0], "application-x-tar-gz");
        assert_eq!(names("makefile")[0], "text-x-makefile");
        assert_eq!(
            names("a.pdf"),
            [
                "application-pdf",
                "x-office-document",
                "application-x-generic"
            ]
        );
        assert!(names("a.unknown").is_empty());
    }

    #[test]
    fn an_app_shows_the_icon_of_its_entry() {
        let t = Temp::new("entry");
        let icon = t.write("my icon.svg", RED);
        let entry = t.write(
            "x.desktop",
            format!(
                "[Desktop Entry]\nIcon={}\n[Desktop Action a]\nIcon=no\n",
                icon.display()
            ),
        );
        let got = load(entry.to_str().unwrap(), 16).unwrap();
        assert_eq!(got.data[..4], [0, 0, 255, 255]);
        assert_eq!(names_for(&t.0)[0], "folder");
        release();
    }

    /// A sheet with the icons of this machine, in `shots/icons.png` of the
    /// repository, to look at.
    #[test]
    #[ignore]
    fn icons_of_this_desktop() {
        let t = Temp::new("sheet");
        let mut keys: Vec<PathBuf> = ["a.pdf", "a.txt", "a.png", "a.mp3", "a.zip", "a.rs", "a.odt"]
            .map(|n| t.write(n, ""))
            .into();
        keys.push(t.0.clone());
        let mut apps: Vec<PathBuf> = fs::read_dir("/usr/share/applications")
            .map(|d| d.filter_map(|e| Some(e.ok()?.path())).collect())
            .unwrap_or_default();
        apps.sort();
        keys.extend(apps);
        let (size, columns) = (32u32, 16u32);
        let mut sheet = Pixmap::new(columns * 40, 40 * 16).unwrap();
        sheet.fill(tiny_skia::Color::WHITE);
        for theme in ["Adwaita", "Yaru"] {
            set_theme(theme);
            let start = std::time::Instant::now();
            for key in &keys {
                if load(key.to_str().unwrap(), size).is_none() {
                    println!("{theme}: no icon for {}", key.display());
                }
            }
            println!("{theme}: {} icons in {:?}", keys.len(), start.elapsed());
        }
        for (i, key) in keys.iter().take(256).enumerate() {
            let Some(icon) = load(key.to_str().unwrap(), size) else {
                continue;
            };
            let mut map = Pixmap::new(size, size).unwrap();
            map.data_mut().copy_from_slice(&icon.data);
            for p in map.data_mut().as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            let (x, y) = (i as u32 % columns * 40 + 4, i as u32 / columns * 40 + 4);
            let paint = PixmapPaint::default();
            sheet.draw_pixmap(
                x as i32,
                y as i32,
                map.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
        }
        let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shots/icons.png");
        fs::write(out, sheet.encode_png().unwrap()).unwrap();
        release();
    }
}
