//! The local USB group and a plugin's share of it: what a monitor that doesn't answer keeps, and what
//! the user is told when they end.

use super::{App, Message, Scratch, TabId, UiAction, act, app_with, machines, plug, run_jobs};
use crate::actions::devices::DevicesMsg;
use crate::actions::devices::usb::{Member, UsbFacts};
use guesthouse_app_core::plugins::provider::Offer;
use guesthouse_app_core::usb::Ended;

/// The Devices tab of a machine with one USB device plugged in.
fn shown(scratch: &Scratch) -> App {
    let mut app = app_with(scratch, machines(scratch));
    let mut ctx = (*app.context).clone();
    ctx.usb_devices = scratch.path("usb");
    plug(&ctx.usb_devices, "1-1", (1, 1), "Sensor", "ff");
    app.context = std::sync::Arc::new(ctx);
    act(&mut app, UiAction::SelectTab(TabId::Hardware));
    app.update(Message::Tick);
    run_jobs(&mut app);
    app.toast = None;
    app
}

fn facts(app: &App) -> UsbFacts {
    app.areas.devices.usb.facts.clone().expect("a read")
}

fn read(app: &mut App, facts: UsbFacts) {
    app.update(Message::Devices(DevicesMsg::Usb(Box::new(facts))));
}

fn offer(active: Option<&str>, ended: Option<&str>) -> Offer {
    Offer {
        generation: "one".into(),
        profiles: Vec::new(),
        active: active.map(str::to_owned),
        busy: Vec::new(),
        ended: ended.map(str::to_owned),
    }
}

#[test]
fn a_monitor_that_does_not_answer_keeps_the_group_and_a_member_that_is_gone_clears_it_with_why() {
    let scratch = Scratch::new();
    let mut app = shown(&scratch);
    let device = facts(&app).devices[0].clone();
    app.areas.devices.usb.group.push(Member { device, function: None });
    let mut unanswered = facts(&app);
    unanswered.checked = false;
    read(&mut app, unanswered.clone());
    assert_eq!(app.areas.devices.usb.group.len(), 1);
    assert!(app.toast.is_none());
    unanswered.devices.clear();
    read(&mut app, unanswered);
    assert!(app.areas.devices.usb.group.is_empty());
    let toast = app.toast.as_ref().expect("the reason");
    assert!(toast.bad);
    assert_eq!(toast.text, format!("The local USB group was cleared. {}", Ended::Gone.reason()));
}

#[test]
fn a_share_the_plugin_host_ends_by_itself_says_why_and_one_the_user_stops_does_not() {
    let scratch = Scratch::new();
    let mut app = shown(&scratch);
    let with = |active, ended| {
        let mut facts = facts(&app);
        facts.providers.insert("sensor".into(), offer(active, ended));
        facts
    };
    let (sharing, stopped) = (with(Some("info"), None), with(None, None));
    let ended = with(None, Some(Ended::Gone.reason()));
    read(&mut app, sharing.clone());
    read(&mut app, stopped);
    assert!(app.toast.is_none());
    read(&mut app, sharing);
    read(&mut app, ended);
    let toast = app.toast.as_ref().expect("the reason");
    assert_eq!(toast.text, format!("Stopped sharing USB details with sensor. {}", Ended::Gone.reason()));
}
