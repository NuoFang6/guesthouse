//! The Linux host's pieces, as its own tests in `app-core` held them. Its answer files are pinned byte
//! for byte there, in `tests/answers-golden/`.

use super::editions::*;
use super::lean::*;
use super::ubuntu::{META_DATA, fill_template};
use super::wim::*;
use super::windows_guest::*;
use super::xml_text;
use super::zones::*;

#[test]
fn xml_text_escapes_what_xml_reads_the_apostrophe_too() {
    assert_eq!(xml_text("a<b>&\"c'"), "a&lt;b&gt;&amp;&quot;c&apos;");
    assert_eq!(xml_text("plain"), "plain");
    assert_eq!(xml_text("Zoë 日本"), "Zoë 日本");
}

#[test]
fn an_edition_on_the_list_has_its_key_and_a_year_on_the_end_is_the_same_edition() {
    assert_eq!(edition_key(WINDOWS_EDITION), Some("W269N-WFGWX-YVC9B-4J6C9-T83GX"));
    assert_eq!(edition_key("Windows 11 IoT Enterprise LTSC"), Some("KBN8V-HFGQ4-MGXVD-347P6-PDQGT"));
    assert_eq!(edition_key("Windows 11 IoT Enterprise LTSC 2024"), Some("KBN8V-HFGQ4-MGXVD-347P6-PDQGT"));
    assert_eq!(edition_key("Windows 11 Enterprise LTSC"), None, "an edition not run here has no key");
    assert!(!same_edition("Windows 11 Pro N", WINDOWS_EDITION));
}

#[test]
fn the_wim_reader_takes_the_images_a_block_lists() {
    let xml = "<IMAGE INDEX=\"1\"><NAME>x</NAME><BUILD>many</BUILD><ARCH>9</ARCH></IMAGE>";
    assert!(images_in(xml).is_empty(), "a build that is no number is passed over");
    let xml = "<IMAGE INDEX=\"1\"><NAME>Windows 11 Pro</NAME><ARCH>9</ARCH><BUILD>26100</BUILD></IMAGE>";
    assert_eq!(images_in(xml), [("Windows 11 Pro".into(), "Windows 11 Pro".into(), 26100, WIM_AMD64.into())]);
    let xml = "<WIM><IMAGE INDEX=\"1\"><NAME>Windows 11 Pro N</NAME><WINDOWS><ARCH>9</ARCH>\
               <VERSION><BUILD>28000</BUILD></VERSION></WINDOWS></IMAGE></WIM>";
    let text: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut file = vec![0; WIM_HEADER_SIZE];
    file[..8].copy_from_slice(WIM_MAGIC);
    file[WIM_XML_ENTRY..WIM_XML_ENTRY + 8].copy_from_slice(&(text.len() as u64 | 1 << 56).to_le_bytes());
    file[WIM_XML_ENTRY + 8..WIM_XML_ENTRY + 16].copy_from_slice(&(WIM_HEADER_SIZE as u64).to_le_bytes());
    file.extend(text);
    let read = wim_xml(&mut file.as_slice()).unwrap();
    assert_eq!(read, xml);
    let images = images_in(&read);
    let [(name, _, build, architecture)] = images.as_slice() else {
        panic!("expected exactly one image, got {images:?}");
    };
    assert_eq!((name.as_str(), *build, architecture.as_str()), ("Windows 11 Pro N", 28000, WIM_AMD64));
    assert_eq!(edition_key(name), Some("MH37W-N47XK-V7XM9-C7227-GCQG9"));
    let answer = fill(TEMPLATE, "UTC", "guest", "secret", Some(name));
    assert!(answer.contains("<Value>Windows 11 Pro N</Value>"));
    assert!(answer.contains("<Key>MH37W-N47XK-V7XM9-C7227-GCQG9</Key>"));
    assert_eq!(wim_xml(&mut &b"not a wim"[..]), None);
}

/// A WIM header that says its XML block is `size` bytes at `offset`, with `after` following the header.
fn wim_saying(size: u64, offset: u64, after: &[u8]) -> Vec<u8> {
    let mut file = vec![0; WIM_HEADER_SIZE];
    file[..8].copy_from_slice(WIM_MAGIC);
    file[WIM_XML_ENTRY..WIM_XML_ENTRY + 8].copy_from_slice(&size.to_le_bytes());
    file[WIM_XML_ENTRY + 8..WIM_XML_ENTRY + 16].copy_from_slice(&offset.to_le_bytes());
    file.extend_from_slice(after);
    file
}

#[test]
fn a_wim_whose_header_lies_about_its_image_list_is_refused_and_nothing_large_is_read() {
    use std::io::Cursor;
    let header = WIM_HEADER_SIZE as u64;
    let text: Vec<u8> = "<WIM></WIM>".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let good = wim_saying(text.len() as u64, header, &text);
    assert_eq!(seek_wim_xml(&mut Cursor::new(&good)).as_deref(), Some("<WIM></WIM>"));
    let lies = [
        ("a block past the end", text.len() as u64, header + 2),
        ("a block that starts past the end", text.len() as u64, 1 << 40),
        ("an offset and size that wrap around", 16, u64::MAX - 7),
        ("a block inside the header", text.len() as u64, 0x48),
        ("no block", 0, header),
        ("half a UTF-16 unit", text.len() as u64 - 1, header),
        ("more than a list ever is", MOST_WIM_XML + 2, header),
        ("the most a size can say", (1 << 56) - 2, header),
    ];
    for (what, size, offset) in lies {
        let file = wim_saying(size, offset, &text);
        assert_eq!(seek_wim_xml(&mut Cursor::new(&file)), None, "{what}");
        // Read as a stream it ends too, with whatever the stream held and never more than the cap.
        assert!(wim_xml(&mut file.as_slice()).is_none_or(|read| read.len() <= text.len()), "{what}");
    }
    // A header cut short, and one that is not a WIM's.
    assert_eq!(seek_wim_xml(&mut Cursor::new(&good[..WIM_HEADER_SIZE - 1])), None);
    let mut other = good.clone();
    other[0] = b'X';
    assert_eq!(seek_wim_xml(&mut Cursor::new(&other)), None);
    // A stream that ends before the block it promises ends too, and is not waited for.
    assert_eq!(wim_xml(&mut wim_saying(16, u64::MAX, &[]).as_slice()), None);
}

