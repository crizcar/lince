<img src="assets/icon/lynx.png" alt="" width="96" align="right">

# lince

**A fast, low-memory app and file launcher for Windows, written in Rust.**

[Español](README.es.md)

> Status: early development (v0.1 in progress). Not ready for daily use yet.

- **Find apps** from the Start menu and the Microsoft Store as you type.
- **Find any file or folder** on your NTFS drives instantly. lince reads the
  NTFS master file table directly and follows the change journal, so the
  index is complete in seconds and stays current.
- **Screen search** (`Ctrl+M`): labels every clickable element in the active
  window; type the label to click it, no mouse needed.
- **Small footprint**: native Win32 + Direct2D UI, no web engine, no runtime.
  Measured with two million files indexed: about 4 MB of private memory after
  startup and 11 MB after use. The index itself is a 28 MB file that Windows
  maps in while you search and can drop at any time. The first scan of a disk
  briefly needs more (88 MB in the same test).
- **Private**: no network access, no telemetry.

## Shortcuts

| Keys            | Action                                    |
|-----------------|-------------------------------------------|
| `Alt+Space`     | Show / hide the launcher                  |
| `Enter`         | Open the selected result                  |
| `Ctrl+Enter`    | Open the containing folder                |
| `Ctrl+C`        | Copy the path                             |
| `Ctrl+1`…`Ctrl+9` | Open result 1…9                         |
| `Ctrl+M`        | Screen search on the active window        |
| `Esc`           | Close                                     |

The two global shortcuts (`Alt+Space`, `Ctrl+M`) can be changed in
`%APPDATA%\lince\config.toml` (tray menu → "Open settings file"); the keys inside the
launcher are fixed.

## Why does it need administrator rights?

Reading the NTFS master file table requires them. lince launches everything
you open **without** elevation. See [SECURITY.md](SECURITY.md).

## Building

Requires Windows 10/11 and the Rust toolchain pinned in `rust-toolchain.toml`
(installed automatically by `rustup`), plus the MSVC build tools.

```sh
cargo build --release
target\release\lince.exe
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). New search sources are the easiest
way in: implement `lince_core::Source` in a new `crates/source-*` crate.

## License

Copyright (C) 2026 crizcar and the lince contributors.

lince is free software under the [GNU General Public License v3.0](LICENSE)
(`GPL-3.0-only`). You may use it for anything, change it and share it. If you
distribute lince or something built from it, for free or for money, you must
offer its complete source code under this same license. It comes with no
warranty.

The libraries built into `lince.exe` keep their own licenses, listed in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

By contributing to lince you agree to license your contribution under
`GPL-3.0-only`.
