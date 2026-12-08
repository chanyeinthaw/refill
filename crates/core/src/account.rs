//! Signing accounts, discovered from the keychain. Signing in happens in Xcode (Settings →
//! Accounts); each Apple Development certificate Xcode creates there carries its team ID.

use crate::run;
use anyhow::{Context, bail};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Development team ID, e.g. `ABCDE12345`.
    pub team: String,
    /// The Apple ID from the certificate name, e.g. `you@example.com`.
    pub name: String,
    /// The certificate's SHA-1, passed to `codesign -s`.
    pub identity: String,
}

/// Valid Apple Development identities, one per team.
pub fn list() -> anyhow::Result<Vec<Account>> {
    let found = String::from_utf8(run(Command::new("/usr/bin/security")
        .args(["find-identity", "-v", "-p", "codesigning"]))?)?;
    // `  1) <SHA-1> "Apple Development: you@example.com (ABCDE12345)"`
    let identities: Vec<(&str, &str)> = found
        .lines()
        .filter_map(|l| {
            let (_, rest) = l.split_once(") ")?;
            let (sha, name) = rest.split_once(' ')?;
            let name = name.trim_matches('"');
            name.starts_with("Apple Development:").then_some((sha, name))
        })
        .collect();

    let mut accounts: Vec<Account> = Vec::new();
    for (sha, cert_name) in identities {
        let team = team_of(sha, cert_name)?;
        if accounts.iter().any(|a| a.team == team) {
            continue;
        }
        let name = cert_name
            .trim_start_matches("Apple Development:")
            .rsplit_once(" (")
            .map_or(cert_name, |(n, _)| n)
            .trim()
            .to_owned();
        accounts.push(Account { team, name, identity: sha.to_owned() });
    }
    Ok(accounts)
}

/// Finds `team` among the keychain's accounts.
pub fn find(team: &str) -> anyhow::Result<Account> {
    match list()?.into_iter().find(|a| a.team == team) {
        Some(a) => Ok(a),
        None => bail!("no Apple Development certificate for team {team}; sign in to that account in Xcode"),
    }
}

/// Reads the team ID (the subject's OU) from the certificate with this SHA-1.
fn team_of(sha: &str, cert_name: &str) -> anyhow::Result<String> {
    let certs = String::from_utf8(run(Command::new("/usr/bin/security")
        .args(["find-certificate", "-a", "-Z", "-p", "-c", cert_name]))?)?;
    // Blocks of `SHA-1 hash: <hex>` followed by a PEM certificate.
    let pem = certs
        .split("SHA-1 hash: ")
        .find(|block| block.starts_with(sha))
        .and_then(|block| block.find("-----BEGIN").map(|i| &block[i..]))
        .with_context(|| format!("certificate {sha} not in keychain"))?;

    let mut openssl = Command::new("/usr/bin/openssl")
        .args(["x509", "-noout", "-subject", "-nameopt", "multiline"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    std::io::Write::write_all(&mut openssl.stdin.take().context("openssl stdin")?, pem.as_bytes())?;
    let out = openssl.wait_with_output()?;
    let subject = String::from_utf8(out.stdout)?;
    subject
        .lines()
        .find_map(|l| l.trim().strip_prefix("organizationalUnitName"))
        .map(|v| v.trim_start_matches([' ', '=']).trim().to_owned())
        .with_context(|| format!("certificate {sha} has no team (OU)"))
}
