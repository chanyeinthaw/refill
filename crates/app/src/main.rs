//! Refill.app: the main way to use Refill. Shows registered apps, the devices they're kept on,
//! and live refresh status, and runs the refresh agent itself. Closing the window keeps it
//! running; `--hidden` (used by Open at login) starts it without a window.

#![forbid(unsafe_code)]

use refill_core::account::{self, Account};
use refill_core::db::{self, App, Db, Phase, Target};
use refill_core::{device, icon, ipa, login, refresh, register};
use rune::{
    App as RuneApp, AppHandle, AppSpec, Chrome, ColorScheme, Cx, El, FileDialogOptions, ScrollSpec, Tray, TrayEvent, TrayIcon,
    TrayItem, TraySpec, Tx, WindowOptions, Pixels, col, el, row, spacer,
    text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem, State as Look, Toolbar,
};
use rune_theme_opencode::icons;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// How often the window checks whether the database changed.
const POLL: Duration = Duration::from_millis(500);
/// Reload at least this often so relative times ("6 days") and accounts stay current.
const MAX_STALE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Snapshot {
    /// Accounts signed in to Xcode, with their App IDs used this week.
    accounts: Vec<(Account, u32)>,
    apps: Vec<App>,
    targets: Vec<Target>,
    /// Decoded app icons by app ID; apps without one show a letter.
    icons: HashMap<i64, Pixels>,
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

/// What the add card is adding devices to.
enum AddTo {
    /// A new IPA, signed with `team`.
    New { ipa: PathBuf, team: Option<String> },
    /// More devices for an app Refill already keeps.
    Existing { app_id: i64, name: String },
}

/// The add card: a target app and the devices chosen for it.
struct Pending {
    to: AddTo,
    /// Paired devices; None while listing.
    devices: Option<Vec<device::Device>>,
    chosen: Vec<String>,
}

/// An uninstall to confirm: one device, or all of the app's devices when `udid` is None.
struct Uninstall {
    app_id: i64,
    udid: Option<String>,
    title: String,
}

struct State {
    handle: AppHandle<State>,
    snap: Snapshot,
    pending: Option<Pending>,
    adding: bool,
    /// Key of the open menu: "settings", "app-<id>" or "t-<id>-<udid>".
    menu: Option<String>,
    /// An uninstall waiting for confirmation.
    confirm: Option<Uninstall>,
    open_at_login: bool,
    error: Option<String>,
}

fn read(db: &Db, accounts: &[Account], icons: &mut Icons) -> anyhow::Result<Snapshot> {
    let accounts = accounts
        .iter()
        .map(|a| Ok((a.clone(), db.app_ids_used(&a.team)?)))
        .collect::<anyhow::Result<_>>()?;
    let apps = db.apps()?;
    let icons = apps.iter().filter_map(|a| Some((a.id, icons.get(a)?))).collect();
    Ok(Snapshot { accounts, apps, targets: db.targets()?, icons })
}

/// Decoded app icons, cached across reloads until the icon file changes (a replaced IPA brings
/// a new one). An app registered before icons existed gets its icon extracted from its stored
/// IPA on first sight; an app with none is tried only once.
#[derive(Default)]
struct Icons(HashMap<i64, (Option<SystemTime>, Option<Pixels>)>);

impl Icons {
    fn get(&mut self, app: &App) -> Option<Pixels> {
        let path = icon::path(app.id);
        let modified = || std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        match self.0.get(&app.id) {
            Some((seen, pixels)) if *seen == modified() => return pixels.clone(),
            Some(_) => {}
            None if !path.exists() => drop(icon::extract(app.ipa.as_ref(), &path)),
            None => {}
        }
        let seen = modified();
        let pixels = std::fs::read(&path).ok().and_then(|bytes| {
            let (w, h, rgba) = rune::image::png_rgba_bytes(&bytes)?;
            Some(Pixels::from_rgba(w, h, rgba))
        });
        self.0.insert(app.id, (seen, pixels.clone()));
        pixels
    }
}

/// Pushes a new snapshot into the window whenever the database changes, and rereads the
/// keychain's accounts every [`MAX_STALE`].
fn watch(handle: AppHandle<State>) -> anyhow::Result<()> {
    let db = Db::open(&refresh::db_path())?;
    let mut seen = None;
    let mut accounts = account::list()?;
    let mut icons = Icons::default();
    sync_devices(&db);
    let mut loaded = Instant::now();
    loop {
        let version = db.data_version()?;
        let stale = loaded.elapsed() >= MAX_STALE;
        if seen != Some(version) || stale {
            if stale {
                accounts = account::list()?;
                sync_devices(&db);
            }
            seen = Some(version);
            loaded = Instant::now();
            let snap = read(&db, &accounts, &mut icons)?;
            handle.update(move |s, _| s.snap = snap);
        }
        std::thread::sleep(POLL);
    }
}

/// Keeps device names and kinds current (devices get renamed). Best effort: devicectl may be
/// briefly unavailable, and stale names are harmless.
fn sync_devices(db: &Db) {
    let Ok(devices) = device::list() else { return };
    for d in devices {
        let _ = db.update_device(&d.udid, &d.name, &d.kind);
    }
}

fn report(handle: &AppHandle<State>, result: anyhow::Result<()>) {
    if let Err(e) = result {
        let msg = format!("{e:#}");
        handle.update(move |s, _| s.error = Some(msg));
    }
}

/// Runs a database change from a handler, showing any error in the window.
fn with_db(s: &mut State, f: impl FnOnce(&Db) -> anyhow::Result<()>) {
    s.menu = None;
    if let Err(e) = Db::open(&refresh::db_path()).and_then(|db| f(&db)) {
        s.error = Some(format!("{e:#}"));
    }
}

/// Opens the add card and lists paired devices for it off the UI thread.
fn start_adding(s: &mut State, to: AddTo) {
    s.error = None;
    s.menu = None;
    s.pending = Some(Pending { to, devices: None, chosen: Vec::new() });
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        match device::list() {
            Ok(list) => {
                handle.update(move |s, _| {
                    if let Some(p) = &mut s.pending {
                        p.devices = Some(list);
                    }
                });
            }
            Err(e) => report(&handle, Err(e)),
        }
    });
}

