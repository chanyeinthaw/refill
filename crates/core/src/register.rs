use crate::db::{App, Db};
use crate::pipeline::renamed;
use crate::{data_dir, device, icon, ipa};
use anyhow::bail;
use std::path::{Path, PathBuf};

/// Forgets an app entirely: its targets, history, the IPA Refill copied in (never a user's
/// original) and its icon. Doesn't touch devices.
pub fn remove(db: &Db, app_id: i64) -> anyhow::Result<()> {
    let ipa = db.remove_app(app_id)?;
    if Path::new(&ipa).starts_with(data_dir()) {
        std::fs::remove_file(&ipa)?;
    }
    let icon = icon::path(app_id);
    if icon.exists() {
        std::fs::remove_file(icon)?;
    }
    Ok(())
}

/// The registered app an IPA with `bundle_id` belongs to.
pub fn known(db: &Db, bundle_id: &str) -> anyhow::Result<Option<App>> {
    Ok(db.apps()?.into_iter().find(|a| is_app(a, bundle_id)))
}

/// Whether `bundle_id` is `app`'s, either as is or as Refill renamed it for the app's team.
fn is_app(app: &App, bundle_id: &str) -> bool {
    app.bundle_id == bundle_id || app.bundle_id == renamed(bundle_id, &app.team)
}

/// Registers an unsigned IPA (copied into Refill's data dir so the source can move), signed by
/// `team`, and targets it at `devices`. An IPA for an app Refill already keeps replaces it (see
/// [`replace`]) and keeps its original team. Returns the app's name.
pub fn register(db: &Db, source: &Path, team: &str, devices: &[String]) -> anyhow::Result<String> {
    let paired = device::list()?;
    let chosen = devices
        .iter()
        .map(|udid| match paired.iter().find(|d| d.udid == *udid) {
            Some(d) => Ok(d),
            None => bail!("{udid} is not a paired device"),
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let (name, bundle_id) = ipa::info(source)?;

    let app_id = match known(db, &bundle_id)? {
        Some(app) => {
            replace(db, &app, source)?;
            app.id
        }
        None => {
            let stored = store(source, &bundle_id)?;
            let id = db.add_app(&name, &stored.to_string_lossy(), &bundle_id, team)?;
            // The icon is cosmetic: an IPA without a loose icon PNG still registers.
            icon::extract(&stored, &icon::path(id))?;
            id
        }
    };
    for d in chosen {
        db.add_target(app_id, &d.udid, &d.name)?;
        db.update_device(&d.udid, &d.name, &d.kind)?;
    }
    Ok(name)
}

/// Swaps `app`'s IPA for an updated build of the same app and reinstalls it on every device.
pub fn replace(db: &Db, app: &App, source: &Path) -> anyhow::Result<()> {
    let (name, bundle_id) = ipa::info(source)?;
    if !is_app(app, &bundle_id) {
        bail!("{name} is {bundle_id}, not {}", app.bundle_id);
    }
    let stored = store(source, &bundle_id)?;
    let icon = icon::path(app.id);
    if icon.exists() {
        std::fs::remove_file(&icon)?;
    }
    icon::extract(&stored, &icon)?;
    db.replace_ipa(app.id, &name, &stored.to_string_lossy())
}

/// Copies an IPA into Refill's data dir, atomically so the agent never reads half a file.
fn store(source: &Path, bundle_id: &str) -> anyhow::Result<PathBuf> {
    let dir = data_dir().join("ipas");
    std::fs::create_dir_all(&dir)?;
    let stored = dir.join(format!("{bundle_id}.ipa"));
    let partial = dir.join(format!("{bundle_id}.ipa.partial"));
    std::fs::copy(source, &partial)?;
    std::fs::rename(&partial, &stored)?;
    Ok(stored)
}
