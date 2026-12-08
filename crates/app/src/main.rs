//! Refill's window: registered apps, the devices they're kept on, and live refresh status.
//! It also runs the refresh agent in-process unless the LaunchAgent already holds the lock.

#![forbid(unsafe_code)]

use refill_core::db::{self, Db, Phase, Target};
use refill_core::{data_dir, device, refresh, register};
use rune::{App, AppHandle, AppSpec, Chrome, Cx, El, FileDialogOptions, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, Checkbox, IconButton, IconButtonVariant, Kit, Toolbar};
use rune_theme_opencode::icons;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the window checks whether the database changed.
const POLL: Duration = Duration::from_millis(500);
/// Reload at least this often so relative times ("6 days") stay current.
const MAX_STALE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Snapshot {
    app_ids_used: u32,
    targets: Vec<Target>,
}

/// An IPA picked in the Open dialog, waiting for device selection.
struct Pending {
    ipa: PathBuf,
    /// Paired devices as (UDID, name); None while listing.
    devices: Option<Vec<(String, String)>>,
    chosen: Vec<String>,
}

struct State {
    handle: AppHandle<State>,
    snap: Snapshot,
    pending: Option<Pending>,
    adding: bool,
    error: Option<String>,
}

fn read(db: &Db) -> anyhow::Result<Snapshot> {
    Ok(Snapshot { app_ids_used: db.app_ids_used()?, targets: db.targets()? })
}

/// Pushes a new snapshot into the window whenever the database changes.
fn watch(handle: AppHandle<State>) -> anyhow::Result<()> {
    let db = Db::open(&refresh::db_path())?;
    let mut seen = None;
    let mut loaded = Instant::now();
    loop {
        let version = db.data_version()?;
        if seen != Some(version) || loaded.elapsed() >= MAX_STALE {
            seen = Some(version);
            loaded = Instant::now();
            let snap = read(&db)?;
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
            s.pending = Some(Pending { ipa, devices: None, chosen: Vec::new() });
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
    s.adding = true;
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        let result = Db::open(&refresh::db_path()).and_then(|db| register::register(&db, &p.ipa, &p.chosen));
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

fn app_card(targets: &[&Target], k: &Kit) -> El {
    let app = &targets[0].app;
    let app_id = app.id;
    let header = row().gap(12.0).center_y()
        .child(monogram(&app.name, k))
        .child(col().gap(1.0).shrink()
            .child(text(app.name.clone()).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
            .child(text(app.bundle_id.clone()).font(k.ty.small).color(k.c.text_weak).truncate()))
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
    let add = if p.chosen.is_empty() { add } else { add.on_press(confirm_add) };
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

fn empty(k: &Kit) -> El {
    col().key("empty").w_full().grow(1.0).center().gap(12.0).pb(48.0)
        .child(text("No apps").font(k.ty.ui_medium).color(k.c.text_weak))
        .child(Button::new("Add IPA").variant(ButtonVariant::Contrast).on_press_tx(pick_ipa).build(k))
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());

    let budget = Badge::new(format!("{}/{} App IDs", s.snap.app_ids_used, db::APP_ID_LIMIT))
        .variant(if s.snap.app_ids_used >= db::APP_ID_LIMIT { BadgeVariant::Danger } else { BadgeVariant::Subtle });
    let add = IconButton::new(&icons::PLUS).variant(IconButtonVariant::Ghost).label("Add IPA");
    let add = if s.adding || s.pending.is_some() { add } else { add.on_press_tx(pick_ipa) };
    let toolbar = Toolbar::new().title("Refill")
        .trailing(row().gap(8.0).center_y().child(budget.build(k)).child(add.build(k)));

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
        body = body.child(app_card(&group, k));
    }

    let content = if s.snap.targets.is_empty() && s.pending.is_none() {
        empty(k)
    } else {
        col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body)
    };
    col().w_full().h_full().fill(k.c.bg_base).child(toolbar.build(k)).child(content)
}

fn main() {
    let spec = AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("Refill", (520.0, 600.0), || unreachable!(), view)
    };
    let chrome = Chrome { full_size_content: true, traffic_lights: Some((16.0, 25.0)), drag_regions: true };
    let app = App::new(spec).chrome(chrome);
    let handle = app.handle();
    let mut started = Some(handle.clone());
    app.init(move || {
        let (snap, error) = match Db::open(&refresh::db_path()).and_then(|db| read(&db)) {
            Ok(snap) => (snap, None),
            Err(e) => (Snapshot::default(), Some(format!("{e:#}"))),
        };
        State { handle, snap, pending: None, adding: false, error }
    })
    .on_ready(move |_| {
        let Some(handle) = started.take() else { return };
        let watcher = handle.clone();
        std::thread::spawn(move || report(&watcher, watch(watcher.clone())));
        std::thread::spawn(|| refresh::agent(|line| eprintln!("{line}")));
    })
    .run();
}
