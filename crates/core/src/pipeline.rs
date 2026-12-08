use crate::ipa::Unpacked;
use crate::provision::{ProvisionError, provision};
use crate::sign;
use anyhow::Context;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Account and machine settings shared by every run.
pub struct Signer<'a> {
    pub template: &'a Path,
    pub team: &'a str,
    /// codesign identity name or SHA-1.
    pub identity: &'a str,
    /// Cached profiles expiring sooner than this are set aside so Xcode fetches fresh ones.
    pub min_validity: Duration,
}

/// An IPA re-signed for one device, ready to install.
pub struct Signed {
    pub unpacked: Unpacked,
    /// Bundle IDs signed, app first. Differ from the IPA's when renamed.
    pub bundle_ids: Vec<String>,
    /// Earliest profile expiry across app and extensions: when the install stops launching.
    pub expires: SystemTime,
}

/// The ID used when another team owns `original`. Deterministic so reruns reuse the same App ID.
pub fn renamed(original: &str, team: &str) -> String {
    format!("{original}.{}", team.to_lowercase())
}

impl Signer<'_> {
    /// Provisions every bundle in the IPA for `udid` and re-signs it as `app_id` (the IPA's own ID
    /// or a previous [`renamed`] one). If `app_id` belongs to another team, switches to
    /// [`renamed`] once. `before_provision` runs before each bundle ID is provisioned so callers
    /// can refuse IDs that would exceed the App ID limit.
    pub fn sign(
        &self,
        ipa: &Path,
        udid: &str,
        app_id: &str,
        before_provision: &dyn Fn(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<Signed> {
        let unpacked = Unpacked::extract(ipa)?;
        let original = unpacked.bundles()?.0.bundle_id;
        if app_id != original {
            unpacked.rename(&original, app_id)?;
        }

        let provision_one = |id: &str| -> Result<_, ProvisionError> {
            before_provision(id)?;
            provision(self.template, self.team, id, udid, self.min_validity)
        };

        let app_profile = match provision_one(app_id) {
            Ok(p) => p,
            Err(ProvisionError::Unavailable) if app_id == original => {
                let to = renamed(&original, self.team);
                unpacked.rename(&original, &to)?;
                provision_one(&to).map_err(|e| err(e, &to))?
            }
            Err(e) => return Err(err(e, app_id)),
        };

        let (app, exts) = unpacked.bundles()?;
        let mut expires = app_profile.expires();
        for ext in &exts {
            let p = provision_one(&ext.bundle_id).map_err(|e| err(e, &ext.bundle_id))?;
            expires = expires.min(p.expires());
            sign::sign_bundle(ext, &p, self.identity)?;
        }
        sign::sign_bundle(&app, &app_profile, self.identity)?;
        sign::verify(&unpacked.app).context("verifying signature")?;

        let bundle_ids = [&app].into_iter().chain(&exts).map(|b| b.bundle_id.clone()).collect();
        Ok(Signed { unpacked, bundle_ids, expires })
    }
}

fn err(e: ProvisionError, id: &str) -> anyhow::Error {
    match e {
        ProvisionError::Unavailable => anyhow::anyhow!("{id} is owned by another team"),
        ProvisionError::Other(e) => e,
    }
}
