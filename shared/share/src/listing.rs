// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The XML a WebDAV client expects.

use crate::anchored::Info;
use crate::inside::quote;
use jiff::Timestamp;
use std::fmt::Write as _;

/// File times Windows sets, and is told it has, which it needs to finish a copy.
pub const WINDOWS: &str = "urn:schemas-microsoft-com:";
const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>";
const MULTISTATUS: &str = "<D:multistatus xmlns:D=\"DAV:\">";
const END: &str = "</D:multistatus>";

pub fn http_date(seconds: i64) -> String {
    // A time jiff can't hold is none a file has, so it becomes the start of 1970.
    let time = Timestamp::from_second(seconds).unwrap_or(Timestamp::UNIX_EPOCH);
    time.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn etag(info: Info) -> String {
    let (inode, modified_ns, changed, changed_ns) = info.version;
    format!("W/\"{inode:x}-{:x}-{:x}-{modified_ns:x}-{changed:x}-{changed_ns:x}\"", info.size, info.modified)
}

#[derive(Default)]
struct Date {
    seconds: Option<i64>,
    text: String,
}

impl Date {
    fn format(&mut self, seconds: i64, format: impl FnOnce(i64) -> String) -> &str {
        if self.seconds != Some(seconds) {
            self.seconds = Some(seconds);
            self.text = format(seconds);
        }
        &self.text
    }
}

pub struct Listing {
    xml: String,
    record: String,
    modified: Date,
    created: Date,
}

impl Listing {
    pub fn new() -> Self {
        let mut xml = String::with_capacity(512);
        xml.push_str(XML_HEADER);
        xml.push_str(MULTISTATUS);
        Self { xml, record: String::new(), modified: Date::default(), created: Date::default() }
    }

    /// Append a complete response only if the closing tag will still fit.
    pub fn entry(&mut self, info: Info, href: &[u8], limit: usize) -> std::io::Result<()> {
        self.record.clear();
        let kind = if info.is_folder { "<D:collection/>" } else { "" };
        let slash = if info.is_folder && !href.ends_with(b"/") { "/" } else { "" };
        // quote() emits only URL-safe ASCII and escapes XML metacharacters.
        write!(
            self.record,
            "<D:response><D:href>{}{slash}</D:href><D:propstat><D:prop>\
             <D:resourcetype>{kind}</D:resourcetype>",
            quote(href),
        )
        .unwrap();
        if !info.is_folder {
            write!(self.record, "<D:getcontentlength>{}</D:getcontentlength>", info.size).unwrap();
        }
        if info.is_file {
            write!(self.record, "<D:getetag>{}</D:getetag>", etag(info)).unwrap();
        }
        let modified = self.modified.format(info.modified, http_date);
        let created = self.created.format(info.created, |seconds| {
            Timestamp::from_second(seconds).unwrap_or(Timestamp::UNIX_EPOCH).to_string()
        });
        write!(
            self.record,
            "<D:getlastmodified>{modified}</D:getlastmodified><D:creationdate>{created}</D:creationdate>\
             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        )
        .unwrap();
        if self.xml.len() + self.record.len() + END.len() > limit {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.xml.push_str(&self.record);
        Ok(())
    }

    pub fn finish(mut self) -> String {
        self.xml.push_str(END);
        self.xml
    }
}

pub fn xml_response(entries: &str) -> String {
    format!("{XML_HEADER}{MULTISTATUS}{entries}</D:multistatus>")
}

pub fn proppatch_body(href: &str, names: &[&str]) -> String {
    let names: String = names.iter().map(|name| format!("<{name} xmlns=\"{WINDOWS}\"/>")).collect();
    xml_response(&format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop>{names}</D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        escape(href)
    ))
}

pub fn lock_body(token: &str) -> String {
    format!(
        "{XML_HEADER}<D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>\
         <D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth>\
         <D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken>\
         </D:activelock></D:lockdiscovery></D:prop>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_is_written_the_way_http_wants_it() {
        // The example date from the HTTP standard.
        assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
    }

    #[test]
    fn a_time_too_far_off_to_hold_becomes_the_start_of_1970() {
        assert_eq!(http_date(i64::MAX), "Thu, 01 Jan 1970 00:00:00 GMT");
    }
}
