use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use refill_core::db::{self, Db};
use refill_core::account::{self, Account};
use refill_core::{data_dir, device, ipa, refresh, register};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Parser)]
/// Debugging companion to Refill.app, which is the main way to use Refill. Shares its database.
#[command(name = "refill", about = "Inspect and drive Refill from a terminal (the app is the main interface)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the accounts signed in to Xcode (Apple Development certificates in the keychain).
    Accounts,
    /// List paired physical devices.
    Devices,
    /// Register an unsigned IPA and the devices to keep it installed on. A new build of an app
    /// already registered replaces it.
    Add {
        ipa: PathBuf,
        /// Team ID or Apple ID to sign with; needed only with several accounts.
        #[arg(long)]
        account: Option<String>,
        #[arg(long = "device", required = true)]
        devices: Vec<String>,
    },
    /// Show apps, devices, and install expiry.
    Status,
    /// Refresh every due target on a paired device once (fails while an agent is running).
    Refresh {
        /// Refresh even if the install isn't due.
        #[arg(long)]
        force: bool,
    },
    /// Sign an IPA for a device without recording or installing it.
    Sign {
        ipa: PathBuf,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        device: String,
        /// Copy the signed .app here.
        #[arg(long)]
        out: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir())?;
    let db = Db::open(&refresh::db_path())?;

    match Cli::parse().cmd {
        Cmd::Accounts => {
            for a in account::list()? {
                println!("{}  {}  {}/{} App IDs this week", a.team, a.name, db.app_ids_used(&a.team)?, db::APP_ID_LIMIT);
            }
        }
        Cmd::Devices => {
            for d in device::list()? {
                println!("{}  {}  ({})", d.udid, d.name, d.tunnel_state);
            }
        }
        Cmd::Add { ipa, account, devices } => {
            let account = choose_account(account.as_deref())?;
            let name = register::register(&db, &ipa, &account.team, &devices)?;
            println!("{name} → {}", devices.join(", "));
        }
        Cmd::Status => status(&db)?,
        Cmd::Refresh { force } => refresh_once(&db, force)?,
        Cmd::Sign { ipa, account, device, out } => {
            let account = choose_account(account.as_deref())?;
            let template = refill_core::template::path()?;
            let signer = refresh::signer(&account, &template);
            let team = &account.team;
            let (_, app_id) = ipa::info(&ipa)?;
            let signed = signer.sign(&ipa, &device, &app_id, &|id| refresh::check_app_id(&db, team, id))?;
            let dest = out.join(signed.unpacked.app.file_name().context("app has a name")?);
            let ok = Command::new("/usr/bin/ditto").arg(&signed.unpacked.app).arg(&dest).status()?;
            anyhow::ensure!(ok.success(), "copying to {}", dest.display());
            println!("signed {} → {} (expires {})", signed.bundle_ids.join(", "), dest.display(), date(db::unix(signed.expires)));
        }
    }
    Ok(())
}

/// The account named by team ID or Apple ID, or the only one when not named.
fn choose_account(wanted: Option<&str>) -> anyhow::Result<Account> {
    let accounts = account::list()?;
    let names = || accounts.iter().map(|a| format!("{} ({})", a.name, a.team)).collect::<Vec<_>>().join(", ");
    match wanted {
        Some(w) => match accounts.iter().find(|a| a.team == w || a.name == w) {
            Some(a) => Ok(a.clone()),
            None => bail!("no account {w}; signed in: {}", names()),
        },
        None => match accounts.as_slice() {
            [a] => Ok(a.clone()),
            [] => bail!("no Apple Development certificate; sign in under Xcode → Settings → Accounts"),
            _ => bail!("several accounts; pass --account with one of: {}", names()),
        },
    }
}

fn status(db: &Db) -> anyhow::Result<()> {
    for t in db.targets()? {
        let expires = t.expires.map_or("never installed".into(), |e| format!("expires {}", date(e)));
        println!("{} ({}, team {})  {}  {expires}", t.app.name, t.app.bundle_id, t.app.team, t.device_name);
        if let Some(e) = t.last_error {
            println!("  last error: {}", e.lines().next().unwrap_or_default());
        }
    }
    Ok(())
}

fn refresh_once(db: &Db, force: bool) -> anyhow::Result<()> {
    let Some(_lock) = refresh::try_lock()? else {
        bail!("an agent is already refreshing (the LaunchAgent or an open Refill window)");
    };
    for o in refresh::run(db, force)? {
        match o.result {
            Ok(()) => println!("{} on {}: installed", o.app, o.device),
            Err(e) => eprintln!("{} on {}: {e:#}", o.app, o.device),
        }
    }
    Ok(())
}

/// Formats Unix seconds as an ISO 8601 UTC timestamp.
fn date(secs: i64) -> String {
    let t = UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
    plist::Date::from(t).to_xml_format()
}
