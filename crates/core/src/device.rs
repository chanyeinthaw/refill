use crate::run;
use serde::Deserialize;
use std::path::Path;
use std::process::Command;

/// A physical device paired with this Mac, as reported by `devicectl list devices`.
#[derive(Debug)]
pub struct Device {
    pub udid: String,
    pub name: String,
    /// "iPhone", "iPad", …, as devicectl reports it.
    pub kind: String,
    /// devicectl's tunnel state: "connected" or "disconnected". Paired Wi-Fi devices
    /// that are reachable still report "disconnected" until something talks to them,
    /// so this is informational, not a reachability check.
    pub tunnel_state: String,
}

#[derive(Deserialize)]
struct Output {
    result: Result_,
}
#[derive(Deserialize)]
struct Result_ {
    devices: Vec<Raw>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    connection_properties: Conn,
    device_properties: Props,
    hardware_properties: Hw,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Conn {
    #[serde(default)]
    pairing_state: String,
    #[serde(default)]
    tunnel_state: String,
}
#[derive(Deserialize)]
struct Props {
    name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hw {
    reality: String,
    udid: String,
    #[serde(default)]
    device_type: String,
}

/// Paired physical devices.
pub fn list() -> anyhow::Result<Vec<Device>> {
    let out = tempfile::NamedTempFile::new()?;
    run(Command::new("/usr/bin/xcrun")
        .args(["devicectl", "list", "devices", "--quiet", "--json-output"])
        .arg(out.path()))?;
    let parsed: Output = serde_json::from_slice(&std::fs::read(out.path())?)?;
    Ok(parsed
        .result
        .devices
        .into_iter()
        .filter(|d| d.hardware_properties.reality == "physical" && d.connection_properties.pairing_state == "paired")
        .map(|d| Device {
            udid: d.hardware_properties.udid,
            name: d.device_properties.name,
            kind: d.hardware_properties.device_type,
            tunnel_state: d.connection_properties.tunnel_state,
        })
        .collect())
}

/// Bundle IDs of the user apps installed on the device. Fails if the device isn't reachable.
pub fn installed_apps(udid: &str) -> anyhow::Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Output {
        result: Apps,
    }
    #[derive(Deserialize)]
    struct Apps {
        apps: Vec<App>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct App {
        bundle_identifier: String,
    }
    let out = tempfile::NamedTempFile::new()?;
    run(Command::new("/usr/bin/xcrun")
        .args(["devicectl", "device", "info", "apps", "--quiet", "--device", udid, "--json-output"])
        .arg(out.path()))?;
    let parsed: Output = serde_json::from_slice(&std::fs::read(out.path())?)?;
    Ok(parsed.result.apps.into_iter().map(|a| a.bundle_identifier).collect())
}

/// Removes an app, and its data, from the device.
pub fn uninstall(udid: &str, bundle_id: &str) -> anyhow::Result<()> {
    run(Command::new("/usr/bin/xcrun")
        .args(["devicectl", "device", "uninstall", "app", "--quiet", "--device", udid, bundle_id]))
    .map(drop)
}

/// Installs (or replaces) a signed `.app` on the device.
pub fn install(udid: &str, app: &Path) -> anyhow::Result<()> {
    run(Command::new("/usr/bin/xcrun")
        .args(["devicectl", "device", "install", "app", "--quiet", "--device", udid])
        .arg(app))
    .map(drop)
}
