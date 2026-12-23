# Roadmap

## v0.1 — first usable build
- [ ] App search (Start menu + Store apps), fuzzy matching
- [ ] File search from the NTFS MFT, live updates from the USN journal
- [ ] Launcher window (Win32 + Direct2D, Mica), keyboard-first
- [ ] Screen search (`Ctrl+M`)
- [ ] Tray icon, configurable hotkeys, English + Spanish
- [ ] Portable `.zip` release from CI

## v0.2
- [ ] `.msi` installer, winget and Scoop manifests
- [ ] Code signing (SignPath for open source)
- [ ] On-disk index cache for instant startup
- [ ] Calculator and system commands sources
- [ ] Open windows source (switch by title)

## v0.3 — external plugins
- [ ] Out-of-process plugin protocol: JSON lines over stdin/stdout, so plugins
      can be written in any language
- [ ] Plugins always run non-elevated, never inside lince's process
- [ ] Plugin manifest + settings UI

## Later
- [ ] Browser bookmarks and history sources
- [ ] Preview pane
- [ ] Themes
