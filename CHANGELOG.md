# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Project skeleton: workspace, shared core (types, ranking, config, i18n).
- App search from the shell Apps folder (classic + Store apps), launched without elevation.
- File search from the NTFS MFT with live USN journal updates (~32 bytes per indexed entry).
- Launcher window: Win32 + Direct2D, acrylic backdrop, keyboard-first, shell icons.
- Screen search: label clickable elements of the active window and click them by typing.
- `lince.exe`: tray icon, configurable global hotkeys, versioned config, usage ranking,
  single instance, `--install-autostart`.

### Changed
- The file index is packed and mapped from a private temporary file: 62 MB of
  private memory down to 2 MB with two million files, same results, faster.
- Idle lince gives memory back 30 s after each use, and the launcher no longer
  grows every time it is opened.
- New launcher look: AA contrast with any accent color, highlighted matches.
- Screen search labels line up with their elements and hold no bitmap in memory.
- Searches start about 30 ms sooner after a single keystroke.
- The change journal is read in groups: far fewer wake-ups, at the cost of up
  to 0.5 s before a new file can be found.
- Installed apps are listed again only when something changed, or once a week.

### Fixed
- An oversized `usage.toml` no longer stays in memory.
- Picking a label in a frozen app falls back to a click after 5 s, not 12-24 s.
