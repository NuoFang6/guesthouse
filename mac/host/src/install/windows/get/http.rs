// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One HTTP response per curl process. Inspect redirects before sending the next request.
//! Pass signed URLs over stdin only. Never return the server's text, URLs or curl diagnostics.

use super::{EXPIRED, INTERRUPTED, PAGE_CHANGED};
use crate::install::fetch::{Head, read_head};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

const HOSTS: &[&str] = &["software.download.prss.microsoft.com", "software-download.microsoft.com"];
const MAX_SIZE: u64 = 16 * 1024 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Site {
    #[cfg(test)]
    pub(super) local: Option<std::net::SocketAddr>,
}

impl Site {
    pub(super) fn validate(&self, url: &str) -> Result<(), String> {
        if url.len() > 16384
            || !url.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'"' | b'\\' | b'#'))
        {
            return Err(PAGE_CHANGED.into());
        }
        #[cfg(test)]
        if let Some(address) = self.local {
            return if address.ip().is_loopback() && url.starts_with(&format!("http://{address}/")) {
                Ok(())
            } else {
                Err(PAGE_CHANGED.into())
            };
        }
        let (host, _) = url.strip_prefix("https://").and_then(|u| u.split_once('/')).ok_or(PAGE_CHANGED)?;
        if !HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed)) {
            return Err(PAGE_CHANGED.into());
        }
        Ok(())
    }

    pub(super) fn head(&self, link: &str) -> Result<Head, String> {
        self.request(link, None, |code, headers, _| {
            let head = read_head(headers);
            if code != 200 || !matches!(head.length, Some(1..=MAX_SIZE)) {
                return Err(PAGE_CHANGED.into());
            }
            Ok(head)
        })
    }

    pub(super) fn get(
        &self,
        link: &str,
        from: u64,
        total: u64,
        write: impl FnOnce(&mut dyn Read, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        self.request(link, Some(from), |code, headers, body| {
            let start = match code {
                200 if field(headers, "content-range").is_none() => 0,
                206 if from > 0
                    && field(headers, "content-range")
                        == Some(format!("bytes {from}-{}/{total}", total - 1).as_str()) =>
                {
                    from
                }
                _ => return Err(PAGE_CHANGED.into()),
            };
            if field(headers, "content-length").and_then(|v| v.parse::<u64>().ok()) != Some(total - start) {
                return Err(PAGE_CHANGED.into());
            }
            write(body, start)
        })
    }

    fn request<T>(
        &self,
        link: &str,
        from: Option<u64>,
        consume: impl FnOnce(u16, &str, &mut dyn Read) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut url = link.to_owned();
        for _ in 0..=4 {
            self.validate(&url)?;
            let mut cmd = Command::new("/usr/bin/curl");
            cmd.args([
                "-q",
                "--silent",
                "--globoff",
                "--include",
                "--suppress-connect-headers",
                "--connect-timeout",
                "15",
                "--speed-limit",
                "1",
                "--speed-time",
                "45",
                "--config",
                "-",
            ]);
            #[cfg(test)]
            if self.local.is_some() {
                cmd.args(["--noproxy", "*"]);
            }
            #[cfg(not(test))]
            cmd.args(["--proto", "=https"]);
            match from {
                None => {
                    cmd.arg("--head");
                }
                Some(0) => {}
                Some(offset) => {
                    cmd.arg("--range").arg(format!("{offset}-"));
                }
            }
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| "Cannot start the Mac download service.")?;
            let result = (|| {
                writeln!(child.stdin.take().unwrap(), "url = \"{url}\"").map_err(|_| INTERRUPTED)?;
                let mut reader = BufReader::new(child.stdout.take().unwrap());
                let (code, headers) = response(&mut reader)?;
                if matches!(code, 301 | 302 | 303 | 307 | 308) {
                    let next = field(&headers, "location").ok_or(PAGE_CHANGED)?;
                    // Root-relative redirects stay on the already validated host.
                    url = if next.starts_with('/') && !next.starts_with("//") {
                        let (scheme, rest) = url.split_once("://").ok_or(PAGE_CHANGED)?;
                        let (host, _) = rest.split_once('/').ok_or(PAGE_CHANGED)?;
                        format!("{scheme}://{host}{next}")
                    } else {
                        next.to_owned()
                    };
                    return Ok(None);
                }
                if matches!(code, 401 | 403 | 404 | 410) {
                    return Err(EXPIRED.to_string());
                }
                if code >= 500 {
                    return Err(INTERRUPTED.into());
                }
                if field(&headers, "content-type")
                    .is_some_and(|s| s.to_ascii_lowercase().contains("text/html"))
                {
                    return Err(PAGE_CHANGED.into());
                }
                Ok(Some((code, headers, reader)))
            })();
            let result = match result {
                Ok(Some((code, headers, mut reader))) => consume(code, &headers, &mut reader),
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    other?;
                    continue;
                }
            };
            if result.is_err() {
                let _ = child.kill();
            }
            let status = child.wait().map_err(|_| INTERRUPTED)?;
            let value = result?;
            return if status.success() { Ok(value) } else { Err(INTERRUPTED.into()) };
        }
        Err(PAGE_CHANGED.into())
    }
}

fn field<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn response(reader: &mut impl BufRead) -> Result<(u16, String), String> {
    let mut headers = Vec::new();
    let mut bounded = reader.take(64 * 1024);
    loop {
        let line = guesthouse_basics::capped_line::read_capped_bytes(&mut bounded, 64 * 1024)
            .map_err(|_| INTERRUPTED)?
            .ok_or(INTERRUPTED)?;
        headers.extend_from_slice(&line);
        if matches!(line.as_slice(), b"\r\n" | b"\n") {
            break;
        }
    }
    let headers = String::from_utf8(headers).map_err(|_| PAGE_CHANGED)?;
    let code = headers.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or(PAGE_CHANGED)?;
    Ok((code, headers))
}
