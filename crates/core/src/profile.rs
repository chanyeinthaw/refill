use crate::run;
use anyhow::Context;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// A decoded `.mobileprovision`. Only the fields Refill needs.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Profile {
    #[serde(rename = "UUID")]
    pub uuid: String,
    pub team_identifier: Vec<String>,
    pub creation_date: plist::Date,
    pub expiration_date: plist::Date,
    #[serde(default)]
    pub provisioned_devices: Vec<String>,
    pub entitlements: plist::Dictionary,
    #[serde(skip)]
    pub path: PathBuf,
}

impl Profile {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let xml = run(Command::new("/usr/bin/security").args(["cms", "-D", "-i"]).arg(path))?;
        let mut profile: Self =
            plist::from_bytes(&xml).with_context(|| format!("parsing {}", path.display()))?;
        profile.path = path.to_owned();
        Ok(profile)
    }

    /// `TEAMID.bundle.id`, or `TEAMID.*` for wildcard profiles.
    pub fn app_id(&self) -> Option<&str> {
        self.entitlements.get("application-identifier")?.as_string()
    }

    pub fn expires(&self) -> SystemTime {
        self.expiration_date.into()
    }

    /// Entitlements to sign with: the profile's own, with the wildcard keychain group narrowed
    /// to this app the way Xcode does it.
    pub fn signing_entitlements(&self) -> plist::Dictionary {
        let mut ents = self.entitlements.clone();
        if let Some(app_id) = self.app_id() {
            ents.insert(
                "keychain-access-groups".into(),
                plist::Value::Array(vec![app_id.into()]),
            );
        }
        ents
    }
}

/// Where Xcode keeps the profiles it fetches.
pub fn profiles_dir() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME is set");
    Path::new(&home).join("Library/Developer/Xcode/UserData/Provisioning Profiles")
}

/// Whether Xcode has ever fetched a profile for `team.bundle_id` (so the App ID already exists).
/// Includes profiles Refill set aside in `stale-profiles`.
pub fn any_cached(team: &str, bundle_id: &str) -> anyhow::Result<bool> {
    let want = format!("{team}.{bundle_id}");
    for dir in [profiles_dir(), crate::data_dir().join("stale-profiles")] {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "mobileprovision")
                && Profile::load(&path)?.app_id() == Some(want.as_str())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The newest unexpired profile for exactly `team.bundle_id` that includes `udid`.
pub fn find(team: &str, bundle_id: &str, udid: &str) -> anyhow::Result<Option<Profile>> {
    let want = format!("{team}.{bundle_id}");
    let now = SystemTime::now();
    let mut best: Option<Profile> = None;
    for entry in std::fs::read_dir(profiles_dir())? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "mobileprovision") {
            continue;
        }
        let p = Profile::load(&path)?;
        let matches = p.app_id() == Some(want.as_str())
            && p.expires() > now
            && p.provisioned_devices.iter().any(|d| d == udid);
        let newer = best
            .as_ref()
            .is_none_or(|b| SystemTime::from(p.creation_date) > SystemTime::from(b.creation_date));
        if matches && newer {
            best = Some(p);
        }
    }
    Ok(best)
}
