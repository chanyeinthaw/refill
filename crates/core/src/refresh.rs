//! Keeping targets installed: which ones are due, refreshing them, and the agent loop that
//! does it continuously. Runs in `refill agent` (launchd) or inside the app, whichever holds
//! the agent lock.

use crate::db::{self, Db, Phase, Target};
use crate::pipeline::{Signed, Signer};
use crate::{account, data_dir, device, profile, template};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::time::Duration;

/// Refresh installs expiring within this window. Free profiles last 7 days, so this gives
/// four days of retries if a device is away.
pub const REFRESH_WITHIN: Duration = Duration::from_secs(3 * 24 * 3600);
/// Wait this long before retrying a target that failed (usually an unreachable device).
pub const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often the agent checks devices for apps the user deleted.
const CHECK_INSTALLED: Duration = Duration::from_secs(10 * 60);
/// How often the agent checks for due targets. Checking is a DB read; devices are only
/// listed when something is due.
const TICK: Duration = Duration::from_secs(3);

/// Outcome per target, for logging.
pub struct Outcome {
    pub app: String,
    pub device: String,
    pub result: anyhow::Result<()>,
}

/// Whether a target needs work: a reinstall request, an uninstall, or an install that is
/// missing or expiring soon; not in failure backoff.
pub fn is_due(t: &Target, now: i64) -> bool {
    let backing_off = t.last_error.is_some()
        && t.last_attempt.is_some_and(|a| a > now - RETRY_AFTER.as_secs() as i64);
    let expiring = t.expires.is_none_or(|e| e < now + REFRESH_WITHIN.as_secs() as i64);
    (t.force || t.uninstall || (expiring && !t.missing)) && !backing_off
}

pub fn signer<'a>(account: &'a account::Account, template: &'a Path) -> Signer<'a> {
    Signer {
        template,
        team: &account.team,
        identity: &account.identity,
        min_validity: REFRESH_WITHIN,
    }
}

/// Refreshes due targets (or all with `force`) on paired devices. Uninstalls, provisioning and
/// signing run one at a time, since they share Xcode's profile cache and the App ID budget.
/// Installs then run in parallel across devices, one at a time per device.
pub fn run(db: &Db, force: bool) -> anyhow::Result<Vec<Outcome>> {
    let now = db::now();
    let due: Vec<Target> = db.targets()?.into_iter().filter(|t| force || is_due(t, now)).collect();
    if due.is_empty() {
        return Ok(Vec::new());
    }
    let accounts = account::list()?;
    let template = template::path()?;
    let paired: Vec<String> = device::list()?.into_iter().map(|d| d.udid).collect();

    let mut outcomes = Vec::new();
    let mut signed: BTreeMap<String, Vec<(Target, Signed)>> = BTreeMap::new();
    for t in due.into_iter().filter(|t| paired.contains(&t.udid)) {
        if t.uninstall {
            if let Err(e) = uninstall_one(db, &t) {
                db.record_install(t.app.id, &t.udid, Err(&format!("{e:#}")))?;
                outcomes.push(Outcome { app: t.app.name, device: t.device_name, result: Err(e) });
            }
            continue;
        }
        // A scheduled refresh of an installed app first checks it's still there, so an app the
        // user deleted since the last check isn't put back. "Reinstall now" skips this.
        if t.expires.is_some() && !t.force
            && let Ok(installed) = device::installed_apps(&t.udid)
            && !installed.contains(&t.app.bundle_id)
        {
            db.set_missing(t.app.id, &t.udid, true)?;
            continue;
        }
        let result = match accounts.iter().find(|a| a.team == t.app.team) {
            Some(a) => sign_one(db, &signer(a, &template), &t),
            None => Err(anyhow::anyhow!("not signed in to team {} in Xcode", t.app.team)),
        };
        match result {
            Ok(s) => signed.entry(t.udid.clone()).or_default().push((t, s)),
            Err(e) => outcomes.push(record(db, t, Err(e))?),
        }
    }

    std::thread::scope(|scope| {
        let mut devices = Vec::new();
        for batch in signed.into_values() {
            let db = db.reopen()?;
            devices.push(scope.spawn(move || install_batch(db, batch)));
        }
        for d in devices {
            outcomes.extend(d.join().expect("install thread panicked")?);
        }
        Ok(outcomes)
    })
}

