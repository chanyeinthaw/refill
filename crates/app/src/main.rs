//! Refill's window: registered apps, the devices they're kept on, and live refresh status.
//! It also runs the refresh agent in-process unless the LaunchAgent already holds the lock.

#![forbid(unsafe_code)]

use refill_core::account::{self, Account};
use refill_core::db::{self, Db, Phase, Target};
use refill_core::{data_dir, device, refresh, register};
use rune::{App, AppHandle, AppSpec, Chrome, ColorScheme, Cx, El, FileDialogOptions, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Checkbox, IconButton, IconButtonVariant, Kit, RadioGroup, RadioItem,
    Select, Toolbar,
};
use rune_theme_opencode::icons;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the window checks whether the database changed.
const POLL: Duration = Duration::from_millis(500);
/// Reload at least this often so relative times ("6 days") and accounts stay current.
const MAX_STALE: Duration = Duration::from_secs(60);
/// The account menu's last item.
const ADD_ACCOUNT: &str = "Add account…";

#[derive(Default)]
struct Snapshot {
    /// Accounts signed in to Xcode, with their App IDs used this week.
    accounts: Vec<(Account, u32)>,
    targets: Vec<Target>,
}

impl Snapshot {
    /// The account's Apple ID, or its team ID if it's no longer signed in.
    fn account_name<'a>(&'a self, team: &'a str) -> &'a str {
        self.accounts.iter().find(|(a, _)| a.team == team).map_or(team, |(a, _)| &a.name)
    }

    /// The account with the most App IDs left this week.
    fn roomiest(&self) -> Option<&Account> {
        self.accounts.iter().min_by_key(|(_, used)| *used).map(|(a, _)| a)
    }
}

/// An IPA picked in the Open dialog, waiting for device selection.
struct Pending {
    ipa: PathBuf,
    /// Paired devices as (UDID, name); None while listing.
    devices: Option<Vec<(String, String)>>,
    chosen: Vec<String>,
    /// The account to sign with.
    team: Option<String>,
}

struct State {
    handle: AppHandle<State>,
    snap: Snapshot,
    pending: Option<Pending>,
    adding: bool,
    account_menu: bool,
    error: Option<String>,
}

fn read(db: &Db, accounts: &[Account]) -> anyhow::Result<Snapshot> {
    let accounts = accounts
        .iter()
        .map(|a| Ok((a.clone(), db.app_ids_used(&a.team)?)))
        .collect::<anyhow::Result<_>>()?;
    Ok(Snapshot { accounts, targets: db.targets()? })
}

/// Pushes a new snapshot into the window whenever the database changes, and rereads the
/// keychain's accounts every [`MAX_STALE`].
fn watch(handle: AppHandle<State>) -> anyhow::Result<()> {
    let db = Db::open(&refresh::db_path())?;
    let mut seen = None;
    let mut accounts = account::list()?;
    let mut loaded = Instant::now();
    loop {
        let version = db.data_version()?;
        let stale = loaded.elapsed() >= MAX_STALE;
        if seen != Some(version) || stale {
            if stale {
                accounts = account::list()?;
            }
            seen = Some(version);
            loaded = Instant::now();
            let snap = read(&db, &accounts)?;
            handle.update(move |s, _| s.snap = snap);
        }
        std::thread::sleep(POLL);
    }
}

fn report(handle: &AppHandle<State>, result: anyhow::Result<()>) {
    if let Err(e) = result {
        let msg = format!("{e:#}");
        handle.update(move |s, _| s.error = Some(msg));
    }
}

fn pick_ipa(s: &mut State, tx: &mut Tx) {
    s.error = None;
    let options = FileDialogOptions { title: "Add IPA".into(), ..Default::default() }.filter("IPA", &["ipa"]);
    tx.open_file(options, |s: &mut State, result, _| match result {
        Ok(Some(ipa)) => {
            let team = s.snap.roomiest().map(|a| a.team.clone());
            s.pending = Some(Pending { ipa, devices: None, chosen: Vec::new(), team });
            let handle = s.handle.clone();
            std::thread::spawn(move || {
                let listed = device::list().map(|l| l.into_iter().map(|d| (d.udid, d.name)).collect::<Vec<_>>());
                match listed {
                    Ok(list) => handle.update(move |s, _| {
                        if let Some(p) = &mut s.pending {
                            p.devices = Some(list);
                        }
                    }),
                    Err(e) => report(&handle, Err(e)),
                }
            });
        }
        Ok(None) => {}
        Err(e) => s.error = Some(e.to_string()),
    });
}

