//! Refill.app: the main way to use Refill. Shows registered apps, the devices they're kept on,
//! and live refresh status, and runs the refresh agent itself. Closing the window keeps it
//! running; `--hidden` (used by Open at login) starts it without a window.

#![forbid(unsafe_code)]

use refill_core::account::{self, Account};
use refill_core::db::{self, Db, Phase, Target};
use refill_core::{device, login, refresh, register};
use rune::{
    App, AppHandle, AppSpec, Chrome, ColorScheme, Cx, El, FileDialogOptions, ScrollSpec, Tray, TrayEvent, TrayIcon,
    TrayItem, TraySpec, Tx, WindowOptions, col, el, row, spacer,
    text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem, State as Look, Toolbar,
};
use rune_theme_opencode::icons;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the window checks whether the database changed.
const POLL: Duration = Duration::from_millis(500);
/// Reload at least this often so relative times ("6 days") and accounts stay current.
const MAX_STALE: Duration = Duration::from_secs(60);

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
            let snap = read(&db, &accounts)?;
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
        Ok(Some(ipa)) => {
            let team = s.snap.roomiest().map(|a| a.team.clone());
            start_adding(s, AddTo::New { ipa, team });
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

/// Days left on the install, or None if it was never installed.
fn expiry_badge(t: &Target, k: &Kit) -> Option<El> {
    let e = t.expires?;
    // Rounded to the nearest day.
    let (label, variant) = match (e - db::now() + 43_200).div_euclid(86_400) {
        _ if e <= db::now() => ("Expired".to_owned(), BadgeVariant::Danger),
        0 => ("Today".to_owned(), BadgeVariant::Warning),
        1 => ("1 day".to_owned(), BadgeVariant::Warning),
        2 => ("2 days".to_owned(), BadgeVariant::Warning),
        d => (format!("{d} days"), BadgeVariant::Success),
    };
    Some(Badge::new(label).variant(variant).build(k))
}

/// A device error in a few words; known devicectl failures get plain names.
fn friendly(error: &str) -> String {
    let lower = error.to_lowercase();
    if ["not reachable", "error 4000", "unable to connect", "timed out", "offline"].iter().any(|p| lower.contains(p)) {
        return "Not reachable".into();
    }
    if lower.contains("maximum number of apps") {
        return "Too many free apps on this device".into();
    }
    let line = error.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
    ["ERROR:", "error:"].iter().fold(line, |l, p| l.strip_prefix(p).unwrap_or(l)).trim().to_owned()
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
        _ if t.force => ("Waiting to reinstall".into(), k.c.text_weak),
        (None, Some(e)) => {
            let retry_at = t.last_attempt.unwrap_or_default() + refresh::RETRY_AFTER.as_secs() as i64;
            let mins = (retry_at - now + 59) / 60;
            let retry = if mins > 0 { format!("retrying in {mins} min") } else { "retrying".into() };
            (format!("{} · {retry}", friendly(e)), k.c.danger.fg)
        }
        (None, None) => match (t.expires, t.last_attempt) {
            (None, _) => ("Waiting to install".into(), k.c.text_weak),
            (Some(_), Some(at)) => (format!("Refreshed {}", ago(now - at)), k.c.text_weak),
            (Some(_), None) => ("Installed".into(), k.c.text_weak),
        },
    }
}

/// An outline of the device (phone or tablet), centred in the 36 pt column under the app's
/// monogram so device names line up with the app name.
fn device_glyph(kind: &str, k: &Kit) -> El {
    let (w, h) = if kind == "iPad" { (16.0, 20.0) } else { (12.0, 20.0) };
    el().size(36.0, 36.0).center().child(el().size(w, h).radius(3.0).border(1.5, k.c.icon_base))
}

