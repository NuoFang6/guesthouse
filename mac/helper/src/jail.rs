// SPDX-License-Identifier: GPL-2.0-or-later
//! What a helper may still do once it has opened what it needs.

use guesthouse_jail::macos::{self, Access, OFF, Otherwise, Place, Plan, Rule, Services, VARIABLE, plans};
use std::path::{Path, PathBuf};

/// The keeper's plan, entered once its socket is bound. Returns the spelling of the socket the
/// keeper may remove at its end, which is the system's own where the plan was entered (a link
/// such as /tmp on the way would be refused).
///
/// Nothing is said when it worked: the agent reads this log's last line as the graphics process's
/// last words. An explicit opt-out is said, and so is a sandbox that could not be entered. The
/// keeper stays then: the graphics process it serves is not confined either, so a keeper without
/// its sandbox is no more than every machine had before, and one that left would cost the machine
/// the process that takes over after a crash.
pub fn keeper(socket: &Path) -> PathBuf {
    enter("pvg-host: keeper", socket, plans::keeper)
}

/// The decoder connects again at the same path whenever QEMU drops the connection.
pub fn decode(socket: &Path) {
    enter("guesthouse-vdec", socket, |socket| {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/Users"));
        decode_plan(socket, &home)
    });
}

// VideoToolbox uses the system's decoder service. Until its needs are known in full, keep
// system reads and Mach services available, but take away the home folder and all file writes.
fn decode_plan(socket: &Path, home: &Path) -> Plan {
    Plan {
        otherwise: Otherwise::Allowed,
        rules: vec![
            Rule::allow(Access::Connect, Place::Exactly(socket.to_owned())),
            Rule::deny(Access::AnyRead, Place::Under(home.to_owned())),
            Rule::deny(Access::AnyWrite, Place::Anywhere),
        ],
        services: Services::Any,
        ..Plan::nothing()
    }
}

fn enter(name: &str, socket: &Path, plan: fn(&Path) -> Plan) -> PathBuf {
    if !macos::wanted() {
        eprintln!("{name}: running without a sandbox ({VARIABLE}={OFF})");
        return socket.to_owned();
    }
    let entered = std::path::absolute(socket)
        .map_err(|why| why.to_string())
        .and_then(|path| macos::apply(&plan(&path)).map_err(|why| why.to_string()));
    match entered {
        Ok(applied) => applied.paths.into_iter().next().unwrap_or_else(|| socket.to_owned()),
        Err(why) => {
            eprintln!("{name}: running without a sandbox: {why}");
            socket.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn the_decoder_may_connect_only_to_its_socket_and_cannot_read_home_or_write_anywhere() {
        let home = Path::new("/Users/a (test)");
        let socket = home.join("Run/\"decoder\".sock");
        let profile = decode_plan(&socket, home).profile();
        assert_eq!(
            profile.text,
            "(version 1)\n\
             (allow default)\n\
             (deny network*)\n\
             (allow network-outbound (literal (param \"PATH0\")))\n\
             (deny file-read* (subpath (param \"PATH1\")))\n\
             (deny file-write*)\n\
             (deny process-fork process-exec*)\n"
        );
        assert_eq!(
            profile.parameters,
            [
                ("PATH0".into(), socket.as_os_str().as_bytes().to_vec()),
                ("PATH1".into(), home.as_os_str().as_bytes().to_vec()),
            ]
        );
    }
}
