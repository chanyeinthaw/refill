use crate::profile::{self, Profile};
use anyhow::anyhow;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

#[derive(Debug)]
pub enum ProvisionError {
    /// Another team owns this bundle ID; the IPA must be renamed.
    Unavailable,
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for ProvisionError {
    fn from(e: E) -> Self {
        Self::Other(e.into())
    }
}

/// Builds the template project as `bundle_id` for `udid` so Xcode registers the App ID and device
/// and fetches a team profile, then returns that profile.
///
/// Xcode reuses any cached profile that still matches, so cached profiles for this ID expiring
/// within `min_validity` are first moved to `stale_dir` to make Xcode fetch a new one.
/// Registering a new App ID counts against the free account's 10-per-week limit.
pub fn provision(
    template: &Path,
    team: &str,
    bundle_id: &str,
    udid: &str,
    min_validity: Duration,
) -> Result<Profile, ProvisionError> {
    let deadline = SystemTime::now() + min_validity;
    if let Some(p) = profile::find(team, bundle_id, udid)? {
        if p.expires() >= deadline {
            return Ok(p);
        }
        set_aside(&p)?;
    }

    let derived = tempfile::tempdir()?;
    let out = Command::new("/usr/bin/xcrun")
        .arg("xcodebuild")
        .arg("-project")
        .arg(template.join("Template.xcodeproj"))
        .args(["-scheme", "Template", "-destination"])
        .arg(format!("id={udid}"))
        .arg("-derivedDataPath")
        .arg(derived.path())
        .args(["-allowProvisioningUpdates", "-allowProvisioningDeviceRegistration"])
        .arg(format!("PRODUCT_BUNDLE_IDENTIFIER={bundle_id}"))
        .arg(format!("DEVELOPMENT_TEAM={team}"))
        .args(["CODE_SIGN_STYLE=Automatic", "build"])
        .output()?;
    if !out.status.success() {
        let log = String::from_utf8_lossy(&out.stdout);
        if log.contains("cannot be registered to your development team because it is not available") {
            return Err(ProvisionError::Unavailable);
        }
        let errors: Vec<_> = log.lines().filter(|l| l.contains("error:")).collect();
        return Err(anyhow!("provisioning {bundle_id} failed:\n{}", errors.join("\n")).into());
    }

    profile::find(team, bundle_id, udid)?.ok_or_else(|| {
        anyhow!("xcodebuild succeeded but no profile for {team}.{bundle_id} covers {udid}").into()
    })
}

/// Moves a profile out of Xcode's cache into `Refill/stale-profiles` (kept, not deleted).
fn set_aside(p: &Profile) -> anyhow::Result<()> {
    let dir = crate::data_dir().join("stale-profiles");
    std::fs::create_dir_all(&dir)?;
    let name = p.path.file_name().ok_or_else(|| anyhow!("profile path has no name"))?;
    std::fs::rename(&p.path, dir.join(name))?;
    Ok(())
}
