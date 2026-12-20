//! The plugin link's messages are the bytes the golden has, both ways, and each is read back as it was
//! written. A packet too long, of another version or missing a field is refused, and a type this build
//! doesn't know is passed on for an answer.

mod common;

use guesthouse_plugins_core::SettingValue;
use guesthouse_plugins_core::link::*;
use std::collections::BTreeMap;

fn line(name: &str, packet: &[u8]) -> String {
    format!("{name} {}\n", std::str::from_utf8(packet).unwrap())
}

fn requests() -> Vec<Request> {
    vec![
        Request::Subscribe { kinds: vec!["start-finished".into(), "stopped".into()] },
        Request::WatchScreen,
        Request::GuestPort { name: "control".into() },
        Request::MoveVcpus { to: "vcache".into() },
        Request::MoveVcpus { to: "0-7,16-23".into() },
        Request::UsbList,
        Request::UsbAttach { device: "usb-2-9".into() },
        Request::UsbDetach { device: "usb-2-9".into() },
        Request::ShowScreen { fullscreen: true, output: Some("DP-1".into()) },
        Request::ShowScreen { fullscreen: false, output: None },
        Request::MemoryStatus,
    ]
}

fn settings() -> BTreeMap<String, SettingValue> {
    BTreeMap::from([
        ("pads".to_owned(), SettingValue::Text("auto".into())),
        ("poll_hz".to_owned(), SettingValue::Number(250)),
        ("rumble".to_owned(), SettingValue::Toggle(true)),
    ])
}

fn guesthouse_messages() -> Vec<(&'static str, Vec<u8>, GuesthouseMessage)> {
    let hello = Hello {
        plugin: "pad-bridge".into(),
        machine: Machine { id: "games".into(), name: "Games".into(), os: "windows".into() },
        granted: vec!["events".into(), "guest-port".into()],
        settings: settings(),
        key: None,
    };
    let devices = vec![UsbDevice {
        id: "usb-2-9".into(),
        vendor: "045e".into(),
        product: "028e".into(),
        name: "Controller".into(),
        attached: false,
    }];
    let host = HostMemory { total_bytes: 32 << 30, available_bytes: 12 << 30, boot_bytes: 8 << 30 };
    let guest = GuestMemory { total_bytes: 8126464 << 10, available_bytes: 3 << 30, age_ms: 1500 };
    let answers = [
        Answer::done(1),
        Answer { resources: 1, ..Answer::done(2) },
        Answer { port: Some(40123), ..Answer::done(3) },
        Answer { devices: Some(devices), ..Answer::done(5) },
        Answer::refused(4, "The plugin wasn't granted move-vcpus."),
        Answer { memory: Some(MemoryStatus { host: host.clone(), guest: None }), ..Answer::done(11) },
        Answer { memory: Some(MemoryStatus { host, guest: Some(guest) }), ..Answer::done(12) },
    ];
    let stopped = Event { kind: EventKind::Stopped, reason: Some("Windows shut down.".into()) };
    let started = Event { kind: EventKind::StartFinished, reason: None };
    let mut all = vec![("hello", hello.packet(), GuesthouseMessage::Hello(hello))];
    all.extend(
        answers.into_iter().map(|answer| ("answer", answer.packet(), GuesthouseMessage::Answer(answer))),
    );
    all.push(("event", started.packet(), GuesthouseMessage::Event(started)));
    all.push(("event", stopped.packet(), GuesthouseMessage::Event(stopped)));
    all.push(("settings", settings_packet(&settings()), GuesthouseMessage::Settings(settings())));
    all.push(("revoked", revoked_packet("watch-screen"), GuesthouseMessage::Revoked("watch-screen".into())));
    all
}

#[test]
fn what_a_plugin_sends_is_the_bytes_the_golden_has() {
    let mut made = line("hello", &plugin_hello_packet("pad-bridge"));
    made += &line("status", &status_packet(Level::Warn, "No pad is plugged in."));
    for (id, request) in requests().into_iter().enumerate() {
        let packet = request.packet(id as u64 + 1);
        made += &line(request.kind(), &packet);
        assert_eq!(parse_plugin_packet(&packet), Ok(PluginMessage::Request { id: id as u64 + 1, request }));
    }
    common::holds("from-plugin.txt", &made);
    assert_eq!(
        parse_plugin_packet(&plugin_hello_packet("pad-bridge")),
        Ok(PluginMessage::Hello { plugin: "pad-bridge".into() })
    );
}

#[test]
fn what_guesthouse_sends_is_the_bytes_the_golden_has() {
    let mut made = String::new();
    for (name, packet, message) in guesthouse_messages() {
        made += &line(name, &packet);
        assert_eq!(parse_guesthouse_packet(&packet), Ok(message), "{name}");
    }
    common::holds("from-guesthouse.txt", &made);
}

#[test]
fn each_request_needs_its_capability() {
    let needs: Vec<&str> = requests().iter().map(|request| request.capability().word()).collect();
    assert_eq!(
        needs,
        [
            "events",
            "watch-screen",
            "guest-port",
            "move-vcpus",
            "move-vcpus",
            "usb-devices",
            "usb-devices",
            "usb-devices",
            "show-screen",
            "show-screen",
            "memory-status"
        ]
    );
    assert!(EventKind::ALL.iter().all(|kind| EventKind::from_word(kind.word()) == Some(*kind)));
}

