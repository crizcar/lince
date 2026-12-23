//! Where lince keeps its files, and loading/saving them.
//!
//! | | Windows | Linux | macOS |
//! |---|---|---|---|
//! | `config.toml`: settings | `%APPDATA%\lince` | `~/.config/lince` | `~/Library/Application Support/lince` |
//! | `usage.toml`: what the user opens | `%LOCALAPPDATA%\lince` | `~/.local/state/lince` | same |
//! | `apps.cache`, `cache/`: disposable | `%LOCALAPPDATA%\lince` | `~/.cache/lince` | `~/Library/Caches/lince` |
//!
//! On Linux the `XDG_*_HOME` variables are honored.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use lince_core::{Config, UsageStore};

#[derive(Debug, Clone)]
pub struct Paths {
    pub config: PathBuf,
    pub usage: PathBuf,
    pub apps_cache: PathBuf,
    pub index_cache: PathBuf,
}

impl Paths {
    #[cfg(windows)]
    pub fn resolve() -> Paths {
        let fallback = || {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_default()
        };
        let roaming = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(fallback);
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(fallback);
        Paths {
            config: roaming.join("lince").join("config.toml"),
            usage: local.join("lince").join("usage.toml"),
            apps_cache: local.join("lince").join("apps.cache"),
            index_cache: local.join("lince").join("cache"),
        }
    }

    #[cfg(unix)]
    pub fn resolve() -> Paths {
        let home = home();
        let (config, state, cache) = if cfg!(target_os = "macos") {
            let support = home.join("Library/Application Support");
            (support.clone(), support, home.join("Library/Caches"))
        } else {
            // The specification says to ignore relative paths.
            let xdg = |var: &str, default: &str| {
                std::env::var_os(var)
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| home.join(default))
            };
            (
                xdg("XDG_CONFIG_HOME", ".config"),
                xdg("XDG_STATE_HOME", ".local/state"),
                xdg("XDG_CACHE_HOME", ".cache"),
            )
        };
        Paths {
            config: config.join("lince/config.toml"),
            usage: state.join("lince/usage.toml"),
            apps_cache: cache.join("lince/apps.cache"),
            index_cache: cache.join("lince/index"),
        }
    }
}

/// The user's home folder.
#[cfg(unix)]
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Acting as the desktop user, which only an elevated lince (Windows) has to
/// do on purpose.
mod user {
    #[cfg(windows)]
    pub use crate::platform::as_user::AsUser;

    #[cfg(unix)]
    pub struct AsUser;

    #[cfg(unix)]
    impl AsUser {
        pub fn begin() -> std::io::Result<AsUser> {
            Ok(AsUser)
        }
    }
}

/// Result of [`load_config`]. `error` is set when the file existed but could
/// not be used; `config` then holds the defaults.
#[derive(Debug)]
pub struct ConfigLoad {
    pub config: Config,
    pub error: Option<String>,
    /// Out-of-range values that were replaced (the file is left as written).
    pub warnings: Vec<String>,
    /// There was no file and it was written now: the first run.
    pub created: bool,
}

/// Parse config text: the config, whether it should be re-saved, and the
/// values that had to be corrected.
pub fn parse_config(text: &str) -> Result<lince_core::config::Loaded, String> {
    // A UTF-8 BOM (Notepad) is not valid TOML.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Config::from_toml(text).map_err(|e| e.to_string().trim().to_string())
}

/// Read a file from the user's profile as the desktop user (see
/// [`user`]). The flag is false when lince is elevated and had to
/// read with its own token (no shell yet, e.g. right at logon): then the
/// path may have been redirected to a file the user cannot read, so callers
/// must not show its contents.
fn read_user_file(path: &Path) -> (io::Result<String>, bool) {
    match user::AsUser::begin() {
        Ok(_user) => (read_capped(path), true),
        Err(_) => (read_capped(path), false),
    }
}

/// The largest file of the profile we will read. A full history or app list
/// is a few hundred KB; anything bigger was not written by lince.
const MAX_FILE_BYTES: u64 = 4 << 20;

