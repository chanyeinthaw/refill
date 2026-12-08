//! The Xcode project Refill builds per bundle ID so Xcode fetches a provisioning profile. Its
//! files are compiled in and written to the data dir, so an installed Refill.app needs no
//! source checkout.

use crate::data_dir;
use std::path::PathBuf;

const FILES: &[(&str, &str)] = &[
    (
        "Template.xcodeproj/project.pbxproj",
        include_str!("../../../template/Template.xcodeproj/project.pbxproj"),
    ),
    (
        "Template.xcodeproj/project.xcworkspace/contents.xcworkspacedata",
        include_str!("../../../template/Template.xcodeproj/project.xcworkspace/contents.xcworkspacedata"),
    ),
    ("Template/App.swift", include_str!("../../../template/Template/App.swift")),
];

/// Writes the template project if it's missing or stale and returns its directory.
pub fn path() -> anyhow::Result<PathBuf> {
    let dir = data_dir().join("template");
    for (name, contents) in FILES {
        let file = dir.join(name);
        if std::fs::read_to_string(&file).is_ok_and(|c| c == *contents) {
            continue;
        }
        std::fs::create_dir_all(file.parent().expect("template files are in a directory"))?;
        std::fs::write(&file, contents)?;
    }
    Ok(dir)
}
