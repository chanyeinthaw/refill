//! "Open at login": a LaunchAgent that starts Refill hidden when the user logs in, so refreshes
//! keep running with no window. A LaunchAgent, not a daemon: xcodebuild needs the user's Xcode
//! account and keychain.

use std::path::{Path, PathBuf};

const LABEL: &str = "dev.refill.app";

fn plist_path() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME is set");
    Path::new(&home).join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

pub fn enabled() -> bool {
    plist_path().exists()
}

/// Registers `exe --hidden` to run at login, or unregisters it. Takes effect at the next login;
/// it doesn't start a second copy now.
pub fn set(enabled: bool, exe: &Path) -> anyhow::Result<()> {
    let path = plist_path();
    if !enabled {
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        return Ok(());
    }
    let mut plist = plist::Dictionary::new();
    plist.insert("Label".into(), LABEL.into());
    plist.insert(
        "ProgramArguments".into(),
        plist::Value::Array(vec![exe.to_string_lossy().into_owned().into(), "--hidden".into()]),
    );
    plist.insert("RunAtLoad".into(), true.into());
    let log = crate::data_dir().join("refill.log").to_string_lossy().into_owned();
    plist.insert("StandardOutPath".into(), log.clone().into());
    plist.insert("StandardErrorPath".into(), log.into());
    std::fs::create_dir_all(path.parent().expect("LaunchAgents has a parent"))?;
    plist::to_file_xml(&path, &plist)?;
    Ok(())
}
