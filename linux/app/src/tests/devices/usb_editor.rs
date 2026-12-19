//! The Read only editor across reads: a driver that binds keeps it open, and a replacement closes it.

use super::{
    App, DevicesAction, Message, Scratch, TabId, UiAction, act, app_with, devices, machines, plug, run_jobs,
};
use crate::actions::devices::DevicesMsg;
use guesthouse_app_core::usb::UsbFunction;

#[test]
fn the_editor_stays_open_when_a_driver_binds_and_closes_on_a_replacement() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let mut ctx = (*app.context).clone();
    ctx.usb_devices = scratch.path("usb");
    plug(&ctx.usb_devices, "1-1", (1, 1), "Board", "02");
    app.context = std::sync::Arc::new(ctx);
    act(&mut app, UiAction::SelectTab(TabId::Hardware));
    app.update(Message::Tick);
    run_jobs(&mut app);
    act(&mut app, devices(DevicesAction::UsbInfo("usb-1-1".into())));
    let read = |app: &mut App, change: &dyn Fn(&mut guesthouse_app_core::usb::UsbDevice)| {
        let mut facts = app.areas.devices.usb.facts.clone().expect("a read");
        change(&mut facts.devices[0]);
        app.update(Message::Devices(DevicesMsg::Usb(Box::new(facts))));
    };
    read(&mut app, &|device| device.functions = vec![UsbFunction::SerialPort]);
    let editing = app.areas.devices.usb.editing.as_ref().expect("still open");
    assert_eq!(editing.device.functions, [UsbFunction::SerialPort]);
    read(&mut app, &|device| device.instance = device.instance.map(|n| n + 1));
    assert!(app.areas.devices.usb.editing.is_none());
}
