use super::*;

const SIZE: Size = Size { width: 2560, height: 1440, hz: 120 };
const QEMU_VGA: &str = r"PCI\VEN_1234&DEV_1111&SUBSYS_11001AF4&REV_02";

struct Fake {
    device: Device,
    /// How often the displays are listed before ours is among them.
    away: u32,
    displays: Vec<Display>,
    listed: u32,
    did: Vec<String>,
}

impl Fake {
    fn new(displays: Vec<Display>) -> Self {
        Fake { device: Device::Up, away: 0, displays, listed: 0, did: Vec::new() }
    }

    /// What it said, and what it did to Windows.
    fn take_over(&mut self) -> (Vec<String>, Vec<String>) {
        let mut said = Vec::new();
        take_over(self, SIZE, |line| said.push(line));
        (said, std::mem::take(&mut self.did))
    }
}

impl Displays for Fake {
    fn device(&mut self) -> Device {
        self.device
    }

    fn list(&mut self) -> Vec<Display> {
        self.listed += 1;
        let ours = self.listed > self.away;
        self.displays.iter().filter(|display| ours || !display.ours).cloned().collect()
    }

    fn pause(&mut self, time: Duration) {
        assert_eq!(time, Duration::from_secs(1));
    }

    fn make_primary(&mut self, name: &str, size: Size) -> i32 {
        self.did.push(format!("primary {name} {}x{} {}", size.width, size.height, size.hz));
        0
    }

    fn turn_off(&mut self, name: &str) -> i32 {
        self.did.push(format!("off {name}"));
        -1
    }

    fn apply(&mut self) -> i32 {
        self.did.push("apply".into());
        1
    }
}

fn ours(on: bool, primary: bool) -> Display {
    Display { name: "D2".into(), adapter: r"Root\GuesthouseDisplay".into(), ours: true, on, primary }
}

fn other(name: &str, adapter: &str, on: bool) -> Display {
    Display { name: name.into(), adapter: adapter.into(), ours: false, on, primary: on }
}

#[test]
fn it_becomes_the_only_display_in_one_change() {
    let mut guest = Fake::new(vec![
        other("D1", QEMU_VGA, true),
        ours(false, false),
        other("D3", "", true),
        other("D4", "", false),
    ]);
    let (said, did) = guest.take_over();
    assert_eq!(did, ["primary D2 2560x1440 120", "off D1", "off D3", "apply"]);
    assert_eq!(said, ["making D2 primary: 0", "turning off D1: -1", "turning off D3: -1", "applying: 1"]);
}

/// Alone on the desktop but not yet its primary display is not done yet, nor is primary beside another.
#[test]
fn only_the_only_primary_display_is_left_as_it_is() {
    let (said, did) = Fake::new(vec![other("D1", QEMU_VGA, false), ours(true, true)]).take_over();
    assert_eq!(said, ["D2 is already the only display"]);
    assert!(did.is_empty());
    let (_, did) = Fake::new(vec![ours(true, false)]).take_over();
    assert_eq!(did, ["primary D2 2560x1440 120", "apply"]);
    let (_, did) = Fake::new(vec![ours(true, true), other("D1", QEMU_VGA, true)]).take_over();
    assert_eq!(did, ["primary D2 2560x1440 120", "off D1", "apply"]);
}

#[test]
fn a_display_on_a_real_gpu_stays() {
    for adapter in [r"PCI\VEN_10DE&DEV_2684&SUBSYS_1", r"pci\ven_1002&dev_744c", r"PCI\VEN_1234&DEV_11110"] {
        let mut guest = Fake::new(vec![other("D1", "", true), ours(true, true), other("D3", adapter, true)]);
        let (said, did) = guest.take_over();
        assert_eq!(said, [format!("D3 is on a real GPU ({adapter}), leaving things as they are")]);
        assert!(did.is_empty(), "{did:?}");
    }
    // One that is off shows nothing, as the card that is passed through to a VM.
    let (_, did) = Fake::new(vec![ours(true, false), other("D3", r"PCI\VEN_10DE", false)]).take_over();
    assert_eq!(did, ["primary D2 2560x1440 120", "apply"]);
}

#[test]
fn a_monitor_that_is_late_is_waited_for_half_a_minute() {
    let mut guest = Fake { away: 29, ..Fake::new(vec![other("D1", QEMU_VGA, true), ours(false, false)]) };
    assert_eq!(guest.take_over().1.len(), 3);
    let mut guest = Fake { away: 30, ..Fake::new(vec![other("D1", QEMU_VGA, true), ours(false, false)]) };
    let (said, did) = guest.take_over();
    assert_eq!(said, ["our display never came up, leaving things as they are"]);
    assert!(did.is_empty());
    assert_eq!(guest.listed, 30);
}

#[test]
fn a_device_that_cannot_have_its_monitor_is_not_waited_for() {
    for (device, what) in [(Device::None, "none"), (Device::Off, "off"), (Device::Problem(43), "problem 43")]
    {
        let mut guest = Fake { device, ..Fake::new(vec![ours(false, false)]) };
        let (said, did) = guest.take_over();
        assert_eq!(said, [format!("our display's device is {what}, leaving things as they are")]);
        assert!(did.is_empty());
        assert_eq!(guest.listed, 0);
    }
}

#[test]
fn a_size_is_up_to_three_numbers() {
    let parse = |words: &str| Size::parse(&words.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
    assert_eq!(parse("2560 1440 120"), Some(SIZE));
    assert_eq!(parse(""), Some(Size { width: 1920, height: 1080, hz: 60 }));
    assert_eq!(parse("1280 720"), Some(Size { width: 1280, height: 720, hz: 60 }));
    for wrong in ["wide 1080 60", "1920 -1080 60", "1920 1080 60 1"] {
        assert_eq!(parse(wrong), None, "{wrong}");
    }
}
