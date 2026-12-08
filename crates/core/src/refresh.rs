//! One refresh pass: re-sign and reinstall every target on a reachable device whose install
//! expires soon. The agent runs this on a timer; the UI can request one by touching the DB.

use crate::db::{self, Db};
use crate::pipeline::Signer;
use crate::{device, profile};
use std::time::Duration;

/// Refresh installs expiring within this window. Free profiles last 7 days, so this gives
/// four days of retries if a device is away.
pub const REFRESH_WITHIN: Duration = Duration::from_secs(3 * 24 * 3600);

/// Outcome per target, for logging.
pub struct Outcome {
    pub app: String,
    pub udid: String,
    pub result: anyhow::Result<()>,
}

pub fn run(db: &Db, signer: &Signer, force: bool) -> anyhow::Result<Vec<Outcome>> {
    let paired: Vec<String> = device::list()?.into_iter().map(|d| d.udid).collect();
    let due = db::now() + REFRESH_WITHIN.as_secs() as i64;
    let mut outcomes = Vec::new();

    for t in db.targets()? {
        let needs = force || t.expires.is_none_or(|e| e < due);
        if !needs || !paired.contains(&t.udid) {
            continue;
        }
        let result = refresh_one(db, signer, &t);
        let recorded = match &result {
            Ok(expires) => db.record_install(t.app.id, &t.udid, Ok(*expires)),
            Err(e) => db.record_install(t.app.id, &t.udid, Err(&format!("{e:#}"))),
        };
        recorded?;
        outcomes.push(Outcome { app: t.app.name, udid: t.udid, result: result.map(drop) });
    }
    Ok(outcomes)
}

/// Signs and installs one target; returns the new expiry.
fn refresh_one(db: &Db, signer: &Signer, t: &db::Target) -> anyhow::Result<i64> {
    let signed = signer.sign(t.app.ipa.as_ref(), &t.udid, &t.app.bundle_id, &|id| {
        check_app_id(db, signer.team, id)
    })?;
    for id in &signed.bundle_ids {
        db.record_app_id(id)?;
    }
    if signed.bundle_ids[0] != t.app.bundle_id {
        db.set_bundle_id(t.app.id, &signed.bundle_ids[0])?;
    }
    device::install(&t.udid, &signed.unpacked.app)?;
    Ok(db::unix(signed.expires))
}

/// Refuses a bundle ID that would be a new App ID past the weekly budget. IDs Xcode already
/// has profiles for predate Refill and are recorded as free.
pub fn check_app_id(db: &Db, team: &str, id: &str) -> anyhow::Result<()> {
    if profile::any_cached(team, id)? {
        db.record_app_id_at(id, 0)?;
    }
    db.check_app_id(id)
}
