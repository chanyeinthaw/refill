//! SQLite state shared by the agent and the UI. Times are Unix seconds.

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Free accounts may register this many new App IDs per rolling 7 days (extensions count).
pub const APP_ID_LIMIT: u32 = 10;
/// Free accounts may have this many sideloaded apps on a device.
pub const APPS_PER_DEVICE: u32 = 3;
const WEEK: i64 = 7 * 24 * 3600;

pub struct Db(Connection);

#[derive(Debug)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub ipa: String,
    /// The ID the app is signed as; starts as the IPA's own and changes if renamed.
    pub bundle_id: String,
}

#[derive(Debug)]
pub struct Target {
    pub app: App,
    pub udid: String,
    pub device_name: String,
    /// Profile expiry of the latest successful install, if any.
    pub expires: Option<i64>,
    pub last_error: Option<String>,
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
        Ok(Self(conn))
    }

    pub fn setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.0.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            [key, value],
        )?;
        Ok(())
    }

    /// Asks the agent to run a forced refresh on its next wake.
    pub fn request_refresh(&self) -> anyhow::Result<()> {
        self.set_setting("refresh_requested", "1")
    }

    /// Clears and returns a pending refresh request.
    pub fn take_refresh_request(&self) -> anyhow::Result<bool> {
        Ok(self.0.execute("DELETE FROM settings WHERE key = 'refresh_requested'", [])? > 0)
    }

    pub fn add_app(&self, name: &str, ipa: &str, bundle_id: &str) -> anyhow::Result<i64> {
        self.0.execute(
            "INSERT INTO apps (name, ipa, bundle_id) VALUES (?, ?, ?)",
            [name, ipa, bundle_id],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn app_by_bundle_id(&self, bundle_id: &str) -> anyhow::Result<Option<App>> {
        Ok(self
            .0
            .query_row(
                "SELECT id, name, ipa, bundle_id FROM apps WHERE bundle_id = ?",
                [bundle_id],
                |r| Ok(App { id: r.get(0)?, name: r.get(1)?, ipa: r.get(2)?, bundle_id: r.get(3)? }),
            )
            .optional()?)
    }

    pub fn set_bundle_id(&self, app_id: i64, bundle_id: &str) -> anyhow::Result<()> {
        self.0.execute("UPDATE apps SET bundle_id = ? WHERE id = ?", params![bundle_id, app_id])?;
        Ok(())
    }

    /// Targets the app at a device, refusing a fourth app on the same device.
    pub fn add_target(&self, app_id: i64, udid: &str, device_name: &str) -> anyhow::Result<()> {
        let count: u32 = self.0.query_row(
            "SELECT COUNT(*) FROM targets WHERE udid = ? AND app_id != ?",
            params![udid, app_id],
            |r| r.get(0),
        )?;
        if count >= APPS_PER_DEVICE {
            bail!("{udid} already has {count} Refill apps; free accounts allow {APPS_PER_DEVICE}");
        }
        self.0.execute(
            "INSERT OR IGNORE INTO targets (app_id, udid, device_name) VALUES (?, ?, ?)",
            params![app_id, udid, device_name],
        )?;
        Ok(())
    }

    pub fn targets(&self) -> anyhow::Result<Vec<Target>> {
        let mut stmt = self.0.prepare(
            "SELECT a.id, a.name, a.ipa, a.bundle_id, t.udid, t.device_name, t.expires, t.last_error
             FROM targets t JOIN apps a ON a.id = t.app_id ORDER BY a.name, t.udid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Target {
                app: App { id: r.get(0)?, name: r.get(1)?, ipa: r.get(2)?, bundle_id: r.get(3)? },
                udid: r.get(4)?,
                device_name: r.get(5)?,
                expires: r.get(6)?,
                last_error: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records an install attempt: success updates the target's expiry, failure keeps it.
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
            "UPDATE targets SET expires = COALESCE(?3, expires), last_error = ?4 WHERE app_id = ?1 AND udid = ?2",
            params![app_id, udid, expires, error],
        )?;
        Ok(())
    }

    /// Errors if `bundle_id` is not yet registered and the rolling-week App ID budget is spent.
    pub fn check_app_id(&self, bundle_id: &str) -> anyhow::Result<()> {
        if self.known_app_id(bundle_id)? {
            return Ok(());
        }
        let used = self.app_ids_used()?;
        if used >= APP_ID_LIMIT {
            bail!("registering {bundle_id} would exceed {APP_ID_LIMIT} new App IDs this week");
        }
        Ok(())
    }

    pub fn record_app_id(&self, bundle_id: &str) -> anyhow::Result<()> {
        self.record_app_id_at(bundle_id, now())
    }

    /// Records an App ID; existing records keep their original time. Use 0 for IDs that
    /// predate Refill so they never count against the weekly budget.
    pub fn record_app_id_at(&self, bundle_id: &str, at: i64) -> anyhow::Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO app_ids (bundle_id, registered_at) VALUES (?, ?)",
            params![bundle_id, at],
        )?;
        Ok(())
    }

    /// New App IDs registered in the last 7 days.
    pub fn app_ids_used(&self) -> anyhow::Result<u32> {
        Ok(self.0.query_row(
            "SELECT COUNT(*) FROM app_ids WHERE registered_at > ?",
            [now() - WEEK],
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
