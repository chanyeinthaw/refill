//! Refill's pipeline: provision (xcodebuild) → re-sign (codesign) → install (devicectl).

pub mod account;
pub mod db;
pub mod device;
pub mod icon;
pub mod ipa;
pub mod login;
pub mod profile;
pub mod pipeline;
pub mod provision;
pub mod refresh;
pub mod register;
pub mod sign;
pub mod template;

use anyhow::{Context, bail};
use std::path::PathBuf;
use std::process::Command;

/// `~/Library/Application Support/Refill`: the database, copied IPAs, and set-aside profiles.
pub fn data_dir() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME is set");
    PathBuf::from(home).join("Library/Application Support/Refill")
}

/// Runs a command to completion and returns stdout. A non-zero exit becomes an error carrying its output.
pub(crate) fn run(cmd: &mut Command) -> anyhow::Result<Vec<u8>> {
    let out = cmd.output().with_context(|| format!("spawning {cmd:?}"))?;
    if !out.status.success() {
        bail!(
            "{cmd:?} exited with {}\n{}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    Ok(out.stdout)
}
