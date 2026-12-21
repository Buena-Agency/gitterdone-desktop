//! Whether the page may offer passkeys (Touch ID) in this app. WebKit shows the prompt itself, but only in
//! an app signed with the associated-domains entitlement, which comes with the provisioning profile
//! (tauri.push.conf.json); in any other build it refuses, so the page is told not to offer them.
use objc2_foundation::{NSBundle, NSOperatingSystemVersion, NSProcessInfo};

/// This build carries the profile, and macOS lets an app's web view use passkeys (13.3).
pub fn available() -> bool {
    let profile = std::path::Path::new(&NSBundle::mainBundle().bundlePath().to_string())
        .join("Contents/embedded.provisionprofile");
    let ventura = NSOperatingSystemVersion { majorVersion: 13, minorVersion: 3, patchVersion: 0 };
    profile.is_file() && NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(ventura)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_build_without_a_profile_has_no_passkeys() {
        assert!(!super::available());
    }
}
