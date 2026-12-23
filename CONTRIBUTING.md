# Contributing to lince

Thanks for helping! lince has two non-negotiable goals: **low memory** and
**never running user programs elevated**. Every change is reviewed against them.

## Layout

| Crate                 | What it does                                              |
|-----------------------|-----------------------------------------------------------|
| `crates/core`         | Types, ranking, config, i18n                              |
| `crates/source-files` | File index: NTFS table on Windows, folder tree elsewhere  |
| `crates/source-apps`  | Installed apps, and opening things                        |
| `crates/ui`           | Launcher window                                           |
| `crates/screen`       | Screen search                                             |
| `crates/app`          | The program: hotkeys, tray icon, wiring                   |
| `packaging`           | Installers and packages                                   |

What the systems share is in each crate's `src/`; what they do not is in
`src/windows/`, `src/linux/` and `src/macos/`, included as `crate::platform`.
Behavior belongs in the shared part, where it can be tested without a window.

## Adding a search source

1. Create `crates/source-<name>` depending on `lince-core`.
2. Implement `lince_core::Source`. Score with `lince_core::rank` plus
   `Kind::weight()` so results compare fairly with other sources.
3. Register it in `crates/app` with `SourceRegistry::register`.

Sources run on every keystroke: keep `search` allocation-light and check
`cancel.is_cancelled()` in long loops.

## Rules

- **Dependencies**: all versions live in the root `Cargo.toml`
  `[workspace.dependencies]`. Open an issue before adding a new crate.
  Enabling extra features of those already there is fine. Nothing that needs a C
  compiler: any system can be checked from any other.
- **No network, no telemetry, no in-process plugins.**
- **Strings shown to users** go through `i18n/*.toml`. Add every new key to
  all languages (a test enforces it).
  Placeholders (`{name}`) must match across languages (also tested). For
  plurals write `key.one` and `key.other` and pass a `count` argument.
- **Config changes**: new fields need defaults; renames need a migration step
  in `crates/core/src/config.rs`.
- **Unsafe code**: keep `unsafe` blocks small with a `// SAFETY:` comment.

## Before opening a PR

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# The other systems, without leaving yours:
rustup target add x86_64-unknown-linux-gnu aarch64-apple-darwin
cargo clippy --workspace --all-targets --target aarch64-apple-darwin -- -D warnings
```

Tests that need administrator rights or a real NTFS volume are marked
`#[ignore]`; run them with `cargo test -- --ignored` from an elevated shell.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/) in English:
`feat(ui): add Ctrl+1..9`, `fix(source-files): handle renamed folders`.
The changelog is generated from them.
