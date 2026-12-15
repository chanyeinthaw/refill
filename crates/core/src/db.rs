//! SQLite state shared by the agent and the UI. Times are Unix seconds.

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Free accounts may register this many new App IDs per rolling 7 days (extensions count).
pub const APP_ID_LIMIT: u32 = 10;
const WEEK: i64 = 7 * 24 * 3600;

pub struct Db(Connection);

#[derive(Debug, Clone)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub ipa: String,
    /// The ID the app is signed as; starts as the IPA's own and changes if renamed.
    pub bundle_id: String,
    /// The development team (account) the app is signed with.
    pub team: String,
}

#[derive(Debug)]
pub struct Target {
    pub app: App,
    pub udid: String,
    pub device_name: String,
    /// "iPhone", "iPad", …; empty until the device has been listed.
    pub device_kind: String,
    /// Profile expiry of the latest successful install, if any.
    pub expires: Option<i64>,
    pub last_error: Option<String>,
    /// When the agent last tried this target, successful or not.
    pub last_attempt: Option<i64>,
    /// What the agent is doing to this target right now, if anything.
    pub phase: Option<Phase>,
    /// Reinstall on the next tick even if not due ("Reinstall now").
    pub force: bool,
    /// Uninstall from the device on the next tick, then forget the target.
    pub uninstall: bool,
    /// The app was installed but is gone from the device: the user deleted it. Not refreshed
    /// until "Reinstall now".
    pub missing: bool,
}

/// A step of a refresh in progress, shown live in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Signing,
    Installing,
    Uninstalling,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Signing => "signing",
            Self::Installing => "installing",
            Self::Uninstalling => "uninstalling",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "signing" => Some(Self::Signing),
            "installing" => Some(Self::Installing),
            "uninstalling" => Some(Self::Uninstalling),
            _ => None,
        }
    }
}

pub fn now() -> i64 {
    unix(SystemTime::now())
}

