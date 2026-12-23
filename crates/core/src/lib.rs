//! `lince-core`: the contract every other lince crate builds on.
//!
//! This crate is deliberately platform-independent (no `windows` dependency),
//! so it compiles and tests anywhere and stays cheap to change.
//!
//! - [`Hit`], [`Kind`], [`Action`], [`Activation`]: what a search returns and
//!   what the user can do with it.
//! - [`Source`] and [`SourceRegistry`]: the extension point. Every searchable
//!   thing (apps, files, and future sources) implements [`Source`].
//! - [`rank`]: shared scoring so results from different sources compare fairly.
//! - [`usage`]: frequency/recency bonus for things the user opens often.
//! - [`config`]: versioned user configuration.
//! - [`i18n`]: embedded UI strings (English and Spanish).

pub mod config;
pub mod hit;
pub mod i18n;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod query;
pub mod rank;
pub mod source;
pub mod usage;

pub use config::Config;
pub use hit::{Action, Activation, Hit, Kind};
pub use i18n::I18n;
pub use query::{Cancel, CancelSource, Query};
pub use source::{Source, SourceRegistry};
pub use usage::UsageStore;

/// Boxed error type used across crate boundaries.
pub type Error = Box<dyn std::error::Error + Send + Sync + 'static>;
/// Result alias using [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;