#[test]
fn an_image_list_that_is_cut_short_or_malformed_names_no_image_and_ends() {
    for xml in [
        "<IMAGE INDEX=\"1\"><NAME>Windows 11 Pro</NAME><ARCH>12</ARCH><BUILD>26100</BUILD>",
        "<IMAGE INDEX=\"1\"><NAME>Windows 11 Pro<ARCH>12</ARCH><BUILD>26100</BUILD></IMAGE>",
        "<IMAGE INDEX=\"1\"><NAME>x</NAME><ARCH>12</ARCH><BUILD>99999999999999999999</BUILD></IMAGE>",
        "<IMAGE INDEX=\"1\"><NAME>x</NAME><ARCH>12</ARCH><BUILD>-1</BUILD></IMAGE>",
        "</IMAGE><IMAGE ",
        "<IMAGE <IMAGE <IMAGE ",
    ] {
        assert!(images_in(xml).is_empty(), "{xml}");
    }
    // What is not UTF-16 is read as text all the same, and an odd byte at the end is dropped.
    assert_eq!(utf16_text(&[0x00, 0xd8, 0x41]), "\u{fffd}");
    // Many images end in time linear to the text: 20,000 here, each read once.
    let many = "<IMAGE INDEX=\"1\"><NAME>n</NAME><ARCH>12</ARCH><BUILD>26100</BUILD></IMAGE>".repeat(20_000);
    assert_eq!(images_in(&many).len(), 20_000);
}

#[test]
fn the_zone_table_is_whole_and_holds_plain_names() {
    let table = table();
    assert_eq!(table.len(), 139);
    assert_eq!(table[0], ("Etc/UTC", "UTC"));
    assert_eq!(table[1], ("Europe/Bucharest", "GTB Standard Time"));
    assert_eq!(table[138], ("Pacific/Tongatapu", "Tonga Standard Time"));
    assert!(!plain_name("<TimeZone>"));
    assert_eq!(FALLBACK, "UTC");
}

#[test]
fn the_template_is_filled_with_the_zone_edition_key_and_account() {
    let filled = fill(TEMPLATE, "Tokyo Standard Time", "a'b", "p&w", None);
    assert!(filled.contains("<TimeZone>Tokyo Standard Time</TimeZone>"));
    assert!(filled.contains("<Value>Windows 11 Pro</Value>"));
    assert!(filled.contains("<Key>W269N-WFGWX-YVC9B-4J6C9-T83GX</Key>"));
    assert!(filled.contains("<Name>a&apos;b</Name>"));
    assert!(filled.contains("<Value>p&amp;w</Value>"));
    assert!(!filled.contains(USER_MARK) && !filled.contains(PASSWORD_MARK));
    let other = fill("@PRODUCT_KEY@|@EDITION@", "UTC", "u", "p", Some("Windows 11 Home"));
    assert_eq!(other, "|Windows 11 Home", "an edition with no key gets none");
}

#[test]
fn the_lean_step_goes_last_in_the_specialize_pass_or_nowhere() {
    let lean = with_specialize_step(TEMPLATE).unwrap();
    assert_eq!(lean.replace(SPECIALIZE_COMMAND, ""), TEMPLATE);
    assert_eq!(lean.matches("<Order>5</Order>").count(), 1);
    assert_eq!(with_specialize_step("<unattend/>"), Err(NO_PLACE));
}

#[test]
fn every_mark_in_the_ubuntu_template_is_filled() {
    let filled =
        fill_template("@USER@ @PASSWORD_HASH@ @SSH_KEY@ @KERNEL_PACKAGE@ @SSH_KEY@", "u", "h", "k", "p");
    assert_eq!(filled, "u h k p k");
    let template = super::ubuntu::TEMPLATE;
    let filled = fill_template(template, "desk", "h", "k", "p");
    assert!(!filled.contains("@USER@") && template.contains("@KERNEL_PACKAGE@"));
    assert!(META_DATA.starts_with("instance-id:"));
}

#[test]
fn fill_with_language_sets_disc_ui_language_or_omits_winpe_ui_when_unknown() {
    let en_us = fill_with_language(TEMPLATE, "UTC", "gpupv", "pw", None, Some("en-US"));
    assert_eq!(en_us, fill(TEMPLATE, "UTC", "gpupv", "pw", None));

    let en_gb = fill_with_language(TEMPLATE, "UTC", "gpupv", "pw", None, Some("en-GB"));
    assert!(en_gb.contains("<SetupUILanguage><UILanguage>en-GB</UILanguage></SetupUILanguage>"));
    assert!(en_gb.contains("<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-GB</UILanguage><UserLocale>en-US</UserLocale>"));
    assert!(en_gb.contains("<InputLocale>en-GB</InputLocale><SystemLocale>en-GB</SystemLocale><UILanguage>en-GB</UILanguage><UserLocale>en-GB</UserLocale>"));

    let unknown = fill_with_language(TEMPLATE, "UTC", "gpupv", "pw", None, None);
    assert!(!unknown.contains("<SetupUILanguage>"));
    assert!(unknown.contains(
        "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UserLocale>en-US</UserLocale>"
    ));
    assert!(unknown.contains("<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>"));
}
