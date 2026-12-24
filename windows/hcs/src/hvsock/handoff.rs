//! What the service hands a guest's viewer: which machine, and the guest's sockets the service
//! connected ([`super::HvStream::share_with`]), as the viewer may not connect to a VM itself. It
//! goes down the viewer's standard input as records, each a u32 length and a [`Handoff`]: the
//! first as the viewer starts, with whichever sockets were ready, then one for each socket that
//! comes later (a Linux guest's presenter starts late in its boot; a Windows guest's session
//! helper only once someone has signed in). The pipe closes when nothing more will come.
//!
//! A hand-over, little endian: "GHVH", a u16 version, the VM's runtime ID (16 bytes), the
//! machine's name (u16 length, UTF-8), then the guest's screen socket and the session helper's
//! (each a u32 length and the protocol information; 0 for none).
//!
//! A machine on Guesthouse's own VMM has no such sockets, but two pipes, for the picture and for the input. A
//! VMM in its container lets no program of the user's at them, and puts the pictures in memory. So the service
//! opens both, and puts them and that memory into the viewer's process, and for a window the pipe that text is
//! copied and pasted by. Last come their numbers there (each a u64, 0 for none), then those of two more pipes for an
//! MCP client's viewer, which lead to the screen helper in a Windows guest by way of the service: one to read what
//! the service says of it ([`HelperSays`]), and one for the texts that the guest's clipboard is to have, each as the
//! packet that the helper takes. The machine's own ID is at the end (16 bytes, 0 for none), by which the viewer keeps
//! what the person set for this one machine.
//!
//! A VMM that lets go of the viewer's pipe for the input gets another connection, and a record with that number
//! alone. The numbers for the helper come once, with the first record, as they lead to each next VMM's guest too.
//!
//! A VMM without a container puts each picture's handle into the process that opened the pipe, so its viewer
//! opens them itself. For that one the VMM's process (a u32, 0 for none) and the names of the two pipes (each a
//! u16 length, UTF-8) come before those numbers.

use std::io::Read;

/// The most bytes of one socket's protocol information this takes (a WSAPROTOCOL_INFOW is 628).
const MOST_SHARED: usize = 4096;
/// The most bytes of one record: two sockets' information, the names of two pipes and the machine's.
const MOST_RECORD: usize = 2 * MOST_SHARED + 3 * 64 * 1024 + 128;
const MAGIC: &[u8; 4] = b"GHVH";
const VERSION: u16 = 6;

/// What the service says of a guest's screen helper, a byte each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HelperSays {
    Gone = 0,
    There = 1,
    /// The last text is on its way to the guest, which doesn't say whether it takes it.
    Passed = 2,
    /// It isn't, and won't be.
    NotPassed = 3,
}

impl HelperSays {
    pub fn of(byte: u8) -> Option<Self> {
        [Self::Gone, Self::There, Self::Passed, Self::NotPassed].into_iter().find(|said| *said as u8 == byte)
    }
}

/// How a viewer reaches Guesthouse's own VMM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnVmm {
    /// By handles that are in the viewer's process already, and its to close.
    Open {
        frames: u64,
        /// Not there for a viewer that only looks.
        input: Option<u64>,
        /// Where the pictures are, to be read only (`guesthouse_frames_core::memory`).
        memory: u64,
        /// The guest's clipboard helper (`guesthouse_clipboard_core`), for a window that may have it.
        clipboard: Option<u64>,
        /// The machine's own ID, which no later one of its name has.
        machine: Option<u128>,
        /// What the service says of the guest's screen helper, and where the texts for it go.
        helper: Option<[u64; 2]>,
    },
    /// By the names of its pipes. One that another process than this serves is let go.
    Named { process: u32, frames: String, input: String },
    /// Another pipe for the input, in the place of the one that a viewer has had, as a handle too.
    Input(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    pub vm: u128,
    pub name: String,
    /// The guest's screen: a Linux guest's presenter or a Windows guest's display driver.
    pub screen: Option<Vec<u8>>,
    /// A Windows guest's session helper, when it answered.
    pub helper: Option<Vec<u8>>,
    /// In place of both, for a machine that doesn't run on Hyper-V.
    pub own_vmm: Option<OwnVmm>,
}

