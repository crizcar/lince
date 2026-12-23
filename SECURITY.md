# Security

## Every system

- lince makes **no network connections** and collects **no telemetry**.
- lince **never loads plugins or third-party code into its process**. Future
  plugins will run as separate, non-elevated processes.
- It keeps the **names** of your files on disk to start fast, never their
  contents.
- The install scripts check what they download against the release's
  `SHA256SUMS`, and install nothing if it does not match. That catches damaged
  downloads; it does not protect from someone who controls the release itself.
- The packages are **not signed** by a paid certificate, so Windows and macOS
  warn about them.

## Windows

lince runs **as administrator** because reading the NTFS master file table
(`FSCTL_ENUM_USN_DATA`) and the USN journal requires it. To keep that safe:

- Everything you open from lince (apps, files, folders) is launched through
  the Explorer shell **as your normal, non-elevated user**.
- The names and folders of your files (never their contents) are kept on disk
  in two places, so that lince starts fast and uses little memory:
  - `%LOCALAPPDATA%\lince\cache\files-<drive>.idx`, the saved index, readable
    by any program you run. Everything in it is validated when it is loaded.
  - `%SystemRoot%\Temp\lince-index-*.tmp`, the copy in use. It is opened
    without sharing, so no other program can read or change it while lince
    runs, and Windows deletes it when lince closes (after a power cut one may
    be left behind; it is safe to delete).
- The other files lince writes are the app list
  (`%LOCALAPPDATA%\lince\apps.cache`), what you open often
  (`%LOCALAPPDATA%\lince\usage.toml`) and your settings
  (`%APPDATA%\lince\config.toml`, created with defaults on first run).
- The files in your profile live in folders any of your programs can change, so
  lince writes and reads them **as your normal user** (it borrows Explorer's
  token): a link planted there cannot redirect an elevated write elsewhere.
- The installer always uses `C:\Program Files\lince`, which only administrators
  can change. It closes any running lince first, and the uninstaller deletes
  your settings only if you say so.
- Start with Windows (`lince --install-autostart`) uses a scheduled task
  ("run with highest privileges") pointing at the installed `lince.exe`.
  lince refuses to create it unless only administrators can change
  `lince.exe` and its folder (e.g. `C:\Program Files\lince`), because any
  program able to replace that file would get administrator rights at your
  next logon.

## macOS and Linux

- lince runs as **you**, with no special rights, and installs without `sudo`
  (the `.deb` and `.rpm` packages aside).
- Its files are in folders of your user: settings and history in
  `~/Library/Application Support/lince` (macOS), `~/.config/lince` and
  `~/.local/state/lince` (Linux); the saved index in `~/Library/Caches/lince` or
  `~/.cache/lince`.
- `--toggle`, `--screen` and `--quit` talk to the running lince through a socket
  that only your user can open. All it can ask for is those three things.
- **macOS:** screen search needs the Accessibility permission, which lets a
  program read and operate other windows. lince asks for it only when you first
  use `Ctrl+M`, and everything else works without it.
- **Linux:** screen search turns on the desktop's accessibility service, which
  stays on. On GNOME and KDE lince adds its shortcuts to the desktop's settings;
  `lince --uninstall-autostart` takes them out.

## Reporting a vulnerability

Please do **not** open a public issue. Use GitHub's private
"Report a vulnerability" button on this repository. We aim to reply within
7 days.