/// Registers the pending IPA off the UI thread (unpacking takes seconds). The agent picks the
/// new targets up on its next tick.
fn confirm_add(s: &mut State) {
    let Some(p) = s.pending.take() else { return };
    let Some(team) = p.team else { return };
    s.adding = true;
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        let result =
            Db::open(&refresh::db_path()).and_then(|db| register::register(&db, &p.ipa, &team, &p.chosen));
        handle.update(|s, _| s.adding = false);
        report(&handle, result.map(drop));
    });
}

fn remove_app(s: &mut State, app_id: i64) {
    let result = Db::open(&refresh::db_path()).and_then(|db| {
        let ipa = db.remove_app(app_id)?;
        // Only delete IPAs Refill copied in, never a user's original.
        if PathBuf::from(&ipa).starts_with(data_dir()) {
            std::fs::remove_file(ipa)?;
        }
        Ok(())
    });
    if let Err(e) = result {
        s.error = Some(format!("{e:#}"));
    }
}

/// The status badge for one app on one device.
fn status(t: &Target, k: &Kit) -> El {
    let (label, variant) = match (t.phase, t.expires) {
        (Some(Phase::Signing), _) => ("Signing".to_owned(), BadgeVariant::Accent),
        (Some(Phase::Installing), _) => ("Installing".to_owned(), BadgeVariant::Accent),
        (None, None) if t.last_error.is_some() => {
            let retry_at = t.last_attempt.unwrap_or_default() + refresh::RETRY_AFTER.as_secs() as i64;
            let mins = (retry_at - db::now() + 59) / 60;
            let label = if mins > 0 { format!("Retry in {mins} min") } else { "Retrying".to_owned() };
            (label, BadgeVariant::Danger)
        }
        (None, None) => ("Queued".to_owned(), BadgeVariant::Subtle),
        (None, Some(e)) => {
            // Rounded to the nearest day.
            let days = (e - db::now() + 43_200).div_euclid(86_400);
            match days {
                _ if e <= db::now() => ("Expired".to_owned(), BadgeVariant::Danger),
                0 => ("Expires today".to_owned(), BadgeVariant::Warning),
                1 => ("1 day".to_owned(), BadgeVariant::Warning),
                2 => ("2 days".to_owned(), BadgeVariant::Warning),
                d => (format!("{d} days"), BadgeVariant::Success),
            }
        }
    };
    Badge::new(label).variant(variant).build(k)
}

fn device_row(t: &Target, k: &Kit) -> El {
    let mut info = col().gap(2.0).shrink()
        .child(text(t.device_name.clone()).font(k.ty.ui).color(k.c.text_base).truncate());
    if let (Some(e), None) = (&t.last_error, t.phase) {
        let line = e.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
        let line = ["ERROR:", "error:"].iter().fold(line, |l, p| l.strip_prefix(p).unwrap_or(l)).trim().to_owned();
        info = info.child(text(line).font(k.ty.small).color(k.c.danger.fg).truncate());
    }
    row().key(format!("t-{}-{}", t.app.id, t.udid)).w_full().min_h(44.0).py(8.0).gap(12.0).center_y()
        .child(info)
        .child(spacer())
        .child(status(t, k))
}

/// A square with the app's initial, standing in for its icon.
fn monogram(name: &str, k: &Kit) -> El {
    let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
    el().size(36.0, 36.0).radius(9.0).center().fill(k.c.layer_03)
        .child(text(initial).font(k.ty.ui_medium).color(k.c.text_strong))
}

