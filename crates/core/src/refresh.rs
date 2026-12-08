//! Keeping targets installed: which ones are due, refreshing them, and the agent loop that
//! does it continuously. Runs in `refill agent` (launchd) or inside the app, whichever holds
//! the agent lock.

use crate::db::{self, Db, Phase, Target};
use crate::pipeline::Signer;
use crate::{data_dir, device, profile};
use anyhow::bail;
use std::fs::File;
use std::path::Path;
use std::time::Duration;

/// Refresh installs expiring within this window. Free profiles last 7 days, so this gives
/// four days of retries if a device is away.
pub const REFRESH_WITHIN: Duration = Duration::from_secs(3 * 24 * 3600);
/// Wait this long before retrying a target that failed (usually an unreachable device).
pub const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often the agent checks for due targets. Checking is a DB read; devices are only
/// listed when something is due.
const TICK: Duration = Duration::from_secs(3);
/// The Xcode project built per bundle ID to make Xcode fetch profiles.
pub const TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../template");

/// Outcome per target, for logging.
pub struct Outcome {
    pub app: String,
    pub device: String,
    pub result: anyhow::Result<()>,
}

/// Whether a target needs work: never installed or expiring soon, and not in failure backoff.
pub fn is_due(t: &Target, now: i64) -> bool {
    let expiring = t.expires.is_none_or(|e| e < now + REFRESH_WITHIN.as_secs() as i64);
    let backing_off = t.last_error.is_some()
        && t.last_attempt.is_some_and(|a| a > now - RETRY_AFTER.as_secs() as i64);
    expiring && !backing_off
}

/// The stored team and identity, as a signer.
pub fn settings(db: &Db) -> anyhow::Result<(String, String)> {
    match (db.setting("team")?, db.setting("identity")?) {
        (Some(t), Some(i)) => Ok((t, i)),
        _ => bail!("run `refill setup --team <TEAM> --identity <IDENTITY>` first"),
    }
}

pub fn signer<'a>(team: &'a str, identity: &'a str) -> Signer<'a> {
    Signer { template: Path::new(TEMPLATE), team, identity, min_validity: REFRESH_WITHIN }
}

/// Refreshes due targets (or all with `force`) on paired devices, one at a time.
pub fn run(db: &Db, force: bool) -> anyhow::Result<Vec<Outcome>> {
    let now = db::now();
    let due: Vec<Target> = db.targets()?.into_iter().filter(|t| force || is_due(t, now)).collect();
    if due.is_empty() {
        return Ok(Vec::new());
    }
    let (team, identity) = settings(db)?;
    let signer = signer(&team, &identity);
    let paired: Vec<String> = device::list()?.into_iter().map(|d| d.udid).collect();

    let mut outcomes = Vec::new();
    for t in due.into_iter().filter(|t| paired.contains(&t.udid)) {
        let result = refresh_one(db, &signer, &t);
        match &result {
            Ok(expires) => db.record_install(t.app.id, &t.udid, Ok(*expires))?,
            Err(e) => db.record_install(t.app.id, &t.udid, Err(&format!("{e:#}")))?,
        }
        outcomes.push(Outcome { app: t.app.name, device: t.device_name, result: result.map(drop) });
    }
    Ok(outcomes)
}

/// Signs and installs one target; returns the new expiry.
fn refresh_one(db: &Db, signer: &Signer, t: &Target) -> anyhow::Result<i64> {
    db.set_phase(t.app.id, &t.udid, Phase::Signing)?;
    let signed = signer.sign(t.app.ipa.as_ref(), &t.udid, &t.app.bundle_id, &|id| {
        check_app_id(db, signer.team, id)
    })?;
    for id in &signed.bundle_ids {
        db.record_app_id(id)?;
    }
    if signed.bundle_ids[0] != t.app.bundle_id {
        db.set_bundle_id(t.app.id, &signed.bundle_ids[0])?;
    }
    db.set_phase(t.app.id, &t.udid, Phase::Installing)?;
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

/// Runs forever: waits for the agent lock (one worker across the LaunchAgent and open app
/// windows), then refreshes due targets every [`TICK`]. Errors are logged, never fatal.
pub fn agent(log: impl Fn(&str)) -> ! {
    let lock = loop {
        match try_lock() {
            Ok(Some(lock)) => break lock,
            Ok(None) => {}
            Err(e) => log(&format!("agent lock: {e:#}")),
        }
        std::thread::sleep(Duration::from_secs(30));
    };
    let _held = lock;
    let db = loop {
        match Db::open(&db_path()).and_then(|db| db.clear_phases().map(|()| db)) {
            Ok(db) => break db,
            Err(e) => log(&format!("opening database: {e:#}")),
        }
        std::thread::sleep(Duration::from_secs(30));
    };
    loop {
        match run(&db, false) {
            Ok(outcomes) => {
                for o in outcomes {
                    match o.result {
                        Ok(()) => log(&format!("{} on {}: installed", o.app, o.device)),
                        Err(e) => log(&format!("{} on {}: {e:#}", o.app, o.device)),
                    }
                }
            }
            Err(e) => log(&format!("refresh: {e:#}")),
        }
        std::thread::sleep(TICK);
    }
}

pub fn db_path() -> std::path::PathBuf {
    data_dir().join("refill.db")
}

/// The agent lock, if no other process holds it. Released when the file is dropped.
pub fn try_lock() -> anyhow::Result<Option<File>> {
    std::fs::create_dir_all(data_dir())?;
    let file = File::create(data_dir().join("agent.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
