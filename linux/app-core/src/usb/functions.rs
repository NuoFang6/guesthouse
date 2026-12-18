//! Read cached kernel metadata only. A function is a description, never permission
//! to open a node or proof that it can be shared with a guest.
use super::{sorted_names, sysfs_text};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbFunction {
    Camera,
    Gamepad,
    SerialPort,
    VideoInput,
    Microphone,
    AudioInput,
    Playback,
}

impl UsbFunction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Gamepad => "Gamepad",
            Self::SerialPort => "Serial port",
            Self::VideoInput => "Video input",
            Self::Microphone => "Microphone",
            Self::AudioInput => "Audio input",
            Self::Playback => "Playback",
        }
    }
}

#[derive(Default)]
pub(super) struct Ports {
    video: bool,
    serial_ports: usize,
    gamepads: usize,
    capture: bool,
    playback: bool,
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The kernel prints 64-bit bitmap words from most to least significant.
/// Require a joystick or gamepad key, absolute controls and a dedicated
/// event node. Never mistake a keyboard, mouse or raw HID interface for a pad.
fn gamepad(input: &Path) -> bool {
    let keys = sysfs_text(&input.join("capabilities/key"));
    let Ok(words) =
        keys.split_whitespace().rev().map(|s| u64::from_str_radix(s, 16)).collect::<Result<Vec<_>, _>>()
    else {
        return false;
    };
    words.get(4).is_some_and(|word| word >> 32 != 0)
        && words[..4].iter().all(|word| *word == 0)
        && sysfs_text(&input.join("capabilities/abs"))
            .split_whitespace()
            .any(|w| u64::from_str_radix(w, 16).is_ok_and(|mask| mask != 0))
        && sorted_names(input).iter().any(|name| numbered(name, "event"))
}

fn pads(folder: &Path) -> usize {
    sorted_names(folder).iter().filter(|name| numbered(name, "input") && gamepad(&folder.join(name))).count()
}

impl Ports {
    // Search only inside this USB interface. Never use the default source,
    // a sibling under the same hub or a global ALSA or video node number.
    pub(super) fn add(&mut self, interface: &Path, class: &str) {
        // Some kernel drivers expose input directly, others below a HID child.
        self.gamepads += pads(&interface.join("input"));
        for child in sorted_names(interface).iter().filter(|s| s.starts_with("0003:")) {
            self.gamepads += pads(&interface.join(child).join("input"));
        }
        if !matches!(class, "0e" | "01" | "02") {
            return;
        }
        let Ok(driver) = fs::read_link(interface.join("driver")) else { return };
        match (class, driver.file_name().and_then(|n| n.to_str())) {
            ("0e", Some("uvcvideo")) => {
                let videos = interface.join("video4linux");
                self.video |= sorted_names(&videos).iter().any(|node| {
                    numbered(node, "video") && sysfs_text(&videos.join(node).join("index")) == "0"
                });
            }
            ("02", Some("cdc_acm")) if sysfs_text(&interface.join("bInterfaceSubClass")) == "02" => {
                self.serial_ports += sorted_names(&interface.join("tty"))
                    .iter()
                    .filter(|node| numbered(node, "ttyACM"))
                    .count();
            }
            ("01", Some("snd-usb-audio")) => {
                let sound = interface.join("sound");
                for card in sorted_names(&sound).iter().filter(|n| numbered(n, "card")) {
                    let prefix = format!("pcmC{}D", &card[4..]);
                    for pcm in sorted_names(&sound.join(card)) {
                        self.capture |= pcm.strip_suffix('c').is_some_and(|n| numbered(n, &prefix));
                        self.playback |= pcm.strip_suffix('p').is_some_and(|n| numbered(n, &prefix));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn functions(self, device: &Path) -> Vec<UsbFunction> {
        let mut result = Vec::new();
        let inputs = (self.video || self.capture)
            .then(|| fs::read(device.join("descriptors")).ok())
            .flatten()
            .as_deref()
            .and_then(terminals)
            .unwrap_or_default();
        if self.video {
            result.push(if inputs.camera { UsbFunction::Camera } else { UsbFunction::VideoInput });
        }
        if self.gamepads == 1 {
            result.push(UsbFunction::Gamepad);
        }
        if self.capture {
            result.push(if inputs.microphone { UsbFunction::Microphone } else { UsbFunction::AudioInput });
        }
        if self.playback {
            result.push(UsbFunction::Playback);
        }
        // This identifies a port. Only a device-specific plugin could
        // interpret its protocol, and it would need separate permission.
        if self.serial_ports == 1 {
            result.push(UsbFunction::SerialPort);
        }
        result
    }
}

#[derive(Default)]
struct Inputs {
    camera: bool,
    microphone: bool,
}

// USB Audio and Video both use CS_INTERFACE / INPUT_TERMINAL. The interface
// determines how to interpret wTerminalType. Fall back to neutral input labels
// for unknown configurations, line inputs and mixed sources.
fn terminals(data: &[u8]) -> Option<Inputs> {
    if data.get(..2)? != [18, 1] || *data.get(17)? != 1 {
        return None;
    }
    let mut config = data.get(18..)?;
    if config.get(..2)? != [9, 2]
        || usize::from(u16::from_le_bytes([*config.get(2)?, *config.get(3)?])) != config.len()
    {
        return None;
    }
    let mut class = None;
    let mut inputs = Inputs::default();
    let (mut other_audio, mut other_video) = (false, false);
    while !config.is_empty() {
        let len = usize::from(config[0]);
        if len < 2 {
            return None;
        }
        let (item, rest) = config.split_at_checked(len)?;
        config = rest;
        match item[1] {
            4 => {
                if len < 9 {
                    return None;
                }
                class = (item[6] == 1).then_some(item[5]);
            }
            0x24 if matches!(class, Some(1 | 14)) && *item.get(2)? == 2 => {
                let kind = u16::from_le_bytes([*item.get(4)?, *item.get(5)?]);
                match class {
                    Some(1) if len < 12 => return None,
                    Some(1) => match kind {
                        0x0101 => {} // USB streaming input for playback.
                        0x0201..=0x0206 => inputs.microphone = true,
                        _ => other_audio = true,
                    },
                    Some(14) if len < 8 => return None,
                    Some(14) if kind == 0x0201 && len >= 15 => inputs.camera = true,
                    Some(14) => other_video = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    inputs.microphone &= !other_audio;
    inputs.camera &= !other_video;
    Some(inputs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, scratch_context};
    use crate::usb::{UsbDevice, usb_devices};
    use UsbFunction::*;
    use std::os::unix::fs::symlink;

    fn descriptors(kinds: &[(u8, u16)]) -> Vec<u8> {
        let mut bytes = vec![0; 18];
        bytes[0] = 18;
        bytes[1] = 1;
        bytes[17] = 1;
        bytes.extend([9, 2, 0, 0, 1, 1, 0, 0x80, 50]);
        for &(class, kind) in kinds {
            bytes.extend([9, 4, 0, 0, 0, class, 1, 0, 0]);
            let [lo, hi] = kind.to_le_bytes();
            let len = if class == 1 { 12 } else { 18 };
            bytes.extend([len, 0x24, 2, 1, lo, hi]);
            bytes.resize(bytes.len() + usize::from(len) - 6, 0);
        }
        let len = (bytes.len() - 18) as u16;
        bytes[20..22].copy_from_slice(&len.to_le_bytes());
        bytes
    }

    fn device(s: &Scratch, port: &str, ids: (&str, &str), inputs: &[(u8, u16)]) {
        for (key, val) in [
            ("idVendor", ids.0),
            ("idProduct", ids.1),
            ("bDeviceClass", "00"),
            ("busnum", "1"),
            ("devnum", port),
        ] {
            s.write(&format!("usb/1-{port}/{key}"), val);
        }
        s.write(&format!("usb/1-{port}/descriptors"), descriptors(inputs));
    }

    fn interface(s: &Scratch, port: &str, class: &str, driver: &str) {
        let root = format!("usb/1-{port}");
        s.write(&format!("{root}/bInterfaceClass"), class);
        s.write(&format!("{root}/bInterfaceSubClass"), "02");
        symlink(driver, s.path(&format!("{root}/driver"))).unwrap();
    }

    fn read(s: &Scratch) -> Vec<UsbDevice> {
        let mut ctx = scratch_context(s);
        ctx.usb_devices = s.path("usb");
        usb_devices(&ctx)
    }

    #[test]
    fn a_webcam_keeps_its_own_microphone_and_ignores_metadata_and_siblings() {
        let s = Scratch::new();
        for port in ["1", "2"] {
            device(&s, port, ("0001", "0002"), &[(14, 0x201), (1, 0x201)]);
            interface(&s, &format!("{port}:1.0"), "0e", "uvcvideo");
            s.write(&format!("usb/1-{port}:1.0/video4linux/video{port}/index"), "0");
        }
        s.write("usb/1-1:1.0/video4linux/video3/index", "1");
        interface(&s, "1:1.1", "01", "snd-usb-audio");
        s.write("usb/1-1:1.1/sound/card8/pcmC8D0c/dev", "1:2");
        let rows = read(&s);
        assert_eq!(rows[0].functions, [Camera, Microphone]);
        assert_eq!(rows[1].functions, [Camera]);
        fs::remove_dir_all(s.path("usb/1-1:1.0/video4linux/video1")).unwrap();
        assert_eq!(read(&s)[0].functions, [Microphone]);
        s.write("usb/1-1:1.0/video4linux/video17/index", "0");
        assert_eq!(read(&s)[0].functions, [Camera, Microphone]);
    }

    #[test]
    fn playback_is_independent_and_mixed_inputs_are_not_named_microphones() {
        let s = Scratch::new();
        device(&s, "1", ("0001", "0002"), &[(1, 0x101), (1, 0x201)]);
        interface(&s, "1:1.0", "01", "snd-usb-audio");
        s.write("usb/1-1:1.0/sound/card3/pcmC3D0p/dev", "1:3");
        assert_eq!(read(&s)[0].functions, [Playback]);
        s.write("usb/1-1:1.0/sound/card3/pcmC3D1c/dev", "1:4");
        assert_eq!(read(&s)[0].functions, [Microphone, Playback]);
        s.write("usb/1-1/descriptors", descriptors(&[(1, 0x201), (1, 0x603)]));
        assert_eq!(read(&s)[0].functions, [AudioInput, Playback]);
        s.write("usb/1-1/descriptors", []);
        assert_eq!(read(&s)[0].functions, [AudioInput, Playback]);
    }

    #[test]
    fn a_camera_needs_a_video_interface_and_a_camera_terminal() {
        let s = Scratch::new();
        device(&s, "1", ("abcd", "1234"), &[(14, 0x201)]);
        assert!(read(&s)[0].functions.is_empty());
        interface(&s, "1:1.0", "0e", "uvcvideo");
        s.write("usb/1-1:1.0/video4linux/video4/index", "0");
        assert_eq!(read(&s)[0].functions, [Camera]);
        s.write("usb/1-1/descriptors", descriptors(&[(14, 0x401)]));
        assert_eq!(read(&s)[0].functions, [VideoInput]);
    }

    #[test]
    fn serial_identification_uses_the_interface_alone() {
        let s = Scratch::new();
        device(&s, "1", ("0001", "0002"), &[]);
        interface(&s, "1:1.0", "02", "cdc_acm");
        assert!(read(&s)[0].functions.is_empty());
        s.write("usb/1-1:1.0/tty/ttyACM17/dev", "1:5");
        assert_eq!(read(&s)[0].functions, [SerialPort]);
        s.write("usb/1-1/idProduct", "1234");
        assert_eq!(read(&s)[0].functions, [SerialPort]);
        s.write("usb/1-1:1.0/tty/ttyACM18/dev", "1:6");
        assert!(read(&s)[0].functions.is_empty());
    }

    #[test]
    fn gamepads_need_dedicated_buttons_axes_and_one_event_source() {
        let s = Scratch::new();
        device(&s, "1", ("1234", "5678"), &[]);
        let base = "usb/1-1:1.0/0003:0001:0002.0001/input/input2";
        s.write(&format!("{base}/event7/dev"), "1:1");
        s.write(&format!("{base}/capabilities/abs"), "3003f");
        for keys in ["10000 0 0 0 0", "100000000 0 0 0 1", "bad-data", "0"] {
            s.write(&format!("{base}/capabilities/key"), keys);
            assert!(read(&s)[0].functions.is_empty());
        }
        s.write(&format!("{base}/capabilities/key"), "1000000000000 0 0 0 0");
        assert_eq!(read(&s)[0].functions, [Gamepad]);
        s.write("usb/1-1:1.1/input/input3/event8/dev", "1:2");
        s.write("usb/1-1:1.1/input/input3/capabilities/key", "100000000 0 0 0 0");
        s.write("usb/1-1:1.1/input/input3/capabilities/abs", "3");
        assert!(read(&s)[0].functions.is_empty());
    }

    #[test]
    fn truncated_or_inconsistent_descriptors_cannot_establish_a_microphone() {
        let mut data = descriptors(&[(1, 0x201)]);
        for i in 0..data.len() {
            assert!(terminals(&data[..i]).is_none());
        }
        data[27] = 0;
        assert!(terminals(&data).is_none());
        data[27] = 255;
        assert!(terminals(&data).is_none());
    }
}
