//! Refill's window: what's registered, where it's installed, and when it expires.
//! It only reads and writes the database; `refill agent` does the signing and installing.

#![forbid(unsafe_code)]

use refill_core::db::{self, Db, Target};
use refill_core::{data_dir, device, register};
use rune::{App, AppHandle, AppSpec, Cx, El, FileDialogOptions, ScrollSpec, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Kit};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the window rereads the database.
const RELOAD: Duration = Duration::from_secs(3);
/// How often it re-lists devices (devicectl takes about a second).
const DEVICES: Duration = Duration::from_secs(30);

/// What the background loader reads; replaced wholesale on each reload.
#[derive(Default)]
struct Snapshot {
    app_ids_used: u32,
    targets: Vec<Target>,
    /// Paired devices as (UDID, name).
    devices: Vec<(String, String)>,
}

/// An IPA picked in the Open dialog, waiting for device selection.
struct Pending {
    ipa: PathBuf,
    chosen: Vec<String>,
}

struct State {
    handle: AppHandle<State>,
    snap: Snapshot,
    pending: Option<Pending>,
    busy: bool,
    error: Option<String>,
}

fn db() -> anyhow::Result<Db> {
    std::fs::create_dir_all(data_dir())?;
    Db::open(&data_dir().join("refill.db"))
}

fn read(devices: Vec<(String, String)>) -> anyhow::Result<Snapshot> {
    let db = db()?;
    Ok(Snapshot { app_ids_used: db.app_ids_used()?, targets: db.targets()?, devices })
}

/// Rereads the database every [`RELOAD`] and pushes it into the window.
fn load_forever(handle: AppHandle<State>) {
    let mut devices = Vec::new();
    let mut listed: Option<Instant> = None;
    loop {
        if listed.is_none_or(|t| t.elapsed() >= DEVICES) {
            if let Ok(list) = device::list() {
                devices = list.into_iter().map(|d| (d.udid, d.name)).collect();
            }
            listed = Some(Instant::now());
        }
        let snap = read(devices.clone());
        handle.update(move |s, _| match snap {
            Ok(snap) => s.snap = snap,
            Err(e) => s.error = Some(format!("{e:#}")),
        });
        std::thread::sleep(RELOAD);
    }
}

fn pick_ipa(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: "Add IPA".into(), ..Default::default() }.filter("IPA", &["ipa"]);
    tx.open_file(options, |s: &mut State, result, _| match result {
        Ok(Some(ipa)) => s.pending = Some(Pending { ipa, chosen: Vec::new() }),
        Ok(None) => {}
        Err(e) => s.error = Some(e.to_string()),
    });
}

/// Registers the pending IPA off the UI thread (unpacking a large IPA takes seconds).
fn confirm_add(s: &mut State) {
    let Some(p) = s.pending.take() else { return };
    s.busy = true;
    s.error = None;
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        let result = db().and_then(|db| register::register(&db, &p.ipa, &p.chosen));
        handle.update(move |s, _| {
            s.busy = false;
            if let Err(e) = result {
                s.error = Some(format!("{e:#}"));
            }
        });
    });
}

fn refresh_now(s: &mut State) {
    if let Err(e) = db().and_then(|db| db.request_refresh()) {
        s.error = Some(format!("{e:#}"));
    }
}

fn expiry(expires: Option<i64>) -> String {
    let Some(e) = expires else { return "Not installed".into() };
    // Rounded to the nearest day.
    match (e - db::now() + 43_200).div_euclid(86_400) {
        d if e <= db::now() => format!("Expired {}d ago", -d),
        0 => "Expires today".into(),
        1 => "Expires tomorrow".into(),
        d => format!("Expires in {d}d"),
    }
}

fn add_panel(s: &State, p: &Pending, k: &Kit) -> El {
    let name = p.ipa.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut devices = col().gap(6.0);
    for (udid, dev) in &s.snap.devices {
        let chosen = p.chosen.contains(udid);
        let udid = udid.clone();
        devices = devices.child(
            Checkbox::new(chosen)
                .label(dev.clone())
                .on_toggle(move |s: &mut State| {
                    let Some(p) = &mut s.pending else { return };
                    match p.chosen.iter().position(|u| *u == udid) {
                        Some(i) => drop(p.chosen.remove(i)),
                        None => p.chosen.push(udid.clone()),
                    }
                })
                .build(k),
        );
    }
    let add = Button::new("Add").variant(ButtonVariant::Contrast);
    let add = if p.chosen.is_empty() { add } else { add.on_press(confirm_add) };
    col().key("add-panel").gap(12.0).padding(16.0).radius(10.0).fill(k.c.surface_raised)
        .child(text(name).font(k.ty.ui_medium).color(k.c.text_strong))
        .child(devices)
        .child(row().gap(8.0)
            .child(add.build(k))
            .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.pending = None).build(k)))
}

fn app_rows(s: &State, k: &Kit) -> El {
    let mut list = col().gap(16.0);
    let mut targets = s.snap.targets.iter().peekable();
    while let Some(first) = targets.next() {
        let mut group = col().key(format!("app-{}", first.app.id)).gap(6.0)
            .child(row().gap(8.0).center_y()
                .child(text(first.app.name.clone()).font(k.ty.ui_medium).color(k.c.text_strong))
                .child(text(first.app.bundle_id.clone()).font(k.ty.small).color(k.c.text_weak)));
        let mut t = Some(first);
        while let Some(target) = t {
            let mut line = col().gap(2.0).child(row().gap(8.0)
                .child(text(target.device_name.clone()).font(k.ty.ui).color(k.c.text_base))
                .child(spacer())
                .child(text(expiry(target.expires)).font(k.ty.ui).color(k.c.text_weak)));
            if let Some(e) = &target.last_error {
                let first_line = e.lines().next().unwrap_or_default().to_owned();
                line = line.child(text(first_line).font(k.ty.small).color(k.c.danger.fg).truncate());
            }
            group = group.child(line);
            t = targets.next_if(|n| n.app.id == first.app.id);
        }
        list = list.child(group);
    }
    list
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let budget = format!("App IDs this week {}/{}", s.snap.app_ids_used, db::APP_ID_LIMIT);
    let add = Button::new("Add IPA");
    let add = if s.busy || s.pending.is_some() { add } else { add.on_press_tx(pick_ipa) };
    let header = row().gap(8.0).center_y()
        .child(text(budget).font(k.ty.small).color(k.c.text_weak))
        .child(spacer())
        .child(Button::new("Refresh now").variant(ButtonVariant::Ghost).on_press(refresh_now).build(&k))
        .child(add.build(&k));

    let mut body = col().key("body").w_full().gap(16.0).padding(20.0).child(header);
    if let Some(e) = &s.error {
        body = body.child(text(e.clone()).font(k.ty.small).color(k.c.danger.fg));
    }
    if let Some(p) = &s.pending {
        body = body.child(add_panel(s, p, &k));
    }
    body = body.child(app_rows(s, &k));

    col().w_full().h_full().fill(k.c.page)
        .child(col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn main() {
    let app = App::new(AppSpec::new("Refill", (520.0, 560.0), || unreachable!(), view));
    let handle = app.handle();
    let mut loader = Some(handle.clone());
    app.init(move || {
        let (snap, error) = match read(Vec::new()) {
            Ok(snap) => (snap, None),
            Err(e) => (Snapshot::default(), Some(format!("{e:#}"))),
        };
        State { handle, snap, pending: None, busy: false, error }
    })
    .on_ready(move |_| {
        if let Some(loader) = loader.take() {
            std::thread::spawn(move || load_forever(loader));
        }
    })
    .run();
}
