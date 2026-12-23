<img src="assets/icon/lynx.png" alt="" width="96" align="right">

# lince

**Press a shortcut, type a few letters, open any app or file.**
A fast, low-memory launcher for Windows, macOS and Linux, written in Rust.

[Español](README.es.md)

![The launcher with the results for "win"](assets/screenshot.png)

- **Apps and files** as you type.
- **Click without the mouse** (`Ctrl+M`): puts a letter on every button and link
  of the window; type it to click.
- **Small**: about 10 MB of memory after use, 30 MB on Apple silicon.
- **Private**: no network access, no telemetry.

## Install

### Windows 10 and 11

Download **`lince-…-setup.exe`** from the
[latest release](https://github.com/crizcar/lince/releases/latest) and open it.

> Windows will say "Windows protected your PC", because lince is not signed
> (that costs money). Choose **More info → Run anyway**.

Or paste this in PowerShell:

```powershell
irm https://github.com/crizcar/lince/releases/latest/download/install.ps1 | iex
```

### macOS 13 or later (beta)

Paste this in the **Terminal** app:

```sh
curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh
```

There is also a `.dmg`, but macOS blocks it the first time, because lince is not
registered with Apple. The file inside it explains how to allow it.

### Linux (beta)

Paste this in a terminal. It needs no `sudo`:

```sh
curl -fsSL https://github.com/crizcar/lince/releases/latest/download/install.sh | sh
```

Or download the `.deb` or `.rpm` from the
[latest release](https://github.com/crizcar/lince/releases/latest).

To remove it on macOS or Linux, end the same line with `| sh -s -- --uninstall`.

**Beta** means that macOS and Linux were only tested on GitHub's machines, not on
real ones. Please [tell us](https://github.com/crizcar/lince/issues) what fails.

## Shortcuts

| Keys                | Action                                |
|---------------------|---------------------------------------|
| `Alt+Space`         | Show / hide lince. On Linux: `Ctrl+Alt+Space` |
| `Enter`             | Open the selected result              |
| `Ctrl+Enter`        | Open the containing folder            |
| `Ctrl+C`            | Copy the path                         |
| `Ctrl+1`…`Ctrl+9`   | Open result 1…9                       |
| `Ctrl+M`            | Click without the mouse               |
| `Esc`               | Close                                 |

On a Mac, `Alt` is `Option`, and `Cmd` replaces `Ctrl` inside the launcher.
`Alt+Space` and `Ctrl+M` can be changed: on Windows from the icon next to the
clock, elsewhere in the settings file, which lince's menu opens.

## Good to know

**Windows**
- lince asks for administrator rights to read the list of files of the disk at
  once. What you open from it runs **without** them. See [SECURITY.md](SECURITY.md).
- It finds files on every NTFS drive. With two million files it uses about 11 MB
  after use; the first scan needs up to 90 MB for some seconds.

**macOS**
- It searches your home folder, but not inside `Library`, which is where iCloud
  Drive, OneDrive and Google Drive live.
- macOS may ask for access to your folders. lince only lists file names; if you
  refuse, everything else works.
- `Ctrl+M` needs the Accessibility permission. After an update macOS may forget
  it: remove lince from that list and add it again.
- In Chrome, `Ctrl+M` labels the browser's buttons but not the links of the page.
  In Safari it does both.

**Linux**
- It searches your home folder. Add others in `~/.config/lince/config.toml`
  (`files.roots`).
- **`Ctrl+M` is experimental.** On X11 it shows letters over the window. Wayland
  does not say where windows are, so there you choose from a list.
- Some desktops (GNOME without extensions) do not show lince's icon. To close it,
  run `lince --quit`, or right-click it in the applications menu.
- Tried on GNOME 46 and 50, Sway, KDE Plasma 5.27 and X11. Not yet on Plasma 6
  or Hyprland.

## Building

Needs the Rust toolchain pinned in `rust-toolchain.toml`, which `rustup` installs
by itself. On Windows, also the MSVC build tools; on macOS, the Xcode command
line tools.

```sh
cargo build --release
```

`packaging/` makes the installers.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Reports from real Macs and Linux desktops
help the most right now.

## License

Copyright (C) 2026 crizcar and the lince contributors.

lince is free software under the [GNU General Public License v3.0](LICENSE)
(`GPL-3.0-only`). You may use it for anything, change it and share it. If you
distribute lince or something built from it, for free or for money, you must
offer its complete source code under this same license. It comes with no
warranty.

The libraries built into lince keep their own licenses, listed in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).

By contributing to lince you agree to license your contribution under
`GPL-3.0-only`.