fn pick_ipa(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: "Add IPA".into(), ..Default::default() }.filter("IPA", &["ipa"]);
    tx.open_file(options, |s: &mut State, result, _| match result {
        Ok(Some(ipa)) => add_ipa(s, ipa),
        Ok(None) => {}
        Err(e) => s.error = Some(e.to_string()),
    });
}

/// Adds a picked IPA off the UI thread. A new build of an app Refill already keeps replaces it
/// right away; a new app opens the add card.
fn add_ipa(s: &mut State, ipa: PathBuf) {
    s.error = None;
    s.adding = true;
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        let replaced = Db::open(&refresh::db_path()).and_then(|db| {
            let (_, bundle_id) = ipa::info(&ipa)?;
            match register::known(&db, &bundle_id)? {
                Some(app) => register::replace(&db, &app, &ipa).map(|()| true),
                None => Ok(false),
            }
        });
        handle.update(move |s, _| {
            s.adding = false;
            match replaced {
                Ok(true) => {}
                Ok(false) => {
                    let team = s.snap.roomiest().map(|a| a.team.clone());
                    start_adding(s, AddTo::New { ipa, team });
                }
                Err(e) => s.error = Some(format!("{e:#}")),
            }
        });
    });
}

/// Picks a new build for `app` and replaces its IPA off the UI thread.
fn pick_replacement(s: &mut State, tx: &mut Tx, app: App) {
    s.menu = None;
    let options = FileDialogOptions { title: format!("Replace {}", app.name), ..Default::default() }.filter("IPA", &["ipa"]);
    tx.open_file(options, move |s: &mut State, result, _| match result {
        Ok(Some(ipa)) => {
            s.error = None;
            s.adding = true;
            let handle = s.handle.clone();
            std::thread::spawn(move || {
                let result = Db::open(&refresh::db_path()).and_then(|db| register::replace(&db, &app, &ipa));
                handle.update(|s, _| s.adding = false);
                report(&handle, result);
            });
        }
        Ok(None) => {}
        Err(e) => s.error = Some(e.to_string()),
    });
}