pub fn unix(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS apps (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL,
                 ipa TEXT NOT NULL,
                 bundle_id TEXT NOT NULL UNIQUE
             );
             CREATE TABLE IF NOT EXISTS targets (
                 app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
                 udid TEXT NOT NULL,
                 device_name TEXT NOT NULL,
                 expires INTEGER,
                 last_error TEXT,
                 PRIMARY KEY (app_id, udid)
             );
             CREATE TABLE IF NOT EXISTS app_ids (bundle_id TEXT PRIMARY KEY, registered_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS installs (
                 app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
                 udid TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 error TEXT
             );",
        )?;
        // Columns added after the first schema. `user_version` counts applied migrations.
        let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            conn.execute_batch(
                "ALTER TABLE targets ADD COLUMN last_attempt INTEGER;
                 ALTER TABLE targets ADD COLUMN phase TEXT;
                 PRAGMA user_version = 1;",
            )?;
        }
        if version < 2 {
            // Accounts: apps and App IDs belong to a team. Before this there was one team, in settings.
            conn.execute_batch(
                "ALTER TABLE apps ADD COLUMN team TEXT NOT NULL DEFAULT '';
                 ALTER TABLE app_ids ADD COLUMN team TEXT NOT NULL DEFAULT '';
                 UPDATE apps SET team = COALESCE((SELECT value FROM settings WHERE key = 'team'), '');
                 UPDATE app_ids SET team = COALESCE((SELECT value FROM settings WHERE key = 'team'), '');
                 DELETE FROM settings WHERE key IN ('team', 'identity');
                 PRAGMA user_version = 2;",
            )?;
        }
        if version < 3 {
            conn.execute_batch(
                "ALTER TABLE targets ADD COLUMN force INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 3;",
            )?;
        }
        if version < 4 {
            conn.execute_batch(
                "ALTER TABLE targets ADD COLUMN device_kind TEXT NOT NULL DEFAULT '';
                 PRAGMA user_version = 4;",
            )?;
        }
        if version < 5 {
            conn.execute_batch(
                "ALTER TABLE targets ADD COLUMN uninstall INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 5;",
            )?;
        }
        if version < 6 {
            conn.execute_batch(
                "ALTER TABLE targets ADD COLUMN missing INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 6;",
            )?;
        }
        Ok(Self(conn))
    }

    /// Changes whenever another connection commits. Cheap; lets the UI reload only on change.
    pub fn data_version(&self) -> anyhow::Result<i64> {
        Ok(self.0.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    pub fn add_app(&self, name: &str, ipa: &str, bundle_id: &str, team: &str) -> anyhow::Result<i64> {
        self.0.execute(
            "INSERT INTO apps (name, ipa, bundle_id, team) VALUES (?, ?, ?, ?)",
            [name, ipa, bundle_id, team],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn app_by_bundle_id(&self, bundle_id: &str) -> anyhow::Result<Option<App>> {
        Ok(self
            .0
            .query_row(
                "SELECT id, name, ipa, bundle_id, team FROM apps WHERE bundle_id = ?",
                [bundle_id],
                |r| Ok(App { id: r.get(0)?, name: r.get(1)?, ipa: r.get(2)?, bundle_id: r.get(3)?, team: r.get(4)? }),
            )
            .optional()?)
    }

    /// Updates a device's name and kind on every target, only writing when something changed
    /// (a write wakes every window's reload).
    pub fn update_device(&self, udid: &str, name: &str, kind: &str) -> anyhow::Result<()> {
        self.0.execute(
            "UPDATE targets SET device_name = ?2, device_kind = ?3
             WHERE udid = ?1 AND (device_name != ?2 OR device_kind != ?3)",
            params![udid, name, kind],
        )?;
        Ok(())
    }

    /// Asks the agent to uninstall the app from the device, then forget the target. Pass no
    /// `udid` for every device the app is on.
    pub fn request_uninstall(&self, app_id: i64, udid: Option<&str>) -> anyhow::Result<()> {
        self.0.execute(
            "UPDATE targets SET uninstall = 1, force = 0, last_error = NULL, last_attempt = NULL
             WHERE app_id = ?1 AND (?2 IS NULL OR udid = ?2)",
            params![app_id, udid],
        )?;
        Ok(())
    }

    /// Records whether an installed app was found deleted from its device.
    pub fn set_missing(&self, app_id: i64, udid: &str, missing: bool) -> anyhow::Result<()> {
        self.0.execute(
            "UPDATE targets SET missing = ? WHERE app_id = ? AND udid = ? AND missing != ?1",
            params![missing, app_id, udid],
        )?;
        Ok(())
    }

    /// Asks the agent to reinstall now, skipping the due check and any retry wait. The request
    /// stands until an install succeeds.
    pub fn request_reinstall(&self, app_id: i64, udid: &str) -> anyhow::Result<()> {
        self.0.execute(
            "UPDATE targets SET force = 1, last_error = NULL, last_attempt = NULL WHERE app_id = ? AND udid = ?",
            params![app_id, udid],
        )?;
        Ok(())
    }

    /// Points the app at a new IPA and reinstalls it on every device it's kept on.
    pub fn replace_ipa(&self, app_id: i64, name: &str, ipa: &str) -> anyhow::Result<()> {
        self.0.execute("UPDATE apps SET name = ?, ipa = ? WHERE id = ?", params![name, ipa, app_id])?;
        self.0.execute(
            "UPDATE targets SET force = 1, last_error = NULL, last_attempt = NULL WHERE app_id = ? AND uninstall = 0",
            [app_id],
        )?;
        Ok(())
    }

    /// Stops keeping the app on one device. The app stays registered, even with no devices.
    pub fn remove_target(&self, app_id: i64, udid: &str) -> anyhow::Result<()> {
        self.0.execute("DELETE FROM targets WHERE app_id = ? AND udid = ?", params![app_id, udid])?;
        Ok(())
    }

    /// Every registered app, by name, including ones on no device.
    pub fn apps(&self) -> anyhow::Result<Vec<App>> {
        let mut stmt = self.0.prepare("SELECT id, name, ipa, bundle_id, team FROM apps ORDER BY name, id")?;
        let rows = stmt.query_map([], |r| {
            Ok(App { id: r.get(0)?, name: r.get(1)?, ipa: r.get(2)?, bundle_id: r.get(3)?, team: r.get(4)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets an app and its targets and history. Returns its stored IPA path.
    pub fn remove_app(&self, app_id: i64) -> anyhow::Result<String> {
        let ipa = self.0.query_row("SELECT ipa FROM apps WHERE id = ?", [app_id], |r| r.get(0))?;
        self.0.execute("DELETE FROM apps WHERE id = ?", [app_id])?;
        Ok(ipa)
    }

    pub fn set_bundle_id(&self, app_id: i64, bundle_id: &str) -> anyhow::Result<()> {
        self.0.execute("UPDATE apps SET bundle_id = ? WHERE id = ?", params![bundle_id, app_id])?;
        Ok(())
    }

    /// Targets the app at a device. The free-account limit on apps per device isn't checked
    /// here: only the device knows its count (it refuses the install when full).
    pub fn add_target(&self, app_id: i64, udid: &str, device_name: &str) -> anyhow::Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO targets (app_id, udid, device_name) VALUES (?, ?, ?)",
            params![app_id, udid, device_name],
        )?;
        Ok(())
    }

    pub fn targets(&self) -> anyhow::Result<Vec<Target>> {
        let mut stmt = self.0.prepare(
            "SELECT a.id, a.name, a.ipa, a.bundle_id, a.team, t.udid, t.device_name, t.expires,
                    t.last_error, t.last_attempt, t.phase, t.force, t.device_kind, t.uninstall, t.missing
             FROM targets t JOIN apps a ON a.id = t.app_id ORDER BY a.name, t.udid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Target {
                app: App { id: r.get(0)?, name: r.get(1)?, ipa: r.get(2)?, bundle_id: r.get(3)?, team: r.get(4)? },
                udid: r.get(5)?,
                device_name: r.get(6)?,
                expires: r.get(7)?,
                last_error: r.get(8)?,
                last_attempt: r.get(9)?,
                phase: r.get::<_, Option<String>>(10)?.as_deref().and_then(Phase::parse),
                force: r.get(11)?,
                device_kind: r.get(12)?,
                uninstall: r.get(13)?,
                missing: r.get(14)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Another connection to the same database, for use on another thread.
    pub fn reopen(&self) -> anyhow::Result<Self> {
        Self::open(Path::new(self.0.path().context("database has no file path")?))
    }

    pub fn set_phase(&self, app_id: i64, udid: &str, phase: Phase) -> anyhow::Result<()> {
        self.0.execute(
            "UPDATE targets SET phase = ? WHERE app_id = ? AND udid = ?",
            params![phase.as_str(), app_id, udid],
        )?;
        Ok(())
    }

    /// Clears phases left behind by an agent that stopped mid-refresh.
    pub fn clear_phases(&self) -> anyhow::Result<()> {
        self.0.execute("UPDATE targets SET phase = NULL WHERE phase IS NOT NULL", [])?;
        Ok(())
    }

    /// Records an install attempt and ends its phase: success updates the expiry and settles a
    /// reinstall request, failure keeps both.
    pub fn record_install(&self, app_id: i64, udid: &str, result: Result<i64, &str>) -> anyhow::Result<()> {
        let (expires, error) = match result {
            Ok(e) => (Some(e), None),
            Err(e) => (None, Some(e)),
        };
        self.0.execute(
            "INSERT INTO installs (app_id, udid, at, error) VALUES (?, ?, ?, ?)",
            params![app_id, udid, now(), error],
        )?;
        self.0.execute(
            "UPDATE targets SET expires = COALESCE(?3, expires), last_error = ?4, last_attempt = ?5,
                    phase = NULL, force = force AND ?3 IS NULL, missing = missing AND ?3 IS NULL
             WHERE app_id = ?1 AND udid = ?2",
            params![app_id, udid, expires, error, now()],
        )?;
        Ok(())
    }

    /// Errors if `bundle_id` is not yet registered and `team`'s rolling-week App ID budget is spent.
    pub fn check_app_id(&self, team: &str, bundle_id: &str) -> anyhow::Result<()> {
        if self.known_app_id(bundle_id)? {
            return Ok(());
        }
        if self.app_ids_used(team)? >= APP_ID_LIMIT {
            bail!("registering {bundle_id} would exceed {APP_ID_LIMIT} new App IDs this week");
        }
        Ok(())
    }

    pub fn record_app_id(&self, team: &str, bundle_id: &str) -> anyhow::Result<()> {
        self.record_app_id_at(team, bundle_id, now())
    }

    /// Records an App ID; existing records keep their original time. Use 0 for IDs that
    /// predate Refill so they never count against the weekly budget.
    pub fn record_app_id_at(&self, team: &str, bundle_id: &str, at: i64) -> anyhow::Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO app_ids (bundle_id, registered_at, team) VALUES (?, ?, ?)",
            params![bundle_id, at, team],
        )?;
        Ok(())
    }

    /// New App IDs `team` registered in the last 7 days.
    pub fn app_ids_used(&self, team: &str) -> anyhow::Result<u32> {
        Ok(self.0.query_row(
            "SELECT COUNT(*) FROM app_ids WHERE team = ? AND registered_at > ?",
            params![team, now() - WEEK],
            |r| r.get(0),
        )?)
    }

    fn known_app_id(&self, bundle_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .0
            .query_row("SELECT 1 FROM app_ids WHERE bundle_id = ?", [bundle_id], |_| Ok(()))
            .optional()?
            .is_some())
    }
}
