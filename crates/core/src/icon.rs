//! App icons, pulled from registered IPAs for display.

use crate::{data_dir, run};
use anyhow::Context;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where an app's icon is stored once extracted.
pub fn path(app_id: i64) -> PathBuf {
    data_dir().join("icons").join(format!("{app_id}.png"))
}

/// Extracts the app's largest loose icon PNG (`AppIcon60x60@2x.png` and friends, which Xcode
/// writes next to `Assets.car`) into a standard PNG at `dest`. iOS icon PNGs are Apple's
/// "crushed" variant that most decoders reject; `sips` converts them. Returns false when the
/// IPA has no loose icon.
pub fn extract(ipa: &Path, dest: &Path) -> anyhow::Result<bool> {
    let listing = String::from_utf8(run(Command::new("/usr/bin/unzip").arg("-Z1").arg(ipa))?)?;
    // Only files directly inside the .app (not in extensions or bundles).
    let icons: Vec<&str> = listing
        .lines()
        .filter(|l| {
            let mut parts = l.split('/');
            parts.next() == Some("Payload")
                && parts.next().is_some_and(|app| app.ends_with(".app"))
                && parts.next().is_some_and(|f| f.starts_with("AppIcon") && f.ends_with(".png"))
                && parts.next().is_none()
        })
        .collect();
    let rank = |name: &str| ["60x60@3x", "76x76@2x", "60x60@2x", "83.5x83.5@2x"].iter().position(|s| name.contains(s));
    let Some(best) = icons.iter().min_by_key(|n| rank(n).unwrap_or(usize::MAX)) else {
        return Ok(false);
    };

    let crushed = tempfile::Builder::new().suffix(".png").tempfile()?;
    std::fs::write(crushed.path(), run(Command::new("/usr/bin/unzip").arg("-p").arg(ipa).arg(best))?)?;
    std::fs::create_dir_all(dest.parent().context("icon path has a parent")?)?;
    run(Command::new("/usr/bin/sips").args(["-s", "format", "png"]).arg(crushed.path()).arg("--out").arg(dest))?;
    Ok(true)
}