fn app_card(s: &State, targets: &[&Target], k: &Kit) -> El {
    let app = &targets[0].app;
    let app_id = app.id;
    let subtitle = if s.snap.accounts.len() > 1 {
        format!("{} · {}", app.bundle_id, s.snap.account_name(&app.team))
    } else {
        app.bundle_id.clone()
    };
    let header = row().gap(12.0).center_y()
        .child(monogram(&app.name, k))
        .child(col().gap(1.0).shrink()
            .child(text(app.name.clone()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
            .child(text(subtitle).font(k.ty.small).color(k.c.text_weak).truncate()))
        .child(spacer())
        .child(IconButton::new(&icons::TRASH).variant(IconButtonVariant::GhostDanger)
            .label(format!("Remove {} from Refill", app.name))
            .on_press(move |s: &mut State| remove_app(s, app_id))
            .build(k));
    let mut devices = col().w_full();
    for (i, t) in targets.iter().enumerate() {
        if i > 0 {
            devices = devices.child(el().w_full().h(1.0).fill(k.c.border_weak));
        }
        devices = devices.child(device_row(t, k));
    }
    col().key(format!("app-{app_id}")).w_full().gap(8.0).px(14.0).pt(14.0).pb(6.0).radius(12.0)
        .fill(k.c.surface_raised).border(1.0, k.c.border_weak)
        .child(header)
        .child(devices)
}

fn add_card(s: &State, p: &Pending, k: &Kit) -> El {
    let name = p.ipa.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut body = col().gap(8.0);
    if s.snap.accounts.len() > 1 {
        let mut group = RadioGroup::new().label("Account");
        for (a, used) in &s.snap.accounts {
            let team = a.team.clone();
            group = group.item(
                RadioItem::new(a.name.clone(), p.team.as_deref() == Some(a.team.as_str()))
                    .description(format!("{used}/{} App IDs this week", db::APP_ID_LIMIT))
                    .on_select(move |s: &mut State| {
                        if let Some(p) = &mut s.pending {
                            p.team = Some(team.clone());
                        }
                    }),
            );
        }
        body = body.child(group.build(k)).child(el().h(4.0));
    }
    match &p.devices {
        None => body = body.child(text("Finding devices").font(k.ty.small).color(k.c.text_weak)),
        Some(devices) => {
            for (udid, dev) in devices {
                let used = s.snap.targets.iter().filter(|t| t.udid == *udid).count() as u32;
                let full = used >= db::APPS_PER_DEVICE;
                let chosen = p.chosen.contains(udid);
                let udid = udid.clone();
                let mut check = Checkbox::new(chosen)
                    .label(dev.clone())
                    .description(format!("{used} of {} app slots", db::APPS_PER_DEVICE));
                if !full {
                    check = check.on_toggle(move |s: &mut State| {
                        let Some(p) = &mut s.pending else { return };
                        match p.chosen.iter().position(|u| *u == udid) {
                            Some(i) => drop(p.chosen.remove(i)),
                            None => p.chosen.push(udid.clone()),
                        }
                    });
                }
                body = body.child(check.build(k));
            }
        }
    }
    let add = Button::new("Add").variant(ButtonVariant::Contrast);
    let add = if p.chosen.is_empty() || p.team.is_none() { add } else { add.on_press(confirm_add) };
    col().key("add").w_full().gap(14.0).padding(14.0).radius(12.0)
        .fill(k.c.surface_raised).border(1.0, k.c.border_weak)
        .child(row().gap(12.0).center_y()
            .child(el().size(36.0, 36.0).radius(9.0).center().fill(k.c.layer_03)
                .child(text("+").font(k.ty.ui_medium).color(k.c.text_weak)))
            .child(text(name).font(k.ty.ui_medium).color(k.c.text_strong).truncate()))
        .child(body)
        .child(row().gap(8.0)
            .child(spacer())
            .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.pending = None).build(k))
            .child(add.build(k)))
}

fn empty(s: &State, k: &Kit) -> El {
    let (message, button) = if s.snap.accounts.is_empty() {
        ("Sign in to Xcode to start", Button::new("Open Xcode").on_press(|_: &mut State| open_xcode()))
    } else {
        ("No apps", Button::new("Add IPA").on_press_tx(pick_ipa))
    };
    col().key("empty").w_full().grow(1.0).center().gap(12.0).pb(48.0)
        .child(text(message).font(k.ty.ui_medium).color(k.c.text_weak))
        .child(button.variant(ButtonVariant::Contrast).build(k))
}