fn device_row(s: &State, t: &Target, k: &Kit, layer: &mut Vec<El>) -> El {
    let (line, color) = detail(t, k);
    let info = col().gap(1.0).shrink()
        .child(text(t.device_name.clone()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
        .child(text(line).font(k.ty.small).color(color).truncate());
    let key = format!("t-{}-{}", t.app.id, t.udid);
    let (app_id, udid) = (t.app.id, t.udid.clone());
    let udid2 = udid.clone();
    // Inert while busy; an uninstall in progress leaves nothing else to do.
    let busy = t.phase.is_some() || t.force || t.uninstall;
    let mut reinstall = MenuItem::new("Reinstall now");
    let mut stop = MenuItem::new("Stop refreshing");
    let mut uninstall = MenuItem::new("Uninstall from device").key("uninstall").danger(true);
    if !busy {
        reinstall = reinstall.on_select(move |s: &mut State| with_db(s, |db| db.request_reinstall(app_id, &udid)));
        stop = stop.on_select(move |s: &mut State| {
            with_db(s, |db| match db.remove_target(app_id, &udid2)? {
                Some(ipa) => register::delete_stored(&ipa),
                None => Ok(()),
            })
        });
        let (udid, title) = (t.udid.clone(), format!("Uninstall {} from {}?", t.app.name, t.device_name));
        uninstall = uninstall.on_select(move |s: &mut State| confirm_uninstall(s, app_id, Some(udid.clone()), title.clone()));
    }
    let actions = menu(s, &key, menu_button(s, &key, &icons::OUTLINE_DOTS, &format!("{} actions", t.device_name), k))
        .min_width(220.0)
        .item(reinstall)
        .item(stop)
        .separator()
        .item(uninstall)
        .build(k, layer);
    let mut r = row().key(key.clone()).w_full().min_h(52.0).py(6.0).gap(12.0).center_y()
        .child(device_glyph(&t.device_kind, k))
        .child(info)
        .child(spacer());
    if let Some(badge) = expiry_badge(t, k).filter(|_| !t.uninstall && !t.missing) {
        r = r.child(badge);
    }
    r.child(actions)
}

/// A square with the app's initial, standing in for its icon.
fn monogram(name: &str, k: &Kit) -> El {
    let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
    el().size(36.0, 36.0).radius(9.0).center().fill(k.c.layer_03)
        .child(text(initial).font(k.ty.ui_medium).color(k.c.text_strong))
}

fn app_card(s: &State, targets: &[&Target], k: &Kit, layer: &mut Vec<El>) -> El {
    let app = &targets[0].app;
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
    let uninstall_all = match targets.len() {
        1 => format!("Uninstall {} from {}?", app.name, targets[0].device_name),
        n => format!("Uninstall {} from {n} devices?", app.name),
    };
    let actions = menu(s, &key, menu_button(s, &key, &icons::OUTLINE_DOTS, &format!("{} actions", app.name), k))
        .min_width(200.0)
        .item(MenuItem::new("Add device…").key("add-device").on_select(move |s: &mut State| {
            start_adding(s, AddTo::Existing { app_id, name: name.clone() })
        }))
        .item(MenuItem::new("Stop refreshing everywhere").on_select(move |s: &mut State| {
            with_db(s, |db| register::delete_stored(&db.remove_app(app_id)?))
        }))
        .separator()
        .item(MenuItem::new("Uninstall from all devices").danger(true).on_select(move |s: &mut State| {
            confirm_uninstall(s, app_id, None, uninstall_all.clone())
        }))
        .build(k, layer);
    let header = row().gap(12.0).center_y()
        .child(monogram(&app.name, k))
        .child(col().gap(1.0).shrink()
            .child(text(app.name.clone()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
            .child(text(subtitle).font(k.ty.small).color(k.c.text_weak).truncate()))
        .child(spacer())
        .child(actions);
    // One flat card: the header, then device rows. Dividers start at the text column, as in
    // macOS lists; the first spans the card to separate the header.
    let mut card = col().key(key).w_full().px(14.0).pt(12.0).pb(4.0).radius(12.0)
        .fill(k.c.surface_raised).border(1.0, k.c.border_weak)
        .child(header.pb(12.0))
        .child(el().h(1.0).mx(-14.0).fill(k.c.border_weak));
    for (i, t) in targets.iter().enumerate() {
        if i > 0 {
            card = card.child(el().h(1.0).ml(48.0).fill(k.c.border_weak));
        }
        card = card.child(device_row(s, t, k, layer));
    }
    card
}

/// A selectable list row: leading glyph, title and detail, a check when selected. Rows that
/// can't be chosen are dimmed and inert.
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
            if offered.is_empty() {
                body = body.child(text("No other paired devices").font(k.ty.ui).color(k.c.text_weak).padding(8.0));
            }
            for d in offered {
                let used = s.snap.targets.iter().filter(|t| t.udid == d.udid).count() as u32;
                let full = used >= db::APPS_PER_DEVICE;
                let detail = if full {
                    format!("Full · {used} of {} free apps", db::APPS_PER_DEVICE)
                } else {
                    format!("{used} of {} free apps", db::APPS_PER_DEVICE)
                };
                let selected = p.chosen.contains(&d.udid);
                let row = choice_row(format!("dev-{}", d.udid), device_glyph(&d.kind, k), &d.name, &detail, selected, k);
                body = body.child(if full {
                    row.opacity(0.5)
                } else {
                    let udid = d.udid.clone();
                    row.on_press(move |s: &mut State| {
                        let Some(p) = &mut s.pending else { return };
                        match p.chosen.iter().position(|u| *u == udid) {
                            Some(i) => drop(p.chosen.remove(i)),
                            None => p.chosen.push(udid.clone()),
                        }
                    })
                });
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

    let mut body = col().key("body").w_full().gap(12.0).px(16.0).pt(4.0).pb(16.0);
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
    let mut rest = s.snap.targets.iter().peekable();
    while let Some(first) = rest.next() {
        let mut group = vec![first];
        while let Some(t) = rest.next_if(|t| t.app.id == first.app.id) {
            group.push(t);
        }
        body = body.child(app_card(s, &group, k, &mut layer));
    }

    let content = if s.snap.targets.is_empty() {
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
    let mut app = App::new(spec).chrome(chrome).color_scheme(ColorScheme::Light).accessory().keep_running()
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
        let loaded = account::list().and_then(|accounts| read(&Db::open(&refresh::db_path())?, &accounts));
        let (snap, error) = match loaded {
            Ok(snap) => (snap, None),
            Err(e) => (Snapshot::default(), Some(format!("{e:#}"))),
        };
        State { handle, snap, pending: None, adding: false, menu: None, confirm: None, open_at_login: login::enabled(), error }
    })
    .run();
}
