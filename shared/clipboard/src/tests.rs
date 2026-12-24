// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
use std::io::Cursor;

impl Texts {
    fn arrived_on(&mut self, line: &str) -> Option<String> {
        self.arrived(line, true)
    }
}

#[test]
fn a_text_goes_once_and_only_to_a_guest_that_listens() {
    let mut texts = Texts::default();
    assert_eq!(texts.offered("one"), None, "nobody said hello yet");
    assert_eq!(texts.arrived_on(r#"{"hello":1}"#).as_deref(), Some("{\"text\":\"one\"}\n"));
    assert_eq!(texts.offered("one"), None, "both ends have it");
    assert_eq!(texts.offered("two\n\"quoted\"").as_deref(), Some("{\"text\":\"two\\n\\\"quoted\\\"\"}\n"));
    assert_eq!(texts.offered(""), None);
    assert_eq!(texts.offered(&"x".repeat(MOST_CLIPBOARD_TEXT + 1)), None);
    texts.hung_up();
    assert_eq!(texts.offered("three"), None);
    assert_eq!(texts.arrived_on(r#"{"hello":1}"#).as_deref(), Some("{\"text\":\"three\"}\n"));
    assert_eq!(texts.arrived_on(r#"{"hello":1}"#), None, "repeat hello on same connection is idempotent");
}

#[test]
fn what_the_guest_copied_is_taken_once_and_its_echo_of_ours_is_not() {
    let mut texts = Texts::default();
    assert_eq!(texts.arrived_on(r#"{"hello":1}"#), None, "nothing to give it yet");
    assert_eq!(texts.offered("ours").as_deref(), Some("{\"text\":\"ours\"}\n"));
    assert_eq!(texts.arrived_on(r#"{"text":"ours"}"#), None);
    assert_eq!(texts.waiting_for_host(), None, "the guest's helper saw what it had just set");
    assert_eq!(texts.arrived_on(r#"{"text":"theirs"}"#), None);
    assert_eq!(texts.take_for_host().as_deref(), Some("theirs"));
    assert_eq!(texts.offered("theirs"), None, "the host's clipboard now holds what the guest gave");
    for line in ["", "not json", r#"{"text":5}"#, r#"{"text":""}"#, r#"{"text":"a\u0000b"}"#, r#"["text"]"#] {
        assert_eq!(texts.arrived_on(line), None, "{line}");
        assert_eq!(texts.waiting_for_host(), None, "{line}");
    }
    assert_eq!(texts.arrived_on(r#"{"text":"theirs again"}"#), None);
    assert_eq!(texts.offered("ours again").as_deref(), Some("{\"text\":\"ours again\"}\n"));
    assert_eq!(texts.waiting_for_host(), None, "what the host copied since is newer");
}

#[test]
fn while_off_nothing_is_kept_but_a_hello_is_noted() {
    let mut texts = Texts::default();
    assert_eq!(texts.arrived(r#"{"hello":1}"#, false), None);
    assert_eq!(texts.arrived(r#"{"text":"quiet"}"#, false), None);
    assert_eq!(texts.waiting_for_host(), None);
    assert_eq!(texts.offered("ours").as_deref(), Some("{\"text\":\"ours\"}\n"), "it listens already");
    assert_eq!(texts.last_text(), Some("ours"));
}

#[test]
fn a_text_is_one_json_line_and_the_size_limits_are_the_documented_ones() {
    assert_eq!(text_line("a\"b"), "{\"text\":\"a\\\"b\"}\n");
    assert!(passes("x") && passes(&"x".repeat(MOST_CLIPBOARD_TEXT)));
    assert!(!passes("") && !passes(&"x".repeat(MOST_CLIPBOARD_TEXT + 1)));
}

#[test]
fn an_overlong_line_is_an_error_and_a_short_one_is_read_without_its_end() {
    let mut short = Cursor::new(b"{\"hello\":1}\nnext\n".to_vec());
    assert_eq!(read_line(&mut short).unwrap().as_deref(), Some("{\"hello\":1}"));
    assert_eq!(read_line(&mut short).unwrap().as_deref(), Some("next"));
    assert_eq!(read_line(&mut short).unwrap(), None);
    let mut long = Cursor::new(vec![b'a'; MOST_LINE + 1]);
    assert!(read_line(&mut long).is_err());
    let mut not_utf8 = Cursor::new(vec![0xff, b'\n']);
    assert!(read_line(&mut not_utf8).is_err());
}

#[test]
fn line_ends_follow_the_linux_host() {
    assert_eq!(to_linux_line_ends("a\r\nb\r\n"), "a\nb\n");
    assert_eq!(to_linux_line_ends("a\nb\rc"), "a\nb\rc", "only CR LF pairs change");
    assert_eq!(to_windows_line_ends("a\nb\n"), "a\r\nb\r\n");
    assert_eq!(
        to_windows_line_ends("a\r\nb"),
        "a\r\r\nb",
        "a CR LF already there gains a CR, as on the Linux host"
    );
    assert_eq!(to_linux_line_ends(&to_windows_line_ends("x\ny")), "x\ny");
}

mod version_2 {
    use crate::wire::{self, MOST_DATA, PNG, Word};
    use crate::{Arrival, FetchError, ImageRefused, Out, Session, Texts};
    use std::sync::Arc;

    const NEW_HELLO: &str = r#"{"hello":2,"kinds":["text","image/png"]}"#;

    fn png(fill: u8, len: usize) -> Arc<Vec<u8>> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(len.max(8), fill);
        Arc::new(bytes)
    }

    fn lines(arrival: Arrival) -> Vec<String> {
        match arrival {
            Arrival::Answer(outs) => outs
                .into_iter()
                .map(|out| match out {
                    Out::Line(line) => line,
                    Out::Data { header, body } => format!("{header}<{} bytes>", body.len()),
                })
                .collect(),
            other => panic!("not an answer: {other:?}"),
        }
    }

    fn header(id: u64, body: &[u8]) -> String {
        wire::data_line(id, PNG, body.len() as u64, &wire::sha256(body)).trim_end().to_string()
    }

    #[test]
    fn an_old_helper_is_sent_text_only_whatever_the_mac_holds() {
        let mut session = Session::default();
        assert_eq!(session.offered("t"), None);
        assert_eq!(
            lines(session.arrived(r#"{"hello":1}"#, true)),
            ["{\"text\":\"t\"}\n"],
            "as version 1 did"
        );
        assert!(!session.takes_images());
        assert_eq!(session.offered_image(1, png(1, 100)), Ok(None), "kept, not sent");
        assert_eq!(session.offered("u").as_deref(), Some("{\"text\":\"u\"}\n"));
        // An old helper reconnects while the Mac holds an image: nothing, as it would get no text.
        assert_eq!(session.offered_image(2, png(2, 100)), Ok(None));
        session.hung_up();
        assert!(lines(session.arrived(r#"{"hello":1}"#, true)).is_empty());
        // Words of version 2 from a helper that said 1 are not heard; a header ends the connection.
        assert!(lines(session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, true)).is_empty());
        assert_eq!(session.take_offer(), None);
        assert_eq!(session.arrived(&header(1, &png(1, 9)), true), Arrival::Broken);
    }

    #[test]
    fn an_old_mac_answers_a_new_hello_with_text_alone() {
        let mut texts = Texts::default();
        assert_eq!(texts.offered("t"), None);
        assert_eq!(texts.arrived(NEW_HELLO, true).as_deref(), Some("{\"text\":\"t\"}\n"));
    }

    #[test]
    fn new_windows_helper_on_existing_socket_renegotiates_without_replaying_drops() {
        let mut session = Session::default();
        let start = r#"{"hello":2,"kinds":["text","drop","drag"],"start":true}"#;
        assert_eq!(lines(session.arrived(start, true)), [wire::extended_hello()]);
        assert!(session.extended(7, wire::DROP, Arc::new(vec![1])).is_some());
        assert!(lines(session.arrived(&wire::extended_hello(), true)).is_empty());
        assert_eq!(lines(session.arrived(start, true)), [wire::extended_hello()]);
        assert!(matches!(session.delivery(7), Some(Err(_))));
        assert!(session.supports(wire::DRAG));
    }

    #[test]
    fn a_new_helper_gets_the_hello_then_text_or_the_image() {
        let mut session = Session::default();
        session.offered("t");
        assert_eq!(
            lines(session.arrived(NEW_HELLO, true)),
            [wire::hello_line(), "{\"text\":\"t\"}\n".into()]
        );
        assert!(session.takes_images());
        assert_eq!(
            lines(session.arrived(NEW_HELLO, true)),
            Vec::<String>::new(),
            "a hello again is no new start"
        );
        let image = png(3, 1000);
        let Ok(Some(Out::Data { header: line, body })) = session.offered_image(7, image.clone()) else {
            panic!()
        };
        assert_eq!(line, format!("{}\n", header(7, &image)));
        assert_eq!(body, image);
        assert_eq!(session.offered_image(8, image.clone()), Ok(None), "both ends have it");
        assert_eq!(
            session.offered("t").as_deref(),
            Some("{\"text\":\"t\"}\n"),
            "after an image the same text goes again"
        );
        // A new helper needs a fresh action even for the same image.
        assert!(matches!(session.offered_image(9, png(4, 50)), Ok(Some(_))));
        session.hung_up();
        let answer = lines(session.arrived(NEW_HELLO, true));
        assert_eq!(answer, [wire::hello_line()]);
        assert!(matches!(session.delivery(9), Some(Err(_))));
        assert!(matches!(session.offered_image(10, png(4, 50)), Ok(Some(_))));
    }

    #[test]
    fn restart_expires_text_completed_fetches_and_pending_receipts() {
        let mut session = Session::default();
        let start = r#"{"hello":2,"kinds":["text","image/png","drop"],"start":true}"#;
        session.arrived(start, true);
        let epoch = session.epoch();
        assert!(session.offered("sample").is_some());
        assert_eq!(lines(session.arrived(start, true)), [wire::extended_hello()]);
        assert_ne!(session.epoch(), epoch);
        let offer = r#"{"offer":{"id":2,"kind":"image/png"}}"#;
        session.arrived(offer, true);
        let old = session.take_offer().unwrap();
        session.want(2).unwrap();
        let bytes = png(3, 32);
        session.arrived(&header(2, &bytes), true);
        session.body_read(2, Ok(bytes.to_vec()), true);
        session.extended(13, wire::DROP, Arc::new(vec![1])).unwrap();
        session.arrived(start, true);
        session.arrived(offer, true);
        assert_ne!(old, session.take_offer().unwrap());
        assert_eq!(session.take_fetched(2), Some(Err(FetchError::Ended)));
        session.arrived(r#"{"took":13}"#, true);
        assert!(matches!(session.delivery(13), Some(Err(_))));
        session.arrived(r#"{"took":14}"#, true);
        assert_eq!(session.delivery(14), None);
    }

    #[test]
    fn images_the_mac_cannot_send_are_refused_before_anything_moves() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        assert_eq!(session.offered("kept"), Some("{\"text\":\"kept\"}\n".into()));
        let mut big = png(0, 0).to_vec();
        big.resize(MOST_DATA as usize + 1, 0);
        assert_eq!(session.offered_image(1, Arc::new(big)), Err(ImageRefused::TooLarge));
        assert_eq!(session.offered_image(2, Arc::new(b"GIF89a".to_vec())), Err(ImageRefused::NotPng));
        assert_eq!(session.texts().last_text(), Some("kept"), "the clipboard keeps its text");
        assert_eq!(session.offered("kept"), None);
        let mut largest = png(0, 0).to_vec();
        largest.resize(MOST_DATA as usize, 0);
        assert!(matches!(session.offered_image(3, Arc::new(largest)), Ok(Some(_))), "the cap itself passes");
    }

    #[test]
    fn a_guest_image_is_offered_then_fetched_and_checked() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        assert_eq!(session.want(5), Err(FetchError::NoOffer), "nothing offered");
        lines(session.arrived(r#"{"offer":{"id":5,"kind":"image/png"}}"#, true));
        assert_eq!(session.take_offer().map(|offer| offer.id), Some(5));
        assert_eq!(session.take_offer(), None, "told once");
        assert_eq!(session.want(4), Err(FetchError::NoOffer), "only the current offer");
        assert_eq!(session.want(5), Ok(Out::Line("{\"want\":{\"id\":5,\"kind\":\"image/png\"}}\n".into())));
        let image = png(6, 300);
        assert_eq!(session.arrived(&header(5, &image), true), Arrival::Body { id: 5, bytes: 300 });
        session.body_read(5, Ok(image.to_vec()), true);
        assert_eq!(session.take_fetched(5), Some(Ok(image.clone())));
        // The Mac's clipboard holds it now: it does not go back (the loop guard).
        assert_eq!(session.offered_image(1, image), Ok(None));
    }

    #[test]
    fn a_wrong_checksum_or_a_body_that_is_no_png_fails_the_fetch_and_keeps_the_port() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, true);
        session.want(1).unwrap();
        let image = png(1, 64);
        assert!(matches!(session.arrived(&header(1, &image), true), Arrival::Body { .. }));
        let mut changed = image.to_vec();
        changed[40] ^= 1;
        session.body_read(1, Ok(changed), true);
        assert_eq!(session.take_fetched(1), Some(Err(FetchError::BadSum)));
        session.want(1).unwrap();
        let gif = b"GIF89a....".to_vec();
        let line = wire::data_line(1, PNG, gif.len() as u64, &wire::sha256(&gif));
        assert!(matches!(session.arrived(line.trim_end(), true), Arrival::Body { .. }));
        session.body_read(1, Ok(gif), true);
        assert_eq!(session.take_fetched(1), Some(Err(FetchError::NotPng)));
        assert!(session.takes_images(), "still on the same connection");
        assert_eq!(session.offered("x").as_deref(), Some("{\"text\":\"x\"}\n"));
    }

    #[test]
    fn headers_not_asked_for_too_large_or_broken_end_the_connection() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        let image = png(1, 64);
        assert_eq!(session.arrived(&header(1, &image), true), Arrival::Broken, "not asked for");
        session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, true);
        session.want(1).unwrap();
        let too_large = format!(
            r#"{{"data":{{"id":1,"kind":"image/png","bytes":{},"sha256":"{}"}}}}"#,
            MOST_DATA + 1,
            "0".repeat(64)
        );
        assert_eq!(session.arrived(&too_large, true), Arrival::Broken);
        for broken in [
            r#"{"data":{"id":1,"kind":"image/png","bytes":5}}"#,
            r#"{"data":{"id":1,"kind":"image/png","bytes":5,"sha256":"zz"}}"#,
            r#"{"data":{"id":1,"kind":"image/gif","bytes":5,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}"#,
        ] {
            assert_eq!(session.arrived(broken, true), Arrival::Broken, "{broken}");
        }
        // A header with no length is no header: ignored like any line without meaning.
        assert_eq!(lines(session.arrived(r#"{"data":{"id":1}}"#, true)), Vec::<String>::new());
    }

    #[test]
    fn rich_text_has_its_own_budget_and_late_replies_keep_the_requested_kind() {
        let mut session = Session::default();
        session.arrived(&wire::extended_hello(), true);
        session.arrived(r#"{"offer":{"id":8,"kind":"text/rtf+plain"}}"#, true);
        session.want(8).unwrap();
        let limit = (5 << 20) + 1;
        let line = |size| wire::data_line(8, wire::RICH, size, &[0; 32]);
        assert_eq!(session.arrived(&line(limit + 1), true), Arrival::Broken);
        session.gave_up(8);
        assert_eq!(session.want(8), Err(FetchError::NoOffer));
        assert_eq!(session.arrived(&header(8, &png(4, 20)), true), Arrival::Broken);
        assert_eq!(session.arrived(&line(limit), true), Arrival::Body { id: 8, bytes: limit });
    }

    #[test]
    fn body_length_must_agree_with_the_header_as_well_as_its_digest() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        session.arrived(r#"{"offer":{"id":4,"kind":"image/png"}}"#, true);
        session.want(4).unwrap();
        let image = png(3, 32);
        let line = wire::data_line(4, PNG, 33, &wire::sha256(&image));
        assert_eq!(session.arrived(&line, true), Arrival::Body { id: 4, bytes: 33 });
        session.body_read(4, Ok(image.to_vec()), true);
        assert_eq!(session.take_fetched(4), Some(Err(FetchError::Ended)));
    }

    #[test]
    fn a_body_cut_off_or_a_connection_that_ends_fails_the_fetch() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, true);
        session.want(1).unwrap();
        session.arrived(&header(1, &png(1, 64)), true);
        session.body_read(1, Err(FetchError::Ended), true);
        assert_eq!(session.take_fetched(1), Some(Err(FetchError::Ended)));
        session.want(1).unwrap();
        session.hung_up();
        assert_eq!(session.take_fetched(1), Some(Err(FetchError::Ended)));
        assert_eq!(session.want(1), Err(FetchError::NoOffer), "the offer went with the connection");
    }

    #[test]
    fn the_guest_refuses_and_the_mac_gives_up() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        session.arrived(r#"{"offer":{"id":2,"kind":"image/png"}}"#, true);
        session.want(2).unwrap();
        session.arrived(r#"{"refuse":{"id":2,"why":"too large"}}"#, true);
        assert_eq!(session.take_fetched(2), Some(Err(FetchError::Refused("too large".into()))));
        // A late answer after the Mac gave up is read past and not taken; a second one is not asked for.
        session.want(2).unwrap();
        session.gave_up(2);
        let late = png(1, 9);
        assert_eq!(session.arrived(&header(2, &late), true), Arrival::Body { id: 2, bytes: 9 });
        session.body_read(2, Ok(late.to_vec()), true);
        assert_eq!(session.take_fetched(2), None);
        assert!(
            matches!(session.offered_image(9, late.clone()), Ok(Some(_))),
            "not on the Mac's clipboard, so not shared"
        );
        assert_eq!(session.arrived(&header(2, &late), true), Arrival::Broken);
        // What the guest says of the Mac's image.
        session.hung_up();
        session.arrived(NEW_HELLO, true);
        session.offered_image(3, png(3, 30)).unwrap();
        assert_eq!(session.delivery(3), None);
        session.arrived(r#"{"took":3}"#, true);
        assert_eq!(session.delivery(3), Some(Ok(())));
        session.offered_image(4, png(4, 30)).unwrap();
        session.arrived(r#"{"refuse":{"id":4,"why":"checksum"}}"#, true);
        assert_eq!(session.delivery(4), Some(Err("checksum".into())));
        assert!(
            matches!(session.offered_image(5, png(4, 30)), Ok(Some(_))),
            "refused, so not shared: it may go again"
        );
    }

    #[test]
    fn newer_copies_replace_older_ones_of_the_other_kind() {
        let mut session = Session::default();
        session.arrived(NEW_HELLO, true);
        session.arrived(r#"{"text":"guest text"}"#, true);
        session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, true);
        assert_eq!(session.take_text(), None, "the image is newer");
        assert!(session.take_offer().is_some());
        session.arrived(r#"{"text":"newer"}"#, true);
        assert_eq!(session.take_text().as_deref(), Some("newer"));
        assert_eq!(session.want(1), Err(FetchError::NoOffer), "the text is newer than the image");
        session.arrived(r#"{"offer":{"id":2,"kind":"image/png"}}"#, true);
        assert_eq!(session.offered("mac").as_deref(), Some("{\"text\":\"mac\"}\n"));
        assert_eq!(session.take_offer(), None, "the Mac copied since");
        session.arrived(r#"{"offer":{"id":3,"kind":"image/png"}}"#, true);
        session.arrived(r#"{"gone":3}"#, true);
        assert_eq!(session.take_offer(), None);
    }

    #[test]
    fn while_off_no_offer_is_kept_and_no_image_comes() {
        let mut session = Session::default();
        assert_eq!(
            lines(session.arrived(NEW_HELLO, false)),
            [wire::hello_line()],
            "a hello says nothing of the clipboard"
        );
        session.arrived(r#"{"offer":{"id":1,"kind":"image/png"}}"#, false);
        assert_eq!(session.take_offer(), None);
        session.arrived(r#"{"offer":{"id":2,"kind":"image/png"}}"#, true);
        session.want(2).unwrap();
        let image = png(2, 20);
        session.arrived(&header(2, &image), true);
        session.body_read(2, Ok(image.to_vec()), false);
        assert_eq!(session.take_fetched(2), Some(Err(FetchError::Off)));
    }

    #[test]
    fn words_are_read_as_the_table_says() {
        assert_eq!(
            wire::word(r#"{"hello":1}"#),
            Word::Hello { version: 1, kinds: vec!["text".into()], start: false }
        );
        assert_eq!(
            wire::word(r#"{"hello":"x"}"#),
            Word::Hello { version: 1, kinds: vec!["text".into()], start: false }
        );
        assert_eq!(wire::word(r#"{"took":4}"#), Word::Took(4));
        assert_eq!(wire::word(r#"{"gone":4}"#), Word::Gone(4));
        assert_eq!(wire::word("[1]"), Word::Other);
        assert_eq!(wire::word("\u{0}"), Word::Other);
        let sum = wire::sha256(b"abc");
        assert_eq!(wire::hex(&sum), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            wire::word(&wire::data_line(1, PNG, 3, &sum)),
            Word::Data { id: 1, kind: PNG.into(), bytes: 3, sha256: sum }
        );
        assert!(wire::hello_line().starts_with("{\"hello\":2,\"kinds\":[\"text\",\"image/png\"]}"));
    }
}

#[test]
fn a_guest_that_says_when_a_text_is_there_is_like_any_other_to_a_host_that_does_not_ask() {
    let hello = r#"{"hello":1,"kinds":["text","took"]}"#;
    let mut texts = Texts::default();
    assert_eq!(texts.offered("for the guest"), None);
    assert_eq!(texts.arrived(hello, true), Some(text_line("for the guest")));
    let mut session = Session::default();
    assert_eq!(session.arrived(hello, true), Arrival::Answer(vec![]));
    for answer in [r#"{"took":1}"#, r#"{"refuse":{"id":1,"why":"it can't"}}"#] {
        assert_eq!(texts.arrived(answer, true), None);
        assert_eq!(session.arrived(answer, true), Arrival::Answer(vec![]));
    }
    assert_eq!(texts.last_text(), Some("for the guest"));
    assert_eq!(numbered_text_line("a\nb", 7), "{\"id\":7,\"text\":\"a\\nb\"}\n");
}

#[test]
fn files_need_both_capabilities_and_consent_and_do_not_replay() {
    use std::sync::Arc;
    let mut session = Session::default();
    let data = Arc::new(vec![2, 0, 0, 0, b'x', b'y']);
    for hello in [r#"{"hello":1}"#, r#"{"hello":2,"kinds":["image/png"]}"#] {
        session.arrived(hello, true);
        assert!(session.extended(3, wire::FILES, data.clone()).is_none());
        session.arrived(r#"{"offer":{"id":7,"kind":"files"}}"#, true);
        assert!(session.take_offer().is_none());
        session.hung_up();
    }
    let hello = wire::extended_hello();
    let reply = Arrival::Answer(vec![Out::Line(hello.clone())]);
    assert_eq!(session.arrived(&hello, true), reply);
    session.arrived(r#"{"offer":{"id":7,"kind":"files"}}"#, false);
    assert!(session.take_offer().is_none());
    session.arrived(r#"{"offer":{"id":7,"kind":"files"}}"#, true);
    assert_eq!(session.take_offer().unwrap().kind, wire::FILES);
    assert_eq!(session.want(7), Ok(Out::Line(wire::want_line(7, wire::FILES))));
    let header = wire::data_line(7, wire::FILES, 6, &wire::sha256(&data));
    assert_eq!(session.arrived(&header, true), Arrival::Body { id: 7, bytes: 6 });
    session.body_read(7, Ok(vec![0; 6]), true);
    assert_eq!(session.take_fetched(7), Some(Err(FetchError::BadSum)));
    assert!(session.extended(9, wire::DROP, data).is_some());
    session.arrived(r#"{"refuse":{"id":9,"why":"disk"}}"#, true);
    assert_eq!(session.delivery(9), Some(Err("disk".into())));
    session.hung_up();
    assert_eq!(session.arrived(&hello, true), reply);
}

#[test]
fn copying_files_and_dropping_them_are_independent_capabilities() {
    for (enabled, disabled) in [(wire::FILES, wire::DROP), (wire::DROP, wire::FILES)] {
        let mut session = Session::default();
        let hello = serde_json::json!({"hello":2, "kinds":["text", enabled]}).to_string();
        session.arrived(&hello, true);
        let body = std::sync::Arc::new(vec![1, 0, 0, 0, b'x', 0, 0, 0, 0]);
        assert!(!session.supports(disabled));
        assert!(session.extended(1, disabled, body.clone()).is_none());
        assert!(session.supports(enabled));
        assert!(session.extended(2, enabled, body).is_some());
    }
}

#[test]
fn interleaved_extended_and_image_deliveries_do_not_clobber_each_other() {
    use std::sync::Arc;
    let mut session = Session::default();
    let hello = wire::extended_hello();
    session.arrived(&hello, true);

    let drop_body = Arc::new(vec![1, 0, 0, 0, b'a', 0, 0, 0, 0]);
    let rich_body = Arc::new(b"hi\0{\\rtf1 hi}".to_vec());
    let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    png_bytes.resize(32, 5);
    let png = Arc::new(png_bytes);

    assert!(session.extended(100, wire::DROP, drop_body.clone()).is_some());
    assert!(session.extended(101, wire::RICH, rich_body.clone()).is_some());
    assert!(matches!(session.offered_image(102, png.clone()), Ok(Some(_))));

    // Acknowledgements arrive interleaved and out of order.
    session.arrived(r#"{"took":101}"#, true);
    session.arrived(r#"{"took":102}"#, true);
    session.arrived(r#"{"refuse":{"id":100,"why":"target changed"}}"#, true);

    assert_eq!(session.delivery(100), Some(Err("target changed".into())));
    assert_eq!(session.delivery(101), Some(Ok(())));
    assert_eq!(session.delivery(102), Some(Ok(())));

    // Offering a new image afterwards must not erase earlier delivery results.
    let mut png2 = b"\x89PNG\r\n\x1a\n".to_vec();
    png2.resize(32, 9);
    assert!(matches!(session.offered_image(103, Arc::new(png2)), Ok(Some(_))));
    assert_eq!(session.delivery(100), Some(Err("target changed".into())));
    assert_eq!(session.delivery(101), Some(Ok(())));

    // Disconnect fails all concurrently pending extended transfers.
    assert!(session.extended(200, wire::DROP, drop_body).is_some());
    assert!(session.extended(201, wire::RICH, rich_body.clone()).is_some());
    session.hung_up();
    assert!(matches!(session.delivery(200), Some(Err(_))));
    assert!(matches!(session.delivery(201), Some(Err(_))));

    // Bounded history evicts the oldest entries once the cap is exceeded.
    session.arrived(&hello, true);
    for id in 300..350 {
        assert!(session.extended(id, wire::RICH, rich_body.clone()).is_some());
        session.arrived(&format!("{{\"took\":{id}}}"), true);
    }
    assert_eq!(session.delivery(300), None);
    assert_eq!(session.delivery(349), Some(Ok(())));
}

#[test]
fn mac_offers_are_negotiated_single_use_and_bound_to_kind_and_session() {
    use crate::{Out, Session, wire};
    let mut s = Session::default();
    s.arrived(r#"{"hello":2,"kinds":["text","image/png"]}"#, true);
    assert_eq!(s.announce(1, vec!["text"]), None);
    s.hung_up();
    s.arrived(&wire::extended_hello(), true);
    assert_eq!(s.announce(1, vec![wire::DRAG]), None);
    assert!(matches!(s.announce(1, vec!["text"]), Some(Out::Line(_))));
    assert!(s.announce(2, vec!["text", wire::RICH]).is_some());
    for (id, kind) in [(1, "text"), (2, wire::FILES)] {
        s.arrived(&wire::want_line(id, kind), true);
        assert!(s.take_request(2).is_none());
    }
    s.arrived(&wire::want_line(2, "text"), true);
    s.arrived(&wire::want_line(2, wire::RICH), true);
    assert_eq!(s.take_request(2), Some("text"));
    s.arrived(&wire::want_line(2, "text"), true);
    assert_eq!(s.take_request(2), None);
    s.announce(3, vec!["text"]);
    s.arrived(&wire::want_line(3, "text"), true);
    s.hung_up();
    assert_eq!(s.take_request(3), None);
}

#[test]
fn long_lines_accept_only_bounded_text_without_building_a_control_tree() {
    use wire::Word;
    let large = "x".repeat(4096);
    let control = format!(r#"{{"hello":2,"kinds":["{large}"]}}"#);
    assert_eq!(wire::word(&control), Word::Other);
    assert_eq!(wire::word(&format!(r#"["{large}"]"#)), Word::Other);
    let mut s = Session::default();
    s.arrived(&control, true);
    assert_eq!(s.version(), 0);
    let escaped = "\u{1}".repeat(MOST_CLIPBOARD_TEXT);
    let line = text_line(&escaped);
    assert!(line.len() <= MOST_LINE);
    s.arrived(&line, true);
    assert_eq!(s.take_text(), Some(escaped));
    assert_eq!(wire::word(&text_line(&"a".repeat(MOST_CLIPBOARD_TEXT + 1))), Word::Other);
    assert_eq!(wire::word(&format!(r#"{{"text":"{large}","reply":7}}"#)), Word::Text(large));
}

#[test]
fn drop_reservation_tracks_settled_folder_refusal_cancel_and_disconnect() {
    use crate::{Out, Session, wire};
    let mut s = Session::default();
    assert_eq!(s.reserve_drop(1), None);
    s.arrived(&wire::extended_hello(), true);
    assert_eq!(s.reserve_drop(10), Some(Out::Line(wire::drop_line(10))));
    s.arrived(r#"{"drop":{"id":10,"folder":"C:\\Users\\test\\TabA"}}"#, true);
    assert_eq!(s.drop_settled(10), Some(Ok(r"C:\Users\test\TabA".into())));
    // Cancelling a settled drop frees the guest's reservation.
    assert_eq!(s.cancel_drop(10), Some(Out::Line(wire::cancel_drop_line(10))));
    assert_eq!(s.drop_settled(10), None);
    // An explicit refusal frees the reservation on the guest already, so cancel_drop emits nothing.
    assert!(s.reserve_drop(11).is_some());
    s.arrived(r#"{"refuse":{"id":11,"why":"Expected a local Explorer folder"}}"#, true);
    assert_eq!(s.drop_settled(11), Some(Err("Expected a local Explorer folder".into())));
    assert_eq!(s.cancel_drop(11), None);
    // Cancelling an unanswered reservation still sends a cancel line.
    assert!(s.reserve_drop(12).is_some());
    assert_eq!(s.cancel_drop(12), Some(Out::Line(wire::cancel_drop_line(12))));
    // Disconnect fails pending reservations cleanly.
    assert!(s.reserve_drop(13).is_some());
    s.hung_up();
    assert_eq!(s.drop_settled(13), Some(Err("Guest clipboard disconnected".into())));
}