/// Saves the add card off the UI thread (unpacking an IPA takes seconds). The agent picks the
/// new targets up on its next tick.
fn confirm_add(s: &mut State) {
    let Some(p) = s.pending.take() else { return };
    let chosen: Vec<device::Device> =
        p.devices.unwrap_or_default().into_iter().filter(|d| p.chosen.contains(&d.udid)).collect();
    s.adding = true;
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        let result = Db::open(&refresh::db_path()).and_then(|db| match p.to {
            AddTo::New { ipa, team: Some(team) } => register::register(&db, &ipa, &team, &p.chosen).map(drop),
            AddTo::New { team: None, .. } => Ok(()),
            AddTo::Existing { app_id, .. } => chosen.iter().try_for_each(|d| {
                db.add_target(app_id, &d.udid, &d.name)?;
                db.update_device(&d.udid, &d.name, &d.kind)
            }),
        });
        handle.update(|s, _| s.adding = false);
        report(&handle, result);
    });
}

/// Opens the uninstall confirmation for one device, or every device with no `udid`.
fn confirm_uninstall(s: &mut State, app_id: i64, udid: Option<String>, title: String) {
    s.menu = None;
    s.confirm = Some(Uninstall { app_id, udid, title });
}

fn toggle_menu(s: &mut State, key: &str) {
    s.menu = if s.menu.as_deref() == Some(key) { None } else { Some(key.to_owned()) };
}

fn set_open_at_login(s: &mut State) {
    s.menu = None;
    let want = !s.open_at_login;
    match std::env::current_exe().map_err(anyhow::Error::from).and_then(|exe| login::set(want, &exe)) {
        Ok(()) => s.open_at_login = want,
        Err(e) => s.error = Some(format!("{e:#}")),
    }
}

/// Accounts are added in Xcode → Settings → Accounts; Refill picks them up within a minute.
fn open_xcode() {
    let _ = std::process::Command::new("/usr/bin/open").args(["-a", "Xcode"]).spawn();
}

/// A "⋯" or gear button that opens the menu keyed `key`.
fn menu_button(s: &State, key: &str, icon: &'static rune::Icon, label: &str, k: &Kit) -> El {
    let key_owned = key.to_owned();
    IconButton::new(icon)
        .variant(IconButtonVariant::GhostMuted)
        .label(label)
        .expanded(s.menu.as_deref() == Some(key))
        .on_press(move |s: &mut State| toggle_menu(s, &key_owned))
        .build(k)
}

fn menu(s: &State, key: &str, trigger: El) -> Menu {
    Menu::new(key).trigger(trigger).open(s.menu.as_deref() == Some(key)).on_close(|s: &mut State| s.menu = None)
}

/// The toolbar's gear menu: accounts with their App IDs this week, Add account, Open at login.
fn settings_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut m = menu(s, "settings", menu_button(s, "settings", &icons::SETTINGS_GEAR, "Settings", k))
        .group_label("Accounts")
        .min_width(280.0);
    for (a, used) in &s.snap.accounts {
        m = m.item(MenuItem::new(a.name.clone()).badge(format!("{used}/{}", db::APP_ID_LIMIT)));
    }
    m.item(MenuItem::new("Add account…").on_select(|s: &mut State| {
        s.menu = None;
        open_xcode();
    }))
    .separator()
    .item(MenuItem::new("Open at login").checked(s.open_at_login).on_select(set_open_at_login))
    .build(k, layer)
}

/// Days left on the install as a row's trailing value, or None if it was never installed.
/// Amber from two days out, red once expired.
fn expiry_value(t: &Target, k: &Kit) -> Option<El> {
    let e = t.expires?;
    // Rounded to the nearest day.
    let (label, color) = match (e - db::now() + 43_200).div_euclid(86_400) {
        _ if e <= db::now() => ("Expired".to_owned(), k.c.danger.fg),
        0 => ("Expires today".to_owned(), k.c.warning.fg),
        1 => ("1 day left".to_owned(), k.c.warning.fg),
        2 => ("2 days left".to_owned(), k.c.warning.fg),
        d => (format!("{d} days left"), k.c.text_strong),
    };
    Some(text(label).font(k.ty.ui_medium).color(color))
}

