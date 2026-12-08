use crate::ipa::Bundle;
use crate::profile::Profile;
use crate::run;
use std::path::Path;
use std::process::Command;

/// Signs a bundle inside-out: nested frameworks and dylibs (no entitlements), then the bundle
/// itself with `profile` embedded and its entitlements. Sign extensions before their app.
pub fn sign_bundle(bundle: &Bundle, profile: &Profile, identity: &str) -> anyhow::Result<()> {
    let frameworks = bundle.path.join("Frameworks");
    if let Ok(entries) = std::fs::read_dir(&frameworks) {
        for e in entries {
            let path = e?.path();
            if path.extension().is_some_and(|x| x == "framework" || x == "dylib") {
                codesign(&path, identity, None)?;
            }
        }
    }

    std::fs::copy(&profile.path, bundle.path.join("embedded.mobileprovision"))?;
    let ents = tempfile::NamedTempFile::new()?;
    plist::to_file_xml(ents.path(), &profile.signing_entitlements())?;
    codesign(&bundle.path, identity, Some(ents.path()))
}

fn codesign(path: &Path, identity: &str, entitlements: Option<&Path>) -> anyhow::Result<()> {
    let mut cmd = Command::new("/usr/bin/codesign");
    cmd.args(["-f", "-s", identity, "--timestamp=none", "--generate-entitlement-der"]);
    if let Some(e) = entitlements {
        cmd.arg("--entitlements").arg(e);
    }
    run(cmd.arg(path)).map(drop)
}

pub fn verify(app: &Path) -> anyhow::Result<()> {
    run(Command::new("/usr/bin/codesign").args(["--verify", "--strict", "--deep"]).arg(app)).map(drop)
}
