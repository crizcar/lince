//! Start lince at login.

use lince_core::I18n;

/// Returns extra text to print. Errors are already translated.
pub fn install(_i18n: &I18n) -> Result<String, String> {
    Err("not implemented".into())
}

pub fn uninstall() -> Result<String, String> {
    Err("not implemented".into())
}
