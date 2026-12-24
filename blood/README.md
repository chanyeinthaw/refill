# Refill Blood

Refill rewritten in [Blood](https://blood-lang.org). It does everything the Rust app does and installs
next to it: its own app, menu bar icon, login item and data folder.

## Requirements

- Everything in the [main README](../README.md#requirements), except Rust.
- Blood 0.0.22. Its [installer](https://github.com/anomalyco/blood#readme) puts it in `~/.blood`.

## Install

```sh
./blood/scripts/bundle.sh --install
```

This builds `Refill Blood.app`, copies it to `/Applications`, and builds the `refill-blood` CLI in
`blood/build`.

## Running both apps

The two apps keep separate state, so an app added to both is refreshed by both. Each app also counts
only the App IDs it registered itself towards the 10 per week. Quit one of them if you keep the same
apps in both.

State is stored in `~/Library/Application Support/Refill Blood`. Set `REFILL_DATA_DIR` to use another
folder. The database has the same schema as the Rust app's.

## Layout

| Path | Contents |
| --- | --- |
| `core` | Provisioning, signing, devices, accounts, the database, and the refresh agent |
| `core/native/sqlite.c` | Bindings to the system SQLite |
| `app` | Refill Blood.app, built with Blood's `ui` package |
| `app/native/mac.m` | The menu bar icon, native menus, file picker, and window setup |
| `cli` | The debugging CLI |
| `scripts/bundle.sh` | Builds the app and the CLI |

`core/template.blood` holds a copy of the files in [`template`](../template).
