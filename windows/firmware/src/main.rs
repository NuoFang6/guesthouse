// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `fill` puts the Secure Boot keys into a new variable store, and `list` shows what is in one.

use std::process::ExitCode;

use guesthouse_firmware_store::keys::{self, CERTIFICATE, GUESTHOUSE, Keys, MICROSOFT, SHA256};
use guesthouse_firmware_store::{Guid, SECURITY_DATABASE, Store, Time, Variable};

const USAGE: &str = "\
guesthouse-firmware-store fill EMPTY.fd NEW.fd --time YYYY-MM-DD --pk CERT --kek CERT... --db CERT... [--dbx dbx_x64.efiauth2]
guesthouse-firmware-store list VARS.fd";

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn day(text: &str) -> Option<Time> {
    let mut parts = text.split('-');
    let (year, month, day) =
        (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let good = parts.next().is_none() && year >= 1900 && (1..=12).contains(&month) && (1..=31).contains(&day);
    good.then(|| Time::day(year, month, day))
}

fn fill(empty: &str, new: &str, options: &[String]) -> Result<(), String> {
    let (pairs, []) = options.as_chunks::<2>() else { return Err(USAGE.into()) };
    let mut keys = Keys { platform: Vec::new(), exchange: Vec::new(), allowed: Vec::new(), revoked: None };
    let mut time = None;
    for [option, value] in pairs {
        match option.as_str() {
            "--time" => time = Some(day(value).ok_or_else(|| format!("{value} is not a day"))?),
            "--pk" if keys.platform.is_empty() => keys.platform = read(value)?,
            "--kek" => keys.exchange.push(read(value)?),
            "--db" => keys.allowed.push(read(value)?),
            "--dbx" if keys.revoked.is_none() => keys.revoked = Some(read(value)?),
            _ => return Err(USAGE.into()),
        }
    }
    let mut store = Store::open(read(empty)?).map_err(|e| format!("{empty}: {e}"))?;
    keys.enroll(&mut store, time.ok_or(USAGE)?)?;
    std::fs::write(new, store.into_file()).map_err(|e| format!("{new}: {e}"))
}

fn text(guid: &Guid) -> String {
    let [a, b, c, d, e, f, g, h, rest @ ..] = guid;
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let [first, second, third] = [hex(&[*d, *c, *b, *a]), hex(&[*f, *e]), hex(&[*h, *g])];
    format!("{first}-{second}-{third}-{}-{}", hex(&rest[..2]), hex(&rest[2..]))
}

fn describe_keys(variable: &Variable) -> Result<(), String> {
    for list in keys::lists(&variable.data)? {
        let kind = match list.kind {
            CERTIFICATE => "certificate".into(),
            SHA256 => "SHA-256 of a program".into(),
            other => text(&other),
        };
        let owner = match list.entries.first() {
            Some((MICROSOFT, _)) => "Microsoft's".into(),
            Some((GUESTHOUSE, _)) => "Guesthouse's".into(),
            Some((other, _)) => text(other),
            None => continue,
        };
        let size = list.entries[0].1.len();
        println!("    {} x {kind}, {size} bytes, {owner}", list.entries.len());
    }
    Ok(())
}

fn list(path: &str) -> Result<(), String> {
    let store = Store::open(read(path)?).map_err(|e| format!("{path}: {e}"))?;
    for variable in store.variables()? {
        let Variable { vendor, name, attributes, data, .. } = &variable;
        println!(
            "{} {} attributes 0x{attributes:x}, {} bytes",
            text(vendor),
            name.escape_debug(),
            data.len()
        );
        if *vendor == SECURITY_DATABASE || matches!(name.as_str(), "PK" | "KEK") {
            describe_keys(&variable)?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let done = match words.as_slice() {
        ["fill", empty, new, ..] => fill(empty, new, &arguments[3..]),
        ["list", path] => list(path),
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