/// `fs::read_to_string` that gives up on files over [`MAX_FILE_BYTES`], also
/// if they grow while they are read.
fn read_capped(path: &Path) -> io::Result<String> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    if file.metadata()?.len() <= MAX_FILE_BYTES {
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 <= MAX_FILE_BYTES {
            return String::from_utf8(bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.utf8_error()));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::FileTooLarge,
        "the file is larger than 4 MB",
    ))
}

/// The config if it exists and parses; never writes anything.
pub fn read_config(path: &Path) -> Option<Config> {
    let text = read_user_file(path).0.ok()?;
    parse_config(&text).ok().map(|l| l.config)
}

/// Load the config, creating it with defaults if missing and re-saving it
/// after a migration. Never fails: problems are reported in `error`.
pub fn load_config(path: &Path) -> ConfigLoad {
    let (text, as_user) = read_user_file(path);
    match text {
        Ok(text) => match parse_config(&text) {
            Ok(loaded) => {
                if loaded.migrated
                    && let Err(e) = write_config(path, &loaded.config)
                {
                    eprintln!("lince: could not save migrated config: {e}");
                }
                ConfigLoad {
                    config: loaded.config,
                    error: None,
                    warnings: loaded.warnings,
                    created: false,
                }
            }
            // Leave the user's file alone so they can fix it. The parser's
            // message quotes the file: only show it if the user could read it.
            Err(e) => ConfigLoad {
                config: Config::default(),
                error: Some(if as_user {
                    e
                } else {
                    format!("{} is not a valid lince config", path.display())
                }),
                warnings: Vec::new(),
                created: false,
            },
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let config = Config::default();
            // Without a file every start would look like the first one.
            let created = match write_config(path, &config) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("lince: could not create {}: {e}", path.display());
                    false
                }
            };
            ConfigLoad {
                config,
                error: None,
                warnings: Vec::new(),
                created,
            }
        }
        Err(e) => ConfigLoad {
            config: Config::default(),
            error: Some(e.to_string()),
            warnings: Vec::new(),
            created: false,
        },
    }
}

/// What happened to a usage file that could not be parsed.
#[derive(Debug, PartialEq, Eq)]
pub enum UsageIssue {
    /// The damaged file was renamed to this path; the history starts empty.
    BackedUp(PathBuf),
    /// It could not be renamed (the error); the next save overwrites it.
    BackupFailed(String),
}

/// Result of [`load_usage`].
#[derive(Debug)]
pub struct UsageLoad {
    pub store: UsageStore,
    /// Set when the file existed but was corrupt.
    pub issue: Option<UsageIssue>,
}