/// Provisions and signs one target for its device.
fn sign_one(db: &Db, signer: &Signer, t: &Target) -> anyhow::Result<Signed> {
    db.set_phase(t.app.id, &t.udid, Phase::Signing)?;
    let signed = signer.sign(t.app.ipa.as_ref(), &t.udid, &t.app.bundle_id, &|id| {
        check_app_id(db, signer.team, id)
    })?;
    for id in &signed.bundle_ids {
        db.record_app_id(signer.team, id)?;
    }
    if signed.bundle_ids[0] != t.app.bundle_id {
        db.set_bundle_id(t.app.id, &signed.bundle_ids[0])?;
    }
    Ok(signed)
}

/// Installs signed targets that share a device, in order, on the calling thread.
fn install_batch(db: Db, batch: Vec<(Target, Signed)>) -> anyhow::Result<Vec<Outcome>> {
    batch
        .into_iter()
        .map(|(t, signed)| {
            db.set_phase(t.app.id, &t.udid, Phase::Installing)?;
            let result = device::install(&t.udid, &signed.unpacked.app).map(|()| db::unix(signed.expires));
            record(&db, t, result)
        })
        .collect()
}

/// Records an install attempt's result (new expiry or error) and returns it for logging.
fn record(db: &Db, t: Target, result: anyhow::Result<i64>) -> anyhow::Result<Outcome> {
    match &result {
        Ok(expires) => db.record_install(t.app.id, &t.udid, Ok(*expires))?,
        Err(e) => db.record_install(t.app.id, &t.udid, Err(&format!("{e:#}")))?,
    }
    Ok(Outcome { app: t.app.name, device: t.device_name, result: result.map(drop) })
}

/// Marks installed targets whose app is no longer on the device (the user deleted it), and
/// clears the mark when it's back. Devices that can't be reached are skipped.
pub fn check_installed(db: &Db) -> anyhow::Result<()> {
    let targets: Vec<Target> = db
        .targets()?
        .into_iter()
        .filter(|t| t.expires.is_some() && t.phase.is_none() && !t.uninstall)
        .collect();
    let mut udids: Vec<&str> = targets.iter().map(|t| t.udid.as_str()).collect();
    udids.sort_unstable();
    udids.dedup();
    for udid in udids {
        let Ok(installed) = device::installed_apps(udid) else { continue };
        for t in targets.iter().filter(|t| t.udid == udid) {
            db.set_missing(t.app.id, udid, !installed.contains(&t.app.bundle_id))?;
        }
    }
    Ok(())
}

/// Uninstalls one target (skipping the device if the app was never installed or is already
/// gone) and forgets it. The app stays registered.
fn uninstall_one(db: &Db, t: &Target) -> anyhow::Result<()> {
    if t.expires.is_some() && !t.missing {
        db.set_phase(t.app.id, &t.udid, Phase::Uninstalling)?;
        device::uninstall(&t.udid, &t.app.bundle_id)?;
    }
    db.remove_target(t.app.id, &t.udid)
}

/// Refuses a bundle ID that would be a new App ID past the weekly budget. IDs Xcode already
/// has profiles for predate Refill and are recorded as free.
pub fn check_app_id(db: &Db, team: &str, id: &str) -> anyhow::Result<()> {
    if profile::any_cached(team, id)? {
        db.record_app_id_at(team, id, 0)?;
    }
    db.check_app_id(team, id)
}

/// Runs forever: waits for the agent lock (one worker across running copies of Refill), then
/// refreshes due targets every [`TICK`] and checks for apps deleted on devices every
/// [`CHECK_INSTALLED`]. Errors are logged, never fatal.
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
    let mut checked: Option<std::time::Instant> = None;
    loop {
        if checked.is_none_or(|t| t.elapsed() >= CHECK_INSTALLED) {
            if let Err(e) = check_installed(&db) {
                log(&format!("checking installed apps: {e:#}"));
            }
            checked = Some(std::time::Instant::now());
        }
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