#[test]
fn a_packet_that_cannot_be_taken_is_refused_in_words() {
    let said = |packet: &[u8]| parse_plugin_packet(packet).unwrap_err().to_string();
    let long = vec![b' '; MOST_PACKET_BYTES + 1];
    assert_eq!(said(&long), "a packet of 65537 bytes, where 65536 is the most");
    assert!(said(b"{").starts_with("a packet that is not JSON"));
    assert_eq!(said(b"{\"id\":1}"), "a packet with no type");
    assert_eq!(
        said(b"{\"t\":\"hello\",\"v\":2,\"plugin\":\"echo\"}"),
        "version 2 of the plugin link, where 1 is spoken"
    );
    assert_eq!(
        said(b"{\"t\":\"guest-port\",\"name\":\"control\"}"),
        "a guest-port message that cannot be read: a request has an id, a whole number"
    );
    assert_eq!(
        said(b"{\"t\":\"move-vcpus\",\"id\":1,\"to\":\"some\"}"),
        "a move-vcpus message that cannot be read: to is vcache, other, all or a list of CPUs such as 0-7,16-23"
    );
    assert_eq!(
        said(b"{\"t\":\"usb-attach\",\"id\":1,\"device\":\"a\\u001bb\"}"),
        "a usb-attach message that cannot be read: device is 1 to 64 bytes of plain text"
    );
    assert!(
        said(b"{\"t\":\"status\",\"level\":\"fine\",\"text\":\"x\"}").starts_with("a status message that")
    );
    let refused = parse_guesthouse_packet(b"{\"t\":\"answer\",\"id\":1,\"ok\":false}").unwrap_err();
    assert_eq!(refused.to_string(), "an answer message that cannot be read: a refusal says why, in error");
}

#[test]
fn a_type_this_build_does_not_know_is_passed_on() {
    assert_eq!(
        parse_plugin_packet(b"{\"t\":\"read-minds\",\"id\":9,\"extra\":1}"),
        Ok(PluginMessage::UnknownRequest { id: 9, kind: "read-minds".into() })
    );
    assert_eq!(parse_plugin_packet(b"{\"t\":\"wave\"}"), Ok(PluginMessage::Other("wave".into())));
    assert_eq!(parse_guesthouse_packet(b"{\"t\":\"later\"}"), Ok(GuesthouseMessage::Other("later".into())));
    // A field this build doesn't name is let be, so a later plugin can add some.
    assert_eq!(
        parse_plugin_packet(b"{\"t\":\"watch-screen\",\"id\":2,\"hdr\":true}"),
        Ok(PluginMessage::Request { id: 2, request: Request::WatchScreen })
    );
}

#[test]
fn a_status_is_cut_to_its_longest() {
    let text = "a".repeat(STATUS_LONGEST + 50);
    let Ok(PluginMessage::Status { level, text }) = parse_plugin_packet(&status_packet(Level::Error, &text))
    else {
        panic!("not a status");
    };
    assert_eq!((level, text.chars().count()), (Level::Error, STATUS_LONGEST));
}

#[test]
fn deliveries_preserve_v1_bytes_and_bind_resources_to_one_answer() {
    let reply = Answer { resources: 1, ..Answer::done(7) };
    assert_eq!(reply.packet(), br#"{"fds":1,"id":7,"ok":true,"t":"answer"}"#);
    let (message, handles) = parse_delivery(&reply.packet(), vec!["test endpoint"]).unwrap();
    assert_eq!(message, GuesthouseMessage::Answer(reply.clone()));
    assert_eq!(handles, ["test endpoint"]);
    assert!(parse_delivery::<u8>(&reply.packet(), vec![]).is_err());
    assert!(parse_delivery(&reply.packet(), vec![1, 2]).is_err());
    let denied = Answer { resources: 1, ..Answer::refused(7, "unavailable") };
    assert!(parse_delivery(&denied.packet(), vec![1]).is_err());
    assert!(parse_delivery(&settings_packet(&settings()), vec![1]).is_err());
    assert!(parse_delivery::<u8>(&Answer::done(8).packet(), vec![]).is_ok());
}

#[test]
fn unknown_optional_fields_do_not_change_existing_request_semantics() {
    let extended = br#"{"t":"answer","id":45,"ok":true,"future":{"flag":true}}"#;
    let (message, _) = parse_delivery::<()>(extended, vec![]).unwrap();
    assert_eq!(message, GuesthouseMessage::Answer(Answer::done(45)));
}

#[test]
fn a_memory_answer_contains_only_readings() {
    let host = HostMemory { total_bytes: 16 << 30, available_bytes: 6 << 30, boot_bytes: 4 << 30 };
    for reply in [Answer::refused(3, "unavailable"), Answer { resources: 1, ..Answer::done(3) }] {
        let memory = Some(MemoryStatus { host: host.clone(), guest: None });
        assert!(parse_guesthouse_packet(&Answer { memory, ..reply }.packet()).is_err());
    }
    assert!(parse_plugin_packet(br#"{"t":"memory-status"}"#).is_err());
    assert!(parse_guesthouse_packet(br#"{"t":"answer","id":3,"ok":true,"memory":{"guest":null}}"#).is_err());
}
