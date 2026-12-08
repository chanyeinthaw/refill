use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use refill_core::db::{self, Db};
use refill_core::pipeline::Signer;
use refill_core::{data_dir, device, ipa, refresh, register};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// The Xcode project built per bundle ID to make Xcode fetch profiles.
const TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../template");
/// How often the agent checks for due installs and reachable devices.
const POLL: Duration = Duration::from_secs(10 * 60);
/// How often the agent checks for a refresh requested from the UI.
const WAKE: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(name = "refill", about = "Keep free-account iOS apps signed and installed")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Store the signing team and identity.
    Setup {
        #[arg(long)]
        team: String,
        /// codesign identity, e.g. "Apple Development: you@example.com" or its SHA-1.
        #[arg(long)]
        identity: String,
    },
    /// List paired physical devices.
    Devices,
    /// Register an unsigned IPA and the devices to keep it installed on.
    Add {
        ipa: PathBuf,
        #[arg(long = "device", required = true)]
        devices: Vec<String>,
    },
    /// Show apps, devices, and install expiry.
    Status,
    /// Refresh every due target on a reachable device once.
    Refresh {
        /// Refresh even if the install isn't due.
        #[arg(long)]
        force: bool,
    },
    /// Run `refresh` forever. Meant for launchd.
    Agent,
    /// Install and start a LaunchAgent that runs `refill agent` at login.
    InstallAgent,
    /// Sign an IPA for a device without recording or installing it.
    Sign {
        ipa: PathBuf,
        #[arg(long)]
        device: String,
        /// Copy the signed .app here.
        #[arg(long)]
        out: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir())?;
    let db = Db::open(&data_dir().join("refill.db"))?;

    match Cli::parse().cmd {
        Cmd::Setup { team, identity } => {
            db.set_setting("team", &team)?;
            db.set_setting("identity", &identity)?;
        }
        Cmd::Devices => {
            for d in device::list()? {
                println!("{}  {}  ({})", d.udid, d.name, d.tunnel_state);
            }
        }
        Cmd::Add { ipa, devices } => {
            let name = register::register(&db, &ipa, &devices)?;
            println!("{name} → {}", devices.join(", "));
        }
        Cmd::Status => status(&db)?,
        Cmd::Refresh { force } => refresh_once(&db, force)?,
        Cmd::Agent => {
            let mut last = None::<Instant>;
            loop {
                let requested = db.take_refresh_request()?;
                if requested || last.is_none_or(|t| t.elapsed() >= POLL) {
                    if let Err(e) = refresh_once(&db, requested) {
                        eprintln!("refresh failed: {e:#}");
                    }
                    last = Some(Instant::now());
                }
                std::thread::sleep(WAKE);
            }
        }
        Cmd::InstallAgent => install_agent()?,
        Cmd::Sign { ipa, device, out } => {
            let (team, identity) = settings(&db)?;
            let signer = signer(&team, &identity);
            let app_id = ipa::Unpacked::extract(&ipa)?.bundles()?.0.bundle_id;
            let signed = signer.sign(&ipa, &device, &app_id, &|id| refresh::check_app_id(&db, &team, id))?;
            let dest = out.join(signed.unpacked.app.file_name().context("app has a name")?);
            let ok = Command::new("/usr/bin/ditto").arg(&signed.unpacked.app).arg(&dest).status()?;
            anyhow::ensure!(ok.success(), "copying to {}", dest.display());
            println!("signed {} → {} (expires {})", signed.bundle_ids.join(", "), dest.display(), date(db::unix(signed.expires)));
        }
    }
    Ok(())
}

fn status(db: &Db) -> anyhow::Result<()> {
    println!("new App IDs this week: {}/{}", db.app_ids_used()?, db::APP_ID_LIMIT);
    for t in db.targets()? {
        let expires = t.expires.map_or("never installed".into(), |e| format!("expires {}", date(e)));
        println!("{} ({})  {}  {expires}", t.app.name, t.app.bundle_id, t.device_name);
        if let Some(e) = t.last_error {
            println!("  last error: {}", e.lines().next().unwrap_or_default());
        }
    }
    Ok(())
}

fn refresh_once(db: &Db, force: bool) -> anyhow::Result<()> {
    let (team, identity) = settings(db)?;
    for o in refresh::run(db, &signer(&team, &identity), force)? {
        match o.result {
            Ok(()) => println!("{} on {}: installed", o.app, o.udid),
            Err(e) => eprintln!("{} on {}: {e:#}", o.app, o.udid),
        }
    }
    Ok(())
}

const AGENT_LABEL: &str = "dev.refill.agent";

/// Writes `~/Library/LaunchAgents/dev.refill.agent.plist` for this binary and (re)loads it.
/// A LaunchAgent, not a daemon: xcodebuild needs the user's Xcode account and keychain.
fn install_agent() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let home = std::env::var("HOME")?;
    let log = data_dir().join("agent.log");
    let mut plist = plist::Dictionary::new();
    plist.insert("Label".into(), AGENT_LABEL.into());
    plist.insert(
        "ProgramArguments".into(),
        plist::Value::Array(vec![exe.to_string_lossy().into_owned().into(), "agent".into()]),
    );
    plist.insert("RunAtLoad".into(), true.into());
    plist.insert("KeepAlive".into(), true.into());
    plist.insert("StandardOutPath".into(), log.to_string_lossy().into_owned().into());
    plist.insert("StandardErrorPath".into(), log.to_string_lossy().into_owned().into());
    let path = PathBuf::from(&home).join(format!("Library/LaunchAgents/{AGENT_LABEL}.plist"));
    plist::to_file_xml(&path, &plist)?;

    let uid = String::from_utf8(Command::new("/usr/bin/id").arg("-u").output()?.stdout)?;
    let domain = format!("gui/{}", uid.trim());
    // Unload a previous version; failing here just means it wasn't loaded.
    let _ = Command::new("/bin/launchctl").args(["bootout", &format!("{domain}/{AGENT_LABEL}")]).status();
    let ok = Command::new("/bin/launchctl").args(["bootstrap", &domain]).arg(&path).status()?;
    anyhow::ensure!(ok.success(), "launchctl bootstrap {domain} {} failed", path.display());
    println!("agent running; log at {}", log.display());
    Ok(())
}

fn settings(db: &Db) -> anyhow::Result<(String, String)> {
    match (db.setting("team")?, db.setting("identity")?) {
        (Some(t), Some(i)) => Ok((t, i)),
        _ => bail!("run `refill setup --team <TEAM> --identity <IDENTITY>` first"),
    }
}

fn signer<'a>(team: &'a str, identity: &'a str) -> Signer<'a> {
    Signer { template: Path::new(TEMPLATE), team, identity, min_validity: refresh::REFRESH_WITHIN }
}

/// Formats Unix seconds as an ISO 8601 UTC timestamp.
fn date(secs: i64) -> String {
    let t = UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
    plist::Date::from(t).to_xml_format()
}
