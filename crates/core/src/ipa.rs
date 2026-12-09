use crate::run;
use anyhow::{Context, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// An IPA unpacked into a temp dir. Dropping it deletes the files.
pub struct Unpacked {
    _dir: tempfile::TempDir,
    pub app: PathBuf,
}

/// An app or app extension: something that gets its own profile and entitlements.
#[derive(Debug)]
pub struct Bundle {
    pub path: PathBuf,
    pub bundle_id: String,
}

impl Bundle {
    fn read(path: PathBuf) -> anyhow::Result<Self> {
        let info: plist::Dictionary = plist::from_file(path.join("Info.plist"))
            .with_context(|| format!("reading {}/Info.plist", path.display()))?;
        let bundle_id = info
            .get("CFBundleIdentifier")
            .and_then(|v| v.as_string())
            .with_context(|| format!("{} has no CFBundleIdentifier", path.display()))?
            .to_owned();
        Ok(Self { path, bundle_id })
    }
}

impl Unpacked {
    /// Extracts with `ditto`, then strips AppleDouble files and extended attributes
    /// (`._*` files make installs fail).
    pub fn extract(ipa: &Path) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        run(Command::new("/usr/bin/ditto").args(["-x", "-k", "--norsrc"]).arg(ipa).arg(dir.path()))?;
        let _ = std::fs::remove_dir_all(dir.path().join("__MACOSX"));
        strip_apple_double(dir.path())?;
        run(Command::new("/usr/bin/xattr").arg("-cr").arg(dir.path()))?;

        let payload = dir.path().join("Payload");
        let apps: Vec<_> = std::fs::read_dir(&payload)
            .with_context(|| format!("{} has no Payload/", ipa.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .collect();
        let [app] = apps.as_slice() else {
            bail!("expected one .app in Payload/, found {}", apps.len());
        };
        Ok(Self { app: app.clone(), _dir: dir })
    }

    /// Rewrites `CFBundleIdentifier` in the app and every extension, replacing the `from` prefix
    /// with `to` (extensions must stay prefixed by the app's ID).
    pub fn rename(&self, from: &str, to: &str) -> anyhow::Result<()> {
        let (app, exts) = self.bundles()?;
        for b in exts.iter().chain([&app]) {
            let Some(rest) = b.bundle_id.strip_prefix(from) else {
                bail!("{} is not prefixed by {from}", b.bundle_id);
            };
            let path = b.path.join("Info.plist");
            let mut info: plist::Dictionary = plist::from_file(&path)?;
            info.insert("CFBundleIdentifier".into(), format!("{to}{rest}").into());
            plist::to_file_xml(&path, &info)?;
        }
        Ok(())
    }

    /// The app followed by its extensions (`PlugIns/*.appex`, `Extensions/*.appex`).
    pub fn bundles(&self) -> anyhow::Result<(Bundle, Vec<Bundle>)> {
        let mut exts = Vec::new();
        for sub in ["PlugIns", "Extensions"] {
            let Ok(entries) = std::fs::read_dir(self.app.join(sub)) else { continue };
            for e in entries {
                let path = e?.path();
                if path.extension().is_some_and(|x| x == "appex") {
                    exts.push(Bundle::read(path)?);
                }
            }
        }
        Ok((Bundle::read(self.app.clone())?, exts))
    }
}

/// The app's name and bundle ID, read from the IPA without unpacking it.
pub fn info(ipa: &Path) -> anyhow::Result<(String, String)> {
    let listing = String::from_utf8(run(Command::new("/usr/bin/unzip").arg("-Z1").arg(ipa))?)?;
    let plists: Vec<&str> = listing
        .lines()
        .filter(|l| {
            let mut parts = l.split('/');
            parts.next() == Some("Payload")
                && parts.next().is_some_and(|app| app.ends_with(".app"))
                && parts.next() == Some("Info.plist")
                && parts.next().is_none()
        })
        .collect();
    let [path] = plists.as_slice() else {
        bail!("{} isn't an IPA with one app in Payload/", ipa.display());
    };
    let info: plist::Dictionary = plist::from_bytes(&run(Command::new("/usr/bin/unzip").arg("-p").arg(ipa).arg(path))?)?;
    let bundle_id = info.get("CFBundleIdentifier").and_then(|v| v.as_string()).context("app has no CFBundleIdentifier")?;
    let name = path.split('/').nth(1).and_then(|app| app.strip_suffix(".app")).context("app has a name")?;
    Ok((name.to_owned(), bundle_id.to_owned()))
}

fn strip_apple_double(dir: &Path) -> anyhow::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let path = e.path();
        if e.file_name().to_string_lossy().starts_with("._") {
            std::fs::remove_file(&path)?;
        } else if e.file_type()?.is_dir() {
            strip_apple_double(&path)?;
        }
    }
    Ok(())
}