impl Handoff {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(VERSION.to_le_bytes());
        bytes.extend(self.vm.to_le_bytes());
        push_text(&mut bytes, &self.name);
        for shared in [self.screen.as_ref(), self.helper.as_ref()] {
            let shared = shared.map_or(&[][..], Vec::as_slice);
            bytes.extend((shared.len() as u32).to_le_bytes());
            bytes.extend(shared);
        }
        let (named, open, machine) = match &self.own_vmm {
            None => ((0, "", ""), [0; 6], None),
            Some(OwnVmm::Named { process, frames, input }) => {
                ((*process, &frames[..], &input[..]), [0; 6], None)
            }
            Some(OwnVmm::Open { frames, input, memory, clipboard, machine, helper }) => {
                let (input, clipboard) = (input.unwrap_or(0), clipboard.unwrap_or(0));
                let [says, texts] = helper.unwrap_or_default();
                ((0, "", ""), [*frames, input, *memory, clipboard, says, texts], *machine)
            }
            Some(OwnVmm::Input(input)) => ((0, "", ""), [0, *input, 0, 0, 0, 0], None),
        };
        bytes.extend(named.0.to_le_bytes());
        push_text(&mut bytes, named.1);
        push_text(&mut bytes, named.2);
        bytes.extend(open.iter().flat_map(|handle| handle.to_le_bytes()));
        bytes.extend(machine.unwrap_or(0).to_le_bytes());
        bytes
    }

    /// As a record of the viewer's input: its length, then itself.
    pub fn record(&self) -> Vec<u8> {
        let body = self.encode();
        let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
        bytes.extend(body);
        bytes
    }

    /// The next record from `input`, or `None` once it has closed between records.
    pub fn read_record(input: &mut impl Read) -> Result<Option<Self>, String> {
        let mut length = [0u8; 4];
        match input.read_exact(&mut length) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
        let length = u32::from_le_bytes(length) as usize;
        if length > MOST_RECORD {
            return Err("a hand-over too long".into());
        }
        let mut body = vec![0u8; length];
        input.read_exact(&mut body).map_err(|error| format!("a hand-over cut short: {error}"))?;
        Self::decode(&body).map(Some)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut at = 0usize;
        let mut take = |count: usize| -> Result<&[u8], String> {
            let piece = bytes.get(at..at + count).ok_or("the hand-over ends early")?;
            at += count;
            Ok(piece)
        };
        if take(4)? != MAGIC {
            return Err("not a hand-over".into());
        }
        let version = u16::from_le_bytes(take(2)?.try_into().expect("two"));
        if version != VERSION {
            return Err(format!("a hand-over of version {version}, and this is {VERSION}"));
        }
        let vm = u128::from_le_bytes(take(16)?.try_into().expect("sixteen"));
        let name = text(&mut take)?;
        let mut shared = || -> Result<Option<Vec<u8>>, String> {
            let length = u32::from_le_bytes(take(4)?.try_into().expect("four")) as usize;
            if length > MOST_SHARED {
                return Err("a socket's information is too long".into());
            }
            Ok(Some(take(length)?.to_vec()).filter(|shared| !shared.is_empty()))
        };
        let screen = shared()?;
        let helper = shared()?;
        let process = u32::from_le_bytes(take(4)?.try_into().expect("four"));
        let named = OwnVmm::Named { process, frames: text(&mut take)?, input: text(&mut take)? };
        let mut handle =
            || -> Result<u64, String> { Ok(u64::from_le_bytes(take(8)?.try_into().expect("eight"))) };
        let handles: [u64; 6] = [handle()?, handle()?, handle()?, handle()?, handle()?, handle()?];
        let machine = u128::from_le_bytes(take(16)?.try_into().expect("sixteen"));
        let machine = Some(machine).filter(|machine| *machine != 0);
        let if_any = |handle: u64| Some(handle).filter(|handle| *handle != 0);
        let own_vmm = match handles {
            _ if process != 0 => Some(named),
            [0, 0, 0, 0, 0, 0] => None,
            [0, input, 0, 0, 0, 0] => Some(OwnVmm::Input(input)),
            [frames, input, memory, clipboard, says, texts]
                if frames != 0 && memory != 0 && (says == 0) == (texts == 0) =>
            {
                let (input, clipboard) = (if_any(input), if_any(clipboard));
                let helper = (says != 0).then_some([says, texts]);
                Some(OwnVmm::Open { frames, input, memory, clipboard, machine, helper })
            }
            _ => return Err("a part of the VMM isn't there".into()),
        };
        Ok(Self { vm, name, screen, helper, own_vmm })
    }
}

fn push_text(bytes: &mut Vec<u8>, text: &str) {
    let text = &text.as_bytes()[..text.len().min(u16::MAX as usize)];
    bytes.extend((text.len() as u16).to_le_bytes());
    bytes.extend(text);
}

