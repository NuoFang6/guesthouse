//! Read cached kernel metadata only. A function is a description, never permission
//! to open a node or proof that it can be shared with a guest.
use super::{sorted_names, sysfs_text};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbFunction {
    Camera,
    StereoCamera,
    DimencoStatus,
    VideoInput,
    Microphone,
    AudioInput,
    Playback,
}

impl UsbFunction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::StereoCamera => "Stereo camera",
            Self::DimencoStatus => "Serial status",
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
    status_ports: usize,
    capture: bool,
    playback: bool,
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

impl Ports {
    // Search only inside this USB interface. Never use the default source,
    // a sibling under the same hub or a global ALSA or video node number.
    pub(super) fn add(&mut self, interface: &Path, class: &str) {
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
                self.status_ports += sorted_names(&interface.join("tty"))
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

    pub(super) fn functions(self, device: &Path, ids: (&str, &str)) -> Vec<UsbFunction> {
        let mut result = Vec::new();
        let inputs = (self.video || self.capture)
            .then(|| fs::read(device.join("descriptors")).ok())
            .flatten()
            .as_deref()
            .and_then(terminals)
            .unwrap_or_default();
        if self.video {
            result.push(match (ids, inputs.camera) {
                (("04e8", "20d7"), true) => UsbFunction::StereoCamera,
                (_, true) => UsbFunction::Camera,
                _ => UsbFunction::VideoInput,
            });
        }
        if self.capture {
            result.push(if inputs.microphone { UsbFunction::Microphone } else { UsbFunction::AudioInput });
        }
        if self.playback {
            result.push(UsbFunction::Playback);
        }
        // Limit the status profile to the tested board with one bound ACM port.
        // This does not grant raw serial access to the guest.
        if ids == ("354b", "0116") && self.status_ports == 1 {
            result.push(UsbFunction::DimencoStatus);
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
    fn the_stereo_profile_needs_a_real_video_interface_and_camera_terminal() {
        let s = Scratch::new();
        device(&s, "1", ("04e8", "20d7"), &[(14, 0x201)]);
        assert!(read(&s)[0].functions.is_empty());
        interface(&s, "1:1.0", "0e", "uvcvideo");
        s.write("usb/1-1:1.0/video4linux/video4/index", "0");
        assert_eq!(read(&s)[0].functions, [StereoCamera]);
        s.write("usb/1-1/descriptors", descriptors(&[(14, 0x401)]));
        assert_eq!(read(&s)[0].functions, [VideoInput]);
    }

    #[test]
    fn status_needs_the_exact_board_and_one_acm_port() {
        let s = Scratch::new();
        device(&s, "1", ("354b", "0116"), &[]);
        interface(&s, "1:1.0", "02", "cdc_acm");
        assert!(read(&s)[0].functions.is_empty());
        s.write("usb/1-1:1.0/tty/ttyACM17/dev", "1:5");
        assert_eq!(read(&s)[0].functions, [DimencoStatus]);
        s.write("usb/1-1/idProduct", "0117");
        assert!(read(&s)[0].functions.is_empty());
        s.write("usb/1-1/idProduct", "0116");
        s.write("usb/1-1:1.0/tty/ttyACM18/dev", "1:6");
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