/// A device error in a few words; known devicectl and xcodebuild failures get plain names.
fn friendly(error: &str) -> String {
    let lower = error.to_lowercase();
    if ["not reachable", "error 4000", "unable to connect", "timed out", "offline"].iter().any(|p| lower.contains(p)) {
        return "Not reachable".into();
    }
    // CoreDeviceError 10003 / RemotePairingError 1016: "…because the device was still locked."
    if ["device was still locked", "device is locked", "not been unlocked", "error 10003"].iter().any(|p| lower.contains(p)) {
        return "Device is locked".into();
    }
    // iOS: "…reached the maximum number of installed apps using a free developer profile".
    if lower.contains("maximum number of installed apps") {
        return "Too many free apps on this device".into();
    }
    if lower.contains("no accounts:") || lower.contains("not signed in to team") {
        return "Sign in to Xcode".into();
    }
    // `run()` prefixes command failures with `"{cmd:?} exited with ..."`; skip that header
    // and prefer the actual tool error line underneath.
    let lines: Vec<&str> = error.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let line = lines
        .iter()
        .copied()
        .find(|l| l.starts_with("ERROR:") || l.starts_with("error:") || l.contains(": error:"))
        .or_else(|| lines.iter().copied().find(|l| !l.contains(" exited with ")))
        .or_else(|| lines.first().copied())
        .unwrap_or_default();
    let msg = line.split_once(": error:").map_or(line, |(_, rest)| rest);
    ["ERROR:", "error:"].iter().fold(msg, |l, p| l.strip_prefix(p).unwrap_or(l)).trim().to_owned()
}

fn ago(secs: i64) -> String {
    if secs < 60 {
        "just now".into()
    } else if secs < 3_600 {
        format!("{} min ago", secs / 60)
    } else if secs < 86_400 {
        format!("{} h ago", secs / 3_600)
    } else {
        format!("{} days ago", secs / 86_400)
    }
}

/// The line under a device's name: what's happening, or what happened last.
fn detail(t: &Target, k: &Kit) -> (String, rune::Color) {
    let now = db::now();
    match (t.phase, &t.last_error) {
        (Some(Phase::Signing), _) => ("Signing…".into(), k.c.text_accent),
        (Some(Phase::Installing), _) => ("Installing…".into(), k.c.text_accent),
        (Some(Phase::Uninstalling), _) => ("Uninstalling…".into(), k.c.danger.fg),
        (None, None) if t.uninstall => ("Waiting to uninstall".into(), k.c.text_weak),
        _ if t.missing && !t.force => ("Deleted on device · not refreshing".into(), k.c.text_weak),
        (None, Some(e)) => {
            let retry_at = t.last_attempt.unwrap_or_default() + refresh::RETRY_AFTER.as_secs() as i64;
            let mins = (retry_at - now + 59) / 60;
            let retry = if mins > 0 { format!("retrying in {mins} min") } else { "retrying".into() };
            (format!("{} · {retry}", friendly(e)), k.c.danger.fg)
        }
        _ if t.force => ("Waiting to reinstall".into(), k.c.text_weak),
        (None, None) => match (t.expires, t.last_attempt) {
            (None, _) => ("Waiting to install".into(), k.c.text_weak),
            (Some(_), Some(at)) => (format!("Refreshed {}", ago(now - at)), k.c.text_weak),
            (Some(_), None) => ("Installed".into(), k.c.text_weak),
        },
    }
}

/// Where a device row's text starts: row padding, glyph column, gap. Dividers start here.
const ROW_TEXT_INSET: f32 = 14.0 + 22.0 + 12.0;

/// A line outline of the device (phone or tablet) in a 22 pt column, like a row icon.
fn device_glyph(kind: &str, k: &Kit) -> El {
    let (w, h) = if kind == "iPad" { (15.0, 19.0) } else { (11.0, 19.0) };
    el().size(22.0, 22.0).center().child(el().size(w, h).radius(3.0).border(1.5, k.c.icon_base))
}