fn text<'a>(take: &mut impl FnMut(usize) -> Result<&'a [u8], String>) -> Result<String, String> {
    let length = u16::from_le_bytes(take(2)?.try_into().expect("two"));
    String::from_utf8(take(length.into())?.to_vec()).map_err(|_| "a name isn't UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_over_comes_back_as_it_went() {
        let handoff = Handoff {
            vm: 0xB785_4F45,
            name: "win".into(),
            screen: Some(vec![1; 628]),
            helper: Some(vec![2; 628]),
            own_vmm: None,
        };
        assert_eq!(Handoff::decode(&handoff.encode()), Ok(handoff.clone()));
        let linux = Handoff { helper: None, ..handoff.clone() };
        assert_eq!(Handoff::decode(&linux.encode()), Ok(linux));
        let named = OwnVmm::Named { process: 7, frames: r"\\.\pipe\f".into(), input: r"\\.\pipe\i".into() };
        let open = |input, clipboard, machine, helper| OwnVmm::Open {
            frames: 0x1a4,
            input,
            memory: u64::MAX,
            clipboard,
            machine,
            helper,
        };
        let window = open(Some(2), Some(4), Some(u128::MAX - 1), None);
        let looks = open(None, None, None, None);
        let for_mcp = open(Some(0x1a8), None, Some(7), Some([0x1b0, 0x1b4]));
        let typed_into = open(Some(0x1a8), None, Some(7), None);
        for vmm in [named, typed_into, window, looks, for_mcp, OwnVmm::Input(0x1a8)] {
            let own = Handoff { screen: None, helper: None, own_vmm: Some(vmm), ..handoff.clone() };
            assert_eq!(Handoff::decode(&own.encode()), Ok(own));
        }
        let halves = [(0x1a4, 0, None), (0, 0x1ac, None), (0, 0, None)];
        let half_a_way = [[0x1b0, 0], [0, 0x1b4]].map(|helper| (0x1a4, 0x1ac, Some(helper)));
        for (frames, memory, helper) in halves.into_iter().chain(half_a_way) {
            let (input, clipboard) = (Some(0x1a8), Some(0x1b0));
            let half = OwnVmm::Open { frames, input, memory, clipboard, machine: Some(7), helper };
            let half = Handoff { own_vmm: Some(half), ..handoff.clone() };
            assert!(Handoff::decode(&half.encode()).is_err());
        }
        for byte in 0..=u8::MAX {
            assert_eq!(HelperSays::of(byte).map(|said| said as u8), Some(byte).filter(|byte| *byte < 4));
        }
        let booting = Handoff { screen: None, helper: None, ..handoff };
        assert_eq!(Handoff::decode(&booting.encode()), Ok(booting));
    }

    #[test]
    fn records_follow_one_another_until_the_input_closes() {
        let first = Handoff { vm: 7, name: "gpudesk".into(), screen: None, helper: None, own_vmm: None };
        let later = Handoff { screen: Some(vec![3; 628]), ..first.clone() };
        let mut input = first.record();
        input.extend(later.record());
        let mut input = input.as_slice();
        assert_eq!(Handoff::read_record(&mut input), Ok(Some(first)));
        assert_eq!(Handoff::read_record(&mut input), Ok(Some(later)));
        assert_eq!(Handoff::read_record(&mut input), Ok(None));
    }

    #[test]
    fn what_isnt_one_is_refused() {
        assert!(Handoff::decode(b"GHVH").is_err());
        assert!(Handoff::decode(b"nope").is_err());
        let mut long =
            Handoff { vm: 1, name: "x".into(), screen: Some(vec![0; 8]), helper: None, own_vmm: None }
                .encode();
        // After it come the helper's length, the VMM's process, the lengths of its two names, six handles and
        // the machine's ID.
        let at = long.len() - 8 - 4 - (4 + 4 + 2 + 2 + 6 * 8 + 16);
        long[at..at + 4].copy_from_slice(&(MOST_SHARED as u32 + 1).to_le_bytes());
        assert!(Handoff::decode(&long).is_err());
        let mut cut = Handoff { vm: 1, name: "x".into(), screen: None, helper: None, own_vmm: None }.record();
        cut.pop();
        assert!(Handoff::read_record(&mut cut.as_slice()).is_err());
        let huge = (MOST_RECORD as u32 + 1).to_le_bytes();
        assert!(Handoff::read_record(&mut huge.as_slice()).is_err());
    }
}
