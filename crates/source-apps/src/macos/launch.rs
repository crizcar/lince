//! Opens apps and files, shows them in the file manager and copies paths.

use std::fmt;

use lince_core::{Action, Activation, I18n};

/// Why [`execute`] failed. `Display` is English, for logs; the user sees
/// [`LaunchError::localized`].
#[derive(Debug)]
pub enum LaunchError {
    /// The system refused to open the item: its message.
    Open(String),
}

impl LaunchError {
    /// The message in the UI language, without the name of the item.
    pub fn localized(&self, _i18n: &I18n) -> String {
        match self {
            LaunchError::Open(e) => e.clone(),
        }
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Open(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Perform `how` on `action`.
pub fn execute(_action: &Action, _how: Activation) -> Result<(), LaunchError> {
    Err(LaunchError::Open("not implemented".into()))
}
