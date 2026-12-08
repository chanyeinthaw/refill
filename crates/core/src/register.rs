use crate::db::Db;
use crate::{data_dir, device, ipa};
use anyhow::{Context, bail};
use std::path::Path;

/// Deletes an IPA Refill copied in once its app is removed; never a user's original.
pub fn delete_stored(ipa: &str) -> anyhow::Result<()> {
    if Path::new(ipa).starts_with(data_dir()) {
        std::fs::remove_file(ipa)?;
    }
    Ok(())
}

/// Registers an unsigned IPA (copied into Refill's data dir so the source can move), signed by
/// `team`, and targets it at `devices`. Re-adding the same bundle ID only adds devices and keeps
/// its original team. Returns the app's name.
pub fn register(db: &Db, source: &Path, team: &str, devices: &[String]) -> anyhow::Result<String> {
    let paired = device::list()?;
    let chosen = devices
        .iter()
        .map(|udid| match paired.iter().find(|d| d.udid == *udid) {
            Some(d) => Ok(d),
            None => bail!("{udid} is not a paired device"),
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let unpacked = ipa::Unpacked::extract(source)?;
    let bundle_id = unpacked.bundles()?.0.bundle_id;
    let name = unpacked.app.file_stem().context("app has a name")?.to_string_lossy().into_owned();

    let app_id = match db.app_by_bundle_id(&bundle_id)? {
        Some(existing) => existing.id,
        None => {
            let dir = data_dir().join("ipas");
            std::fs::create_dir_all(&dir)?;
            let stored = dir.join(format!("{bundle_id}.ipa"));
            std::fs::copy(source, &stored)?;
            db.add_app(&name, &stored.to_string_lossy(), &bundle_id, team)?
        }
    };
    for d in chosen {
        db.add_target(app_id, &d.udid, &d.name)?;
        db.update_device(&d.udid, &d.name, &d.kind)?;
    }
    Ok(name)
}
