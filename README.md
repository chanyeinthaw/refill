# Refill

<img src="assets/icon.svg" width="96" alt="Refill icon">

Refill keeps iOS apps signed with a free Apple ID installed on your devices. Apps signed this way
stop launching after 7 days. Refill re-signs and reinstalls them over Wi-Fi before that happens.

It replaces AltStore and SideStore on a Mac that stays on. It uses Apple's own tools (`xcodebuild`,
`codesign`, `devicectl`), so it doesn't depend on reverse-engineered signing or anisette servers.

## Requirements

- A Mac with Xcode, signed in to your Apple ID in **Xcode → Settings → Accounts**.
- iPhones or iPads paired with the Mac and reachable over the network. Pair a device once in
  **Xcode → Window → Devices and Simulators**.
- [Blood](https://blood-lang.org) 0.0.22, to build Refill. Its installer puts it in `~/.blood`.

## Install

```sh
git clone https://github.com/chanyeinthaw/refill
cd refill
./scripts/bundle.sh --install
```

This builds `Refill.app`, with the `refill` CLI inside it, and copies it to `/Applications`.
Quit Refill before reinstalling it.

## Use

Refill runs in the menu bar. Closing its window doesn't stop it; only **Quit Refill** in the menu
bar does.

1. Click **+** and choose an unsigned IPA.
2. Select the devices to keep it on, then click **Add**.

Refill installs the app within a few seconds. It then reinstalls the app whenever the install is
within 3 days of expiring and the device is reachable. Each device row shows what is happening
and how many days are left.

To keep refreshing after a restart, turn on **Open at login** in the gear menu.

To update an app, add the new IPA with **+**, or choose **Replace IPA…** in the app's **⋯** menu.
Refill replaces its stored copy and reinstalls the app on every device. The app keeps its data.

Each app's **⋯** menu adds devices or removes the app. Each device's **⋯** menu reinstalls now,
stops refreshing, or uninstalls the app from that device.

## How it works

For each bundle ID in the IPA (the app and each extension), Refill:

1. Builds a small template Xcode project with that bundle ID, which makes Xcode register the
   App ID and device and download a 7-day provisioning profile. When the cached profile is about
   to expire, Refill moves it aside first so Xcode downloads a new one.
2. Embeds the profile and signs the bundle with `codesign`, using the profile's entitlements.
   Frameworks are signed first, then extensions, then the app.

It then installs the app with `xcrun devicectl device install app`.

Refill also checks each reachable device every 10 minutes. If you delete an app from a device,
Refill stops reinstalling it there until you choose **Reinstall now**.

State is stored in `~/Library/Application Support/Refill`: a SQLite database, copies of the
registered IPAs, and app icons.

## Free account limits

- **10 new App IDs per account in 7 days.** Each extension uses one App ID. Re-signing an existing
  App ID doesn't use any. Refill counts usage per account and refuses to go over the limit. The
  toolbar shows the count.
- **3 apps per device.** The device enforces this limit. When a device is full, its row shows
  the error.
- **Bundle IDs owned by another team** get a suffix with your team ID, for example
  `com.example.app.abcde12345`. The suffix is the same on every run, so the app keeps one App ID.
- **Capabilities** such as App Groups, iCloud, and push notifications aren't supported. Refill
  signs only with the entitlements of a basic free profile.

## Several accounts

Refill finds every account signed in to Xcode from its Apple Development certificate in the
keychain. With more than one account, the add dialog asks which account to sign with. Each
account has its own App ID limit.

## Command line

`Refill.app/Contents/Helpers/refill` controls everything the app does, for scripts and agents. It
prints JSON only; a failure prints `{"error": "…"}` and exits 1. Run `refill --help` for the
commands.

```sh
refill=/Applications/Refill.app/Contents/Helpers/refill
$refill status
$refill add ~/Downloads/App.ipa --device "Pinn's iPad"
$refill reinstall App "Pinn's iPad" && $refill wait App "Pinn's iPad"
```

The CLI and the app share one database. Requests such as `reinstall` and `uninstall` are carried
out by the running app, and `wait` returns when they finish. `refresh` does the work itself only
when the app isn't running.

## Project layout

| Path | Contents |
| --- | --- |
| `core` | Provisioning, signing, devices, accounts, the database, and the refresh agent |
| `core/native/sqlite.c` | Bindings to the system SQLite |
| `app` | Refill.app, built with Blood's `ui` package |
| `app/native/mac.m` | The menu bar icon, native menus, file picker, and window setup |
| `cli` | The `refill` CLI |
| `template` | The Xcode project used to fetch profiles (generated from `project.yml` with XcodeGen). `core/template.blood` embeds a copy |
| `assets` | App and menu bar icons (SVG sources and generated files) |
| `scripts/bundle.sh` | Builds `Refill.app` with the CLI inside |

## License

MIT. See [LICENSE](LICENSE).