/// Accounts are added in Xcode → Settings → Accounts; Refill picks them up within a minute.
fn open_xcode() {
    let _ = std::process::Command::new("/usr/bin/open").args(["-a", "Xcode"]).spawn();
}

/// The toolbar's account menu: each account with its App IDs this week, then Add account.
fn account_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let accounts = &s.snap.accounts;
    let mut options: Vec<String> =
        accounts.iter().map(|(a, used)| format!("{}   {used}/{}", a.name, db::APP_ID_LIMIT)).collect();
    options.push(ADD_ACCOUNT.to_owned());
    let label = match accounts.as_slice() {
        [(_, used)] => format!("{used}/{} App IDs", db::APP_ID_LIMIT),
        _ => format!("{} accounts", accounts.len()),
    };
    Select::new("accounts", &options)
        .current_label(Some(label))
        .menu_width(340.0)
        .open(s.account_menu)
        .on_toggle(|s: &mut State| s.account_menu = !s.account_menu)
        .on_close(|s: &mut State| s.account_menu = false)
        .on_choose(|s: &mut State, choice: &str, _: &mut Tx| {
            s.account_menu = false;
            if choice == ADD_ACCOUNT {
                open_xcode();
            }
        })
        .build(k, layer)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    // Always light; the window's native chrome is forced light to match (see `main`).
    let k = rune_theme_opencode::kit(false);

    let mut layer = Vec::new();
    let mut trailing = row().gap(8.0).center_y();
    if !s.snap.accounts.is_empty() {
        let add = IconButton::new(&icons::PLUS).variant(IconButtonVariant::Ghost).label("Add IPA");
        let add = if s.adding || s.pending.is_some() { add } else { add.on_press_tx(pick_ipa) };
        trailing = trailing.child(account_menu(s, k, &mut layer)).child(add.build(k));
    }
    let toolbar = Toolbar::new().title("Refill").trailing(trailing);

    let mut body = col().key("body").w_full().gap(12.0).px(16.0).pt(4.0).pb(16.0);
    if let Some(e) = &s.error {
        body = body.child(row().w_full().gap(8.0).padding(10.0).radius(8.0).fill(k.c.danger.bg)
            .child(text(e.clone()).font(k.ty.small).color(k.c.danger.fg).shrink())
            .child(spacer())
            .child(IconButton::new(&icons::CLOSE).variant(IconButtonVariant::Ghost).label("Dismiss")
                .on_press(|s: &mut State| s.error = None).build(k)));
    }
    if let Some(p) = &s.pending {
        body = body.child(add_card(s, p, k));
    }
    let mut rest = s.snap.targets.iter().peekable();
    while let Some(first) = rest.next() {
        let mut group = vec![first];
        while let Some(t) = rest.next_if(|t| t.app.id == first.app.id) {
            group.push(t);
        }
        body = body.child(app_card(s, &group, k));
    }

    let content = if s.snap.targets.is_empty() && s.pending.is_none() {
        empty(s, k)
    } else {
        col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body)
    };
    let mut root = col().w_full().h_full().fill(k.c.bg_base).child(toolbar.build(k)).child(content);
    for overlay in layer {
        root = root.child(overlay);
    }
    root
}

fn main() {
    let spec = AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Refill", (520.0, 600.0), || unreachable!(), view)
    };
    let chrome = Chrome { full_size_content: true, traffic_lights: Some((16.0, 25.0)), drag_regions: true };
    let app = App::new(spec).chrome(chrome).color_scheme(ColorScheme::Light);
    let handle = app.handle();
    let mut started = Some(handle.clone());
    app.init(move || {
        let loaded = account::list().and_then(|accounts| read(&Db::open(&refresh::db_path())?, &accounts));
        let (snap, error) = match loaded {
            Ok(snap) => (snap, None),
            Err(e) => (Snapshot::default(), Some(format!("{e:#}"))),
        };
        State { handle, snap, pending: None, adding: false, account_menu: false, error }
    })
    .on_ready(move |_| {
        let Some(handle) = started.take() else { return };
        let watcher = handle.clone();
        std::thread::spawn(move || report(&watcher, watch(watcher.clone())));
        std::thread::spawn(|| refresh::agent(|line| eprintln!("{line}")));
    })
    .run();
}
