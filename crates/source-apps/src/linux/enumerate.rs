//! Lists the installed apps.

use crate::catalog::RawApp;

/// Every installed app, and whether the listing is complete.
pub(crate) fn enumerate() -> std::io::Result<(Vec<RawApp>, bool)> {
    Err(std::io::ErrorKind::Unsupported.into())
}
