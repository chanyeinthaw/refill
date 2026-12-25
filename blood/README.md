# Refill in Blood

Refill rewritten in [Blood](https://blood-lang.org). It does everything the Rust app does and
replaces it: same name, bundle ID, login item and data folder, so it picks up the apps the Rust app
already keeps.

## Requirements

- Everything in the [main README](../README.md#requirements), except Rust.
- Blood 0.0.22. Its [installer](https://github.com/anomalyco/blood#readme) puts it in `~/.blood`.

## Install

Quit Refill first, then:

```sh
./blood/scripts/bundle.sh --install
```

This builds `Refill.app`, replaces `/Applications/Refill.app` with it, and builds the `refill` CLI
in `blood/build`.

State is stored in `~/Library/Application Support/Refill`. Set `REFILL_DATA_DIR` to use another
folder. The database has the same schema as the Rust app's.

## Layout

| Path | Contents |
| --- | --- |
| `core` | Provisioning, signing, devices, accounts, the database, and the refresh agent |
| `core/native/sqlite.c` | Bindings to the system SQLite |
| `app` | Refill.app, built with Blood's `ui` package |
| `app/native/mac.m` | The menu bar icon, native menus, file picker, and window setup |
| `cli` | The debugging CLI |
| `scripts/bundle.sh` | Builds the app and the CLI |

`core/template.blood` holds a copy of the files in [`template`](../template).