fn device_row(s: &State, t: &Target, k: &Kit, layer: &mut Vec<El>) -> El {
    let (line, color) = detail(t, k);
    let info = col().gap(1.0).shrink()
        .child(text(t.device_name.clone()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
        .child(text(line).font(k.ty.small).color(color).truncate());
    let key = format!("t-{}-{}", t.app.id, t.udid);
    let (app_id, udid) = (t.app.id, t.udid.clone());
    let udid2 = udid.clone();
    // Disable while the agent is mid-flight, or while the same action is already queued to run
    // on the next tick. Once an attempt fails into backoff, actions unlock so the user can retry
    // immediately without waiting out the retry timer.
    let active = t.phase.is_some();
    let queued_install = t.force && t.last_error.is_none();
    let queued_uninstall = t.uninstall && t.last_error.is_none();
    let mut reinstall = MenuItem::new("Reinstall now");
    let mut stop = MenuItem::new("Stop refreshing");
    let mut uninstall = MenuItem::new("Uninstall from device").key("uninstall").danger(true);
    if !active && !queued_install && !t.uninstall {
        reinstall = reinstall.on_select(move |s: &mut State| with_db(s, |db| db.request_reinstall(app_id, &udid)));
    } else {
        reinstall = reinstall.state(Look::Disabled);
    }
    if !active {
        stop = stop.on_select(move |s: &mut State| {
            with_db(s, |db| db.remove_target(app_id, &udid2))
        });
    } else {
        stop = stop.state(Look::Disabled);
    }
    if !active && !queued_uninstall {
        let (udid, title) = (t.udid.clone(), format!("Uninstall {} from {}?", t.app.name, t.device_name));
        uninstall = uninstall.on_select(move |s: &mut State| confirm_uninstall(s, app_id, Some(udid.clone()), title.clone()));
    } else {
        uninstall = uninstall.state(Look::Disabled);
    }
    let actions = menu(s, &key, menu_button(s, &key, &icons::OUTLINE_DOTS, &format!("{} actions", t.device_name), k))
        .min_width(220.0)
        .item(reinstall)
        .item(stop)
        .separator()
        .item(uninstall)
        .build(k, layer);
    let mut r = row().key(key.clone()).w_full().min_h(56.0).pl(14.0).pr(8.0).py(8.0).gap(12.0).center_y()
        .child(device_glyph(&t.device_kind, k))
        .child(info)
        .child(spacer());
    if let Some(value) = expiry_value(t, k).filter(|_| !t.uninstall && !t.missing) {
        r = r.child(value);
    }
    r.child(actions)
}

/// The app's icon, or its initial on a gray square, with iOS-like rounded corners.
fn app_icon(s: &State, app: &App, size: f32, k: &Kit) -> El {
    let radius = size * 0.225;
    match s.snap.icons.get(&app.id) {
        Some(px) => el().size(size, size).radius(radius).clip_rounded(radius).pixels(px),
        None => el().size(size, size).radius(radius).center().fill(k.c.layer_03).child(
            text(app.name.chars().next().unwrap_or('?').to_uppercase().to_string())
                .font(k.ty.small_medium)
                .color(k.c.text_strong),
        ),
    }
}

fn app_card(s: &State, app: &App, targets: &[&Target], k: &Kit, layer: &mut Vec<El>) -> El {
    let app_id = app.id;
    let mut subtitle = app.bundle_id.clone();
    if s.snap.accounts.len() > 1 {
        subtitle = format!("{subtitle} · {}", s.snap.account_name(&app.team));
    }
    if targets.len() > 1 {
        subtitle = format!("{subtitle} · {} devices", targets.len());
    }
    let key = format!("app-{app_id}");
    let name = app.name.clone();
    let uninstall_all = match targets {
        [only] => format!("Uninstall {} from {}?", app.name, only.device_name),
        _ => format!("Uninstall {} from {} devices?", app.name, targets.len()),
    };
    let add_name = name.clone();
    let replace_app = app.clone();
    let mut uninstall = MenuItem::new("Uninstall from all devices").danger(true);
    if !targets.is_empty() {
        uninstall = uninstall.on_select(move |s: &mut State| confirm_uninstall(s, app_id, None, uninstall_all.clone()));
    } else {
        uninstall = uninstall.state(Look::Disabled);
    }
    let actions = menu(s, &key, menu_button(s, &key, &icons::OUTLINE_DOTS, &format!("{} actions", app.name), k))
        .min_width(200.0)
        .item(MenuItem::new("Add device…").key("add-device").on_select(move |s: &mut State| {
            start_adding(s, AddTo::Existing { app_id, name: add_name.clone() })
        }))
        .item(MenuItem::new("Replace IPA…").key("replace-ipa").on_select_tx(move |s: &mut State, tx: &mut Tx| {
            pick_replacement(s, tx, replace_app.clone())
        }))
        .item(MenuItem::new("Remove from Refill").on_select(move |s: &mut State| {
            with_db(s, |db| register::remove(db, app_id))
        }))
        .separator()
        .item(uninstall)
        .build(k, layer);
    // As in macOS settings: a plain section label above a lightly bordered card of rows, with
    // faint dividers that start at the row text.
    let label = row().w_full().gap(8.0).center_y().pl(2.0)
        .child(app_icon(s, app, 24.0, k))
        .child(text(app.name.clone()).font(k.ty.ui_medium).color(k.c.text_strong))
        .child(text(subtitle).font(k.ty.small).color(k.c.text_weak).truncate())
        .child(spacer())
        .child(actions);
    let mut card = col().w_full().radius(12.0).fill(k.c.surface_raised).border(1.0, k.c.border_weak.alpha(0.7))
        .shadow(1.0, 2.0, rune::oklcha(0.0, 0.0, 0.0, 0.03));
    for (i, t) in targets.iter().enumerate() {
        if i > 0 {
            card = card.child(el().h(1.0).ml(ROW_TEXT_INSET).mr(14.0).fill(k.c.border_weak.alpha(0.5)));
        }
        card = card.child(device_row(s, t, k, layer));
    }
    if targets.is_empty() {
        card = card.child(
            row().w_full().min_h(56.0).pl(ROW_TEXT_INSET).pr(10.0).gap(12.0).center_y()
                .child(text("Not on any device").font(k.ty.ui).color(k.c.text_weak))
                .child(spacer())
                .child(Button::new("Add device").variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut State| start_adding(s, AddTo::Existing { app_id, name: name.clone() }))
                    .build(k)),
        );
    }
    col().key(key).w_full().gap(8.0).child(label).child(card)
}

/// A selectable list row: leading glyph, title and detail, a check when selected.
fn choice_row(key: String, lead: El, title: &str, detail: &str, selected: bool, k: &Kit) -> El {
    let check = if selected {
        el().size(20.0, 20.0).radius(10.0).center().fill(k.c.bg_contrast)
            .child(rune::icon(&icons::CHECK, 12.0).color(k.c.text_contrast))
    } else {
        el().size(20.0, 20.0).radius(10.0).border(1.5, k.c.border_base)
    };
    let r = row().key(key).w_full().min_h(52.0).px(8.0).py(6.0).gap(12.0).center_y().radius(8.0)
        .hover_fill(k.c.layer_02);
    let r = if selected { r.fill(k.c.layer_02) } else { r };
    r
        .child(lead)
        .child(col().gap(1.0).shrink()
            .child(text(title.to_owned()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
            .child(text(detail.to_owned()).font(k.ty.small).color(k.c.text_weak).truncate()))
        .child(spacer())
        .child(check)
}

fn section_label(label: &str, k: &Kit) -> El {
    text(label.to_owned()).font(k.ty.small_medium).color(k.c.text_weak).px(8.0).pt(4.0)
}

/// The add dialog: pick devices (and, for a new IPA with several accounts, the account).
fn add_dialog(s: &State, p: &Pending, k: &Kit, layer: &mut Vec<El>) {
    let (title, existing) = match &p.to {
        AddTo::New { ipa, .. } => {
            let name = ipa.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            (format!("Add {name}"), None)
        }
        AddTo::Existing { app_id, name } => (format!("Add {name} to a device"), Some(*app_id)),
    };
    let mut body = col().w_full().gap(2.0).px(8.0).py(4.0);

    if let (AddTo::New { team, .. }, true) = (&p.to, s.snap.accounts.len() > 1) {
        body = body.child(section_label("Account", k));
        for (a, used) in &s.snap.accounts {
            let choice = a.team.clone();
            let selected = team.as_deref() == Some(a.team.as_str());
            let lead = el().size(36.0, 36.0).center().child(rune::icon(&icons::SERVER, 18.0).color(k.c.icon_base));
            body = body.child(
                choice_row(format!("acct-{}", a.team), lead, &a.name, &format!("{used}/{} App IDs this week", db::APP_ID_LIMIT), selected, k)
                    .on_press(move |s: &mut State| {
                        if let Some(Pending { to: AddTo::New { team, .. }, .. }) = &mut s.pending {
                            *team = Some(choice.clone());
                        }
                    }),
            );
        }
        body = body.child(el().h(8.0)).child(section_label("Devices", k));
    }

    match &p.devices {
        None => body = body.child(text("Finding devices…").font(k.ty.ui).color(k.c.text_weak).padding(8.0)),
        Some(devices) => {
            // Devices the app is already kept on aren't offered again.
            let kept = |udid: &str| s.snap.targets.iter().any(|t| Some(t.app.id) == existing && t.udid == udid);
            let offered: Vec<_> = devices.iter().filter(|d| !kept(&d.udid)).collect();
            if devices.is_empty() {
                body = body.child(row().w_full().padding(8.0).gap(12.0).center_y()
                    .child(text("No paired devices").font(k.ty.ui).color(k.c.text_weak))
                    .child(spacer())
                    .child(Button::new("Open Xcode").variant(ButtonVariant::Ghost)
                        .on_press(|_: &mut State| open_xcode()).build(k)));
            } else if offered.is_empty() {
                body = body.child(text("Already on every paired device").font(k.ty.ui).color(k.c.text_weak).padding(8.0));
            }
            for d in offered {
                // No slot count: the free-app limit is the device's to enforce (see `friendly`).
                let selected = p.chosen.contains(&d.udid);
                let udid = d.udid.clone();
                let row = choice_row(format!("dev-{}", d.udid), device_glyph(&d.kind, k), &d.name, &d.kind, selected, k)
                    .on_press(move |s: &mut State| {
                        let Some(p) = &mut s.pending else { return };
                        match p.chosen.iter().position(|u| *u == udid) {
                            Some(i) => drop(p.chosen.remove(i)),
                            None => p.chosen.push(udid.clone()),
                        }
                    });
                body = body.child(row);
            }
        }
    }

    let ready = !p.chosen.is_empty() && !matches!(p.to, AddTo::New { team: None, .. });
    let label = match p.chosen.len() {
        0 | 1 => "Add".to_owned(),
        n => format!("Add to {n} devices"),
    };
    let add = Button::new(label).variant(ButtonVariant::Contrast);
    let add = if ready { add.on_press(confirm_add) } else { add.state(Look::Disabled) };
    let footer = row().w_full().gap(8.0)
        .child(spacer())
        .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.pending = None).build(k))
        .child(add.build(k));
    Dialog::new("add", title)
        .open(true)
        .modal(true)
        .width(400.0)
        .fit()
        .click_outside(true)
        .child(body)
        .footer(footer)
        .on_close(|s: &mut State| s.pending = None)
        .build(k, layer);
}

/// Confirms an uninstall; the agent then removes the app from the device(s) and forgets it.
fn uninstall_dialog(c: &Uninstall, k: &Kit, layer: &mut Vec<El>) {
    let footer = row().w_full().gap(8.0)
        .child(spacer())
        .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.confirm = None).build(k))
        .child(Button::new("Uninstall").variant(ButtonVariant::Danger).on_press(|s: &mut State| {
            let Some(c) = s.confirm.take() else { return };
            with_db(s, |db| db.request_uninstall(c.app_id, c.udid.as_deref()));
        }).build(k));
    Dialog::new("uninstall", c.title.clone())
        .description("Its data on the device is deleted too.")
        .open(true)
        .modal(true)
        .width(360.0)
        .fit()
        .click_outside(true)
        .footer(footer)
        .on_close(|s: &mut State| s.confirm = None)
        .build(k, layer);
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

