//! The Accessibility permission, which only screen search needs.
//!
//! macOS ties it to the exact program: lince is signed without a paid Apple
//! account, so an update looks like another program and loses it, although
//! the old entry stays in the list. A small file remembers that it was given
//! once, to be able to say so.

use std::ffi::c_void;
use std::path::PathBuf;

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

const SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

/// Why screen search cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// Never given.
    New,
    /// Given to an earlier version.
    Lost,
}

pub struct Permission {
    /// Exists since the permission was first seen.
    marker: PathBuf,
}

impl Permission {
    pub fn new(marker: PathBuf) -> Permission {
        Permission { marker }
    }

    pub fn check(&self) -> Result<(), Missing> {
        // SAFETY: plain query.
        let given = unsafe { AXIsProcessTrusted() } != 0;
        self.judge(given)
    }

    fn judge(&self, given: bool) -> Result<(), Missing> {
        let seen = self.marker.exists();
        if !given {
            return Err(if seen { Missing::Lost } else { Missing::New });
        }
        if !seen && let Err(e) = crate::config_io::write_atomic(&self.marker, "") {
            eprintln!("lince: could not save {}: {e}", self.marker.display());
        }
        Ok(())
    }

    /// Put lince in the system's list and open the list.
    pub fn ask(&self) {
        let key = NSString::from_str("AXTrustedCheckOptionPrompt");
        let options = NSDictionary::from_slices(&[&*key], &[&*NSNumber::new_bool(true)]);
        // SAFETY: an NSDictionary is a CFDictionary; the key and its type are
        // the documented ones.
        unsafe { AXIsProcessTrustedWithOptions((&raw const *options).cast()) };
        match NSURL::URLWithString(&NSString::from_str(SETTINGS)) {
            Some(url) if NSWorkspace::sharedWorkspace().openURL(&url) => {}
            _ => eprintln!("lince: could not open System Settings"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_permission_is_told_from_a_new_one() {
        let dir = std::env::temp_dir().join(format!("lince-perm-{}", std::process::id()));
        let p = Permission::new(dir.join("accessibility"));
        assert_eq!(p.judge(false), Err(Missing::New));
        assert_eq!(p.judge(true), Ok(()));
        assert_eq!(p.judge(false), Err(Missing::Lost));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