/// Load usage stats. A missing file yields an empty store. One that cannot be
/// used (corrupt, larger than [`MAX_FILE_BYTES`], unreadable) is
/// renamed to `usage.toml.bak` (so the next save cannot destroy it) and
/// reported in `issue`; the store then starts empty.
pub fn load_usage(path: &Path) -> UsageLoad {
    let (text, as_user) = read_user_file(path);
    let store = match text {
        Ok(text) => UsageStore::from_toml(&text).ok(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(UsageStore::default()),
        Err(e) => {
            eprintln!("lince: could not read {}: {e}", path.display());
            None
        }
    };
    match store {
        Some(store) => UsageLoad { store, issue: None },
        None => UsageLoad {
            store: UsageStore::default(),
            issue: Some(back_up_corrupt(path, as_user)),
        },
    }
}

/// Move a damaged file aside as `<name>.bak`, replacing an older backup.
fn back_up_corrupt(path: &Path, as_user: bool) -> UsageIssue {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    let backup = path.with_file_name(name);
    // Same rule as `write_atomic`: never touch the user's folder with an
    // elevated token. Without the user's identity the file is left alone.
    let renamed = if as_user {
        user::AsUser::begin().and_then(|_user| fs::rename(path, &backup))
    } else {
        Err(io::Error::other("no desktop user to act as"))
    };
    match renamed {
        Ok(()) => UsageIssue::BackedUp(backup),
        Err(e) => UsageIssue::BackupFailed(e.to_string()),
    }
}

pub fn save_usage(path: &Path, usage: &UsageStore) {
    if let Err(e) = write_usage(path, usage) {
        eprintln!("lince: could not save {}: {e}", path.display());
    }
}

fn write_usage(path: &Path, usage: &UsageStore) -> io::Result<()> {
    write_atomic(path, &usage.to_toml().map_err(io::Error::other)?)
}

/// Which hotkey [`set_hotkey`] changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(unix, allow(dead_code))]
pub enum HotkeyField {
    Launcher,
    Screen,
}

/// Change one hotkey in the config file and return the new config. Only that
/// line changes, so the user's comments stay; a file written in some other
/// way is written anew.
#[cfg_attr(unix, allow(dead_code))]
pub fn set_hotkey(path: &Path, field: HotkeyField, hotkey: &str) -> Result<Config, String> {
    let text = match read_user_file(path).0 {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut config = parse_config(&text)?.config;
    let name = match field {
        HotkeyField::Launcher => {
            config.hotkeys.launcher = hotkey.to_string();
            "launcher"
        }
        HotkeyField::Screen => {
            config.hotkeys.screen_search = hotkey.to_string();
            "screen_search"
        }
    };
    let edited = replace_hotkey(&text, name, hotkey)
        .filter(|t| parse_config(t).is_ok_and(|l| l.config == config));
    match edited {
        Some(text) => write_atomic(path, &text),
        None => write_config(path, &config),
    }
    .map_err(|e| e.to_string())?;
    Ok(config)
}

/// `text` with the value of `name` in `[hotkeys]` replaced, if it is there.
#[cfg_attr(unix, allow(dead_code))]
fn replace_hotkey(text: &str, name: &str, hotkey: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + hotkey.len());
    let (mut inside, mut found) = (false, false);
    for line in text.split_inclusive('\n') {
        let code = line.trim();
        if code.starts_with('[') {
            inside = code.split('#').next().unwrap_or("").trim() == "[hotkeys]";
        }
        let ours = inside
            && code
                .strip_prefix(name)
                .is_some_and(|rest| rest.trim_start().starts_with('='));
        if ours {
            found = true;
            let end = &line[line.trim_end_matches(['\r', '\n']).len()..];
            out.push_str(&format!("{name} = \"{hotkey}\"{end}"));
        } else {
            out.push_str(line);
        }
    }
    found.then_some(out)
}

/// Serialize `config` and write it atomically.
pub fn write_config(path: &Path, config: &Config) -> io::Result<()> {
    write_atomic(path, &config.to_toml().map_err(io::Error::other)?)
}

/// The app catalog cache text, if there is a usable file.
///
/// Read as the desktop user like every file in the profile, and only when
/// that is possible (elevated without a shell, the path could have been
/// redirected): the cache is disposable, so on any doubt it is just ignored
/// and the catalog is enumerated instead.
pub fn load_apps_cache(path: &Path) -> Option<String> {
    let _user = user::AsUser::begin().ok()?;
    read_capped(path).ok()
}

pub fn save_apps_cache(path: &Path, text: &str) {
    if let Err(e) = write_atomic(path, text) {
        eprintln!("lince: could not save {}: {e}", path.display());
    }
}

/// Write via a temporary file and rename, so a crash never leaves half a file.
/// The data is flushed to disk before the rename: otherwise a power cut could
/// leave the rename done but the contents still empty.
///
/// Runs as the non-elevated desktop user (see [`user`]): the
/// target lives in a folder any program of the user can tamper with.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let _user = user::AsUser::begin()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let mut file = fs::File::create(&tmp)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

/// Delete lince's own folders: settings, history and caches. Runs as the
/// desktop user, like every write to the profile (see [`user`]): a link
/// planted there must not make an elevated uninstaller delete something else.
/// Every folder is tried; the first error is returned.
pub fn delete_user_data(paths: &Paths) -> io::Result<()> {
    let _user = user::AsUser::begin()?;
    let mut result = Ok(());
    for file in [
        &paths.config,
        &paths.usage,
        &paths.apps_cache,
        &paths.index_cache,
    ] {
        let Some(dir) = file.parent() else { continue };
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound && result.is_ok() => result = Err(e),
            _ => {}
        }
    }
    result
}