fn view(s: &State, _: &mut Cx<State>) -> El {
    // Always light; the window's native chrome is forced light to match (see `main`).
    let k = rune_theme_opencode::kit(false);
    let mut layer = Vec::new();

    let mut trailing = row().gap(4.0).center_y();
    if let [(_, used)] = s.snap.accounts.as_slice() {
        let full = *used >= db::APP_ID_LIMIT;
        trailing = trailing.child(
            Badge::new(format!("{used}/{} App IDs", db::APP_ID_LIMIT))
                .variant(if full { BadgeVariant::Danger } else { BadgeVariant::Subtle })
                .build(k),
        );
    }
    if !s.snap.accounts.is_empty() {
        let add = IconButton::new(&icons::PLUS).variant(IconButtonVariant::GhostMuted).label("Add IPA");
        let add = if s.adding || s.pending.is_some() { add } else { add.on_press_tx(pick_ipa) };
        trailing = trailing.child(add.build(k));
    }
    trailing = trailing.child(settings_menu(s, k, &mut layer));
    let toolbar = Toolbar::new().title("Refill").trailing(trailing);

    let mut body = col().key("body").w_full().gap(20.0).px(16.0).pt(4.0).pb(16.0);
    if let Some(e) = &s.error {
        body = body.child(row().w_full().gap(8.0).padding(10.0).radius(8.0).fill(k.c.danger.bg)
            .child(text(e.clone()).font(k.ty.small).color(k.c.danger.fg).shrink())
            .child(spacer())
            .child(IconButton::new(&icons::CLOSE).variant(IconButtonVariant::Ghost).label("Dismiss")
                .on_press(|s: &mut State| s.error = None).build(k)));
    }
    if let Some(p) = &s.pending {
        add_dialog(s, p, k, &mut layer);
    }
    if let Some(c) = &s.confirm {
        uninstall_dialog(c, k, &mut layer);
    }
    for app in &s.snap.apps {
        let targets: Vec<&Target> = s.snap.targets.iter().filter(|t| t.app.id == app.id).collect();
        body = body.child(app_card(s, app, &targets, k, &mut layer));
    }

    let content = if s.snap.apps.is_empty() {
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

/// The menu bar icon: Open Refill and Quit Refill.
fn tray(app: AppHandle<State>) -> Result<Tray, rune::TrayError> {
    let icon = TrayIcon::from_png(include_bytes!("../../../assets/tray.png"))?.template(true);
    let spec = TraySpec::new("dev.refill.app", "Refill", icon)
        .tooltip("Refill")
        .menu(vec![TrayItem::action("open", "Open Refill"), TrayItem::Separator, TrayItem::action("quit", "Quit Refill")]);
    Tray::new(spec, move |event| match event {
        TrayEvent::Menu(id) if id == "quit" => app.quit(),
        TrayEvent::Menu(id) if id == "open" => app.open(),
        TrayEvent::Activate { .. } => app.open(),
        _ => {}
    })
}

fn main() {
    let spec = AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Refill", (520.0, 600.0), || unreachable!(), view)
    };
    // Traffic lights (14 pt tall) centred in the 48 pt toolbar band: y = (48 - 14) / 2.
    let chrome = Chrome { full_size_content: true, traffic_lights: Some((20.0, 17.0)), drag_regions: true };
    // A menu bar app: no Dock icon and no app menu, so ⌘Q can't stop refreshing. Closing the
    // window hides it; only Quit in the menu bar icon's menu ends the process.
    let mut app = RuneApp::new(spec).chrome(chrome).color_scheme(ColorScheme::Light).accessory().keep_running()
        .release_gpu_when_closed()
        .window_options(WindowOptions { resizable: false, ..Default::default() });
    if std::env::args().any(|a| a == "--hidden") {
        app = app.windowless();
    }
    let handle = app.handle();
    // The agent and watcher start with the app, not the window: a `--hidden` launch has none.
    // Headless renders (`--snap`, `--script`) show the database as it is and change nothing.
    // The tray lives until `run` returns.
    let mut _tray = None;
    if !rune::is_headless() {
        let watcher = handle.clone();
        std::thread::spawn(move || report(&watcher, watch(watcher.clone())));
        std::thread::spawn(|| refresh::agent(|line| eprintln!("{line}")));
        match tray(handle.clone()) {
            Ok(t) => _tray = Some(t),
            Err(e) => eprintln!("menu bar icon unavailable: {e}"),
        }
    }
    app.init(move || {
        let loaded = account::list()
            .and_then(|accounts| read(&Db::open(&refresh::db_path())?, &accounts, &mut Icons::default()));
        let (snap, error) = match loaded {
            Ok(snap) => (snap, None),
            Err(e) => (Snapshot::default(), Some(format!("{e:#}"))),
        };
        State { handle, snap, pending: None, adding: false, menu: None, confirm: None, open_at_login: login::enabled(), error }
    })
    .run();
}
