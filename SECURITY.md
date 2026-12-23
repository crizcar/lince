# Security

## Privilege model

lince runs **as administrator** because reading the NTFS master file table
(`FSCTL_ENUM_USN_DATA`) and the USN journal requires it. To keep that safe:

- Everything you open from lince (apps, files, folders) is launched through
  the Explorer shell **as your normal, non-elevated user**.
- lince makes **no network connections** and collects **no telemetry**.
- lince **never loads plugins or third-party code into its process**. Future
  plugins will run as separate, non-elevated processes.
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
- Start with Windows (`lince --install-autostart`) uses a scheduled task
  ("run with highest privileges") pointing at the installed `lince.exe`.
  lince refuses to create it unless only administrators can change
  `lince.exe` and its folder (e.g. `C:\Program Files\lince`), because any
  program able to replace that file would get administrator rights at your
  next logon.

## Reporting a vulnerability

Please do **not** open a public issue. Use GitHub's private
"Report a vulnerability" button on this repository. We aim to reply within
7 days.