/// The UI language code: the configured one, or the system's for `"auto"`.
pub fn language_code(setting: &str, system_locale: impl FnOnce() -> Option<String>) -> String {
    let setting = setting.trim();
    if setting.is_empty() || setting.eq_ignore_ascii_case("auto") {
        system_locale().unwrap_or_else(|| "en".into())
    } else {
        setting.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lince-app-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn language_auto_uses_system() {
        assert_eq!(language_code("auto", || Some("es-CL".into())), "es-CL");
        assert_eq!(language_code(" AUTO ", || None), "en");
        assert_eq!(language_code("", || Some("de-DE".into())), "de-DE");
        assert_eq!(language_code("es", || Some("en-US".into())), "es");
    }

    #[test]
    fn parse_config_handles_bom_and_errors() {
        let l = parse_config("\u{feff}language = \"es\"\n").unwrap();
        assert_eq!(l.config.language, "es");
        assert!(!l.migrated && l.warnings.is_empty());
        assert!(parse_config("language = ").is_err());
        assert!(parse_config("version = 99").is_err());
    }

    #[test]
    fn missing_config_is_created_and_bad_one_kept() {
        let dir = temp_dir("cfg");
        let path = dir.join("lince").join("config.toml");
        let loaded = load_config(&path);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config, Config::default());
        assert!(path.exists());
        assert!(loaded.created);
        assert!(!load_config(&path).created, "only the first run");

        fs::write(&path, "this is = = not toml").unwrap();
        let loaded = load_config(&path);
        assert!(loaded.error.is_some());
        assert_eq!(loaded.config, Config::default());
        assert_eq!(fs::read_to_string(&path).unwrap(), "this is = = not toml");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_range_values_come_back_as_warnings() {
        let dir = temp_dir("warn");
        let path = dir.join("config.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "[launcher]\nmax_results = 0\n").unwrap();
        let loaded = load_config(&path);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config.launcher.max_results, 1);
        assert_eq!(loaded.warnings.len(), 1);
        // The user's file is not rewritten.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[launcher]\nmax_results = 0\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrated_config_is_saved_back() {
        let dir = temp_dir("migrate");
        let path = dir.join("config.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "version = 0\nlanguage = \"es\"\n").unwrap();
        let loaded = load_config(&path);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config.language, "es");
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("version = 1"), "{saved}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp() {
        let dir = temp_dir("atomic");
        let path = dir.join("sub").join("a.toml");
        write_atomic(&path, "one = 1\n").unwrap();
        write_atomic(&path, "two = 2\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two = 2\n");
        assert!(!path.with_extension("toml.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_roundtrips_on_disk() {
        let dir = temp_dir("usage");
        let path = dir.join("usage.toml");
        let missing = load_usage(&path);
        assert!(missing.store.is_empty() && missing.issue.is_none());
        let mut u = UsageStore::default();
        u.record("c:\\x.exe", 42);
        save_usage(&path, &u);
        let loaded = load_usage(&path);
        assert_eq!(loaded.store, u);
        assert!(loaded.issue.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_usage_is_kept_as_bak() {
        let dir = temp_dir("usage-bak");
        let path = dir.join("usage.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "not = [valid").unwrap();
        let loaded = load_usage(&path);
        assert!(loaded.store.is_empty());
        let backup = dir.join("usage.toml.bak");
        assert_eq!(loaded.issue, Some(UsageIssue::BackedUp(backup.clone())));
        assert_eq!(fs::read_to_string(&backup).unwrap(), "not = [valid");
        assert!(
            !path.exists(),
            "the damaged file must not be left to overwrite"
        );
        // The next load is clean, and a fresh save does not touch the backup.
        assert!(load_usage(&path).issue.is_none());
        let mut u = UsageStore::default();
        u.record("k", 1);
        save_usage(&path, &u);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "not = [valid");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn huge_or_unreadable_files_are_not_loaded_nor_lost() {
        let dir = temp_dir("huge");
        fs::create_dir_all(&dir).unwrap();
        let usage = dir.join("usage.toml");
        for contents in [
            vec![b'#'; MAX_FILE_BYTES as usize + 1],
            b"\xFF\xFE[entries]".to_vec(),
        ] {
            fs::write(&usage, &contents).unwrap();
            let loaded = load_usage(&usage);
            assert!(loaded.store.is_empty());
            let backup = dir.join("usage.toml.bak");
            assert_eq!(loaded.issue, Some(UsageIssue::BackedUp(backup.clone())));
            assert!(!usage.exists());
            assert_eq!(fs::read(&backup).unwrap(), contents);
        }
        let config = dir.join("config.toml");
        fs::write(&config, vec![b'#'; MAX_FILE_BYTES as usize + 1]).unwrap();
        let loaded = load_config(&config);
        assert!(loaded.error.is_some() && !loaded.created);
        assert!(set_hotkey(&config, HotkeyField::Launcher, "Ctrl+Space").is_err());
        assert_eq!(fs::metadata(&config).unwrap().len(), MAX_FILE_BYTES + 1);
        // Exactly at the limit is fine.
        fs::write(&config, vec![b'#'; MAX_FILE_BYTES as usize]).unwrap();
        assert!(load_config(&config).error.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changing_a_hotkey_keeps_the_rest_of_the_file() {
        let dir = temp_dir("hotkey");
        let path = dir.join("config.toml");
        fs::create_dir_all(&dir).unwrap();
        let text = "# mine\r\n[launcher]\r\nwidth = 700\r\n[hotkeys] # keys\r\n  launcher='Alt+Space'\r\nscreen_search = \"Ctrl+M\"\r\n";
        fs::write(&path, text).unwrap();
        let config = set_hotkey(&path, HotkeyField::Launcher, "Ctrl+Space").unwrap();
        assert_eq!(config.hotkeys.launcher, "Ctrl+Space");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            text.replace("  launcher='Alt+Space'", "launcher = \"Ctrl+Space\"")
        );
        // Not written there (or written in another style): still changed.
        for text in [
            "language = \"es\"\n",
            "language = \"es\"\nhotkeys = { launcher = \"F9\" }\n",
        ] {
            fs::write(&path, text).unwrap();
            set_hotkey(&path, HotkeyField::Screen, "Alt+M").unwrap();
            let config = load_config(&path).config;
            assert_eq!(config.hotkeys.screen_search, "Alt+M");
            assert_eq!(config.language, "es");
        }
        // A broken file is left alone.
        fs::write(&path, "language = ").unwrap();
        assert!(set_hotkey(&path, HotkeyField::Screen, "Alt+M").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "language = ");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apps_cache_roundtrips_and_leaves_no_temp_file() {
        let dir = temp_dir("appscache");
        let path = dir.join("lince").join("apps.cache");
        assert_eq!(load_apps_cache(&path), None);
        save_apps_cache(&path, "one\n");
        save_apps_cache(&path, "two\n");
        assert_eq!(load_apps_cache(&path).as_deref(), Some("two\n"));
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["apps.cache"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_user_data_removes_only_lince_folders() {
        let dir = temp_dir("delete");
        let paths = Paths {
            config: dir.join("roaming/lince/config.toml"),
            usage: dir.join("local/lince/usage.toml"),
            apps_cache: dir.join("local/lince/apps.cache"),
            index_cache: dir.join("local/lince/cache"),
        };
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        fs::create_dir_all(&paths.index_cache).unwrap();
        fs::write(&paths.config, "x").unwrap();
        fs::write(&paths.usage, "x").unwrap();
        fs::write(paths.index_cache.join("files-C.idx"), "x").unwrap();
        fs::write(dir.join("local/other.txt"), "x").unwrap();

        delete_user_data(&paths).unwrap();
        assert!(!dir.join("roaming/lince").exists());
        assert!(!dir.join("local/lince").exists());
        assert!(dir.join("local/other.txt").exists());
        // Nothing left to delete is not an error.
        delete_user_data(&paths).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_apps_cache_is_ignored() {
        let dir = temp_dir("bigcache");
        let path = dir.join("apps.cache");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(load_apps_cache(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_locale_looks_like_a_locale() {
        if let Some(l) = crate::platform::system_locale() {
            assert!(l.len() >= 2, "{l}");
        }
    }
}
