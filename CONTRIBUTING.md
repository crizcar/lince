# Contributing to lince

Thanks for helping! lince has two non-negotiable goals: **low memory** and
**never running user programs elevated**. Every change is reviewed against them.

## Layout

| Crate                 | What it does                                              |
|-----------------------|-----------------------------------------------------------|
| `crates/core`         | Platform-independent types, ranking, config, i18n         |
| `crates/source-files` | NTFS index (MFT + USN journal)                            |
| `crates/source-apps`  | Start menu + Store apps, non-elevated launching           |
| `crates/ui`           | Launcher window (Win32 + Direct2D)                        |
| `crates/screen`       | Screen search overlay (UI Automation)                     |
| `crates/app`          | The `lince.exe` binary: hotkeys, tray, wiring             |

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
  Enabling extra `windows` features in your crate is fine.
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
```

Tests that need administrator rights or a real NTFS volume are marked
`#[ignore]`; run them with `cargo test -- --ignored` from an elevated shell.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/) in English:
`feat(ui): add Ctrl+1..9`, `fix(source-files): handle renamed folders`.
The changelog is generated from them.
