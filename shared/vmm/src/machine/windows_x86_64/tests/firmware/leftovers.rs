// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest can leave behind over a reset, in the places the firmware looks at before anything guards the
//! machine again.

use super::*;

/// Where OVMF unpacks its first code to, see `MemFd.fdf.inc` in EDK2, and all it has around that.
const UNPACKED: u32 = 0x83_0000;
const FIRMWARE_RAM: std::ops::Range<u32> = 0x80_0000..0x178_0000;
/// What other hypervisors tell it: the memory there is, and behind that the number of processors.
const PARAMETERS: u32 = 0x81_2000;
/// EDK2's `gEfiCustomModeEnableGuid`.
const CUSTOM: Guid = guid(0xc076_ec0c, 0x7028, 0x4399, [0xa0, 0x72, 0x71, 0xee, 0x5c, 0x44, 0x8b, 0x9f]);

impl EfiProgram {
    /// Write to memory the firmware has for itself. Nothing may interrupt from the first time on.
    fn plant(&mut self, bytes: &[u8], at: u32) {
        let from = self.put(bytes);
        self.code.push(0xfa); // cli
        self.about(&[0x48, 0x8d, 0x35], from, &[]); // lea rsi, [from]
        self.code.push(0xbf); // mov edi
        self.code.extend(at.to_le_bytes());
        self.code.push(0xb9); // mov ecx
        self.code.extend((bytes.len() as u32).to_le_bytes());
        self.code.extend([0xfc, 0xf3, 0xa4]); // cld; rep movsb
    }

    fn fill(&mut self, range: std::ops::Range<u32>, byte: u8) {
        self.code.extend([0xfa, 0xb0, byte, 0xbf]); // cli; mov al; mov edi
        self.code.extend(range.start.to_le_bytes());
        self.code.push(0xb9); // mov ecx
        self.code.extend((range.end - range.start).to_le_bytes());
        self.code.extend([0xfc, 0xf3, 0xaa]); // cld; rep stosb
    }
}

/// Machine code that writes a byte to the CMOS.
fn cmos(index: u8, value: u8) -> [u8; 8] {
    [0xb0, index, 0xe6, 0x70, 0xb0, value, 0xe6, 0x71]
}

/// Machine code that resets the machine through the chipset, without the firmware.
const RESTART_NOW: [u8; 10] = [0x66, 0xba, 0xf9, 0x0c, 0xb0, 6, 0xee, 0xf4, 0xeb, 0xfd];

/// A message for the variable device that sets one.
fn set_message(vendor: Guid, name: &str, attributes: u32, data: &[u8]) -> Vec<u8> {
    let handler = guid(0xed32_d533, 0x99e6, 0x4209, [0x9c, 0xc0, 0x2d, 0x72, 0xcd, 0xd9, 0x98, 0xa7]);
    let name = utf16(name);
    let sizes = [data.len() as u64, name.len() as u64].map(u64::to_le_bytes).concat();
    let body = [&3u64.to_le_bytes()[..], &[0; 8], &vendor, &sizes, &attributes.to_le_bytes(), &name, data];
    let body = body.concat();
    [&handler[..], &(body.len() as u64).to_le_bytes(), &body].concat()
}

/// A volume like the one with OVMF's first code, for `UNPACKED`. Its program says `{`, sends the messages, says the low
/// byte of each result, from `A` for 0, and restarts the machine.
fn first_code(messages: &[Vec<u8>]) -> Vec<u8> {
    const FILE: usize = 72;
    const IMAGE: usize = FILE + 24 + 4;
    const IMAGE_HEADER: usize = 40;
    const CODE: usize = IMAGE + IMAGE_HEADER;
    const MESSAGES: usize = 0x200;
    let say = |byte| [0x66, 0xba, 0xf8, 0x03, 0xb0, byte, 0xee]; // mov dx, the port; mov al; out dx, al
    let mut sent = Vec::new();
    let mut code = say(b'{').to_vec();
    code.push(0xbf); // mov edi, the device
    code.extend(0xfed5_0000u32.to_le_bytes());
    for message in messages {
        let place = UNPACKED + (MESSAGES + sent.len()) as u32;
        sent.extend(message);
        sent.resize(sent.len().next_multiple_of(16), 0);
        code.push(0xb8); // mov eax, the address
        code.extend(place.to_le_bytes());
        code.extend([0x89, 0x47, 0x08, 0x31, 0xc0, 0x89, 0x47, 0x0c]); // Its two halves.
        code.extend([0xb8, 0, 0, 1, 0, 0x89, 0x47, 0x04]); // The size of the buffer.
        code.extend([0xb8, 2, 0, 0, 0, 0x66, 0x89, 0x47, 0x02]); // Answer it.
        code.extend([0x8a, 0x04, 0x25]); // mov al, [the result]
        code.extend((place + 32).to_le_bytes());
        code.extend([0x04, b'A', 0x66, 0xba, 0xf8, 0x03, 0xee]);
    }
    code.extend(say(b'}'));
    code.extend(cmos(0x0f, 0));
    code.extend(RESTART_NOW);
    assert!(CODE + code.len() <= MESSAGES);

    let mut volume = vec![0; MESSAGES];
    volume[32..40].copy_from_slice(&0xd_0000u64.to_le_bytes());
    volume[40..44].copy_from_slice(b"_FVH");
    volume[48] = FILE as u8;
    let size = |bytes: usize| (bytes as u32).to_le_bytes();
    volume[FILE + 18] = 4; // The core of this phase.
    volume[FILE + 20..FILE + 23].copy_from_slice(&size(MESSAGES - FILE)[..3]);
    volume[FILE + 23] = 0xf8;
    volume[IMAGE - 4..IMAGE - 1].copy_from_slice(&size(MESSAGES - FILE - 24)[..3]);
    volume[IMAGE - 1] = 0x12; // A terse image.
    volume[IMAGE..IMAGE + 8].copy_from_slice(&[b'V', b'Z', 0x64, 0x86, 0, 0, IMAGE_HEADER as u8, 0]);
    volume[IMAGE + 8..IMAGE + 12].copy_from_slice(&size(IMAGE_HEADER));
    volume[CODE..CODE + code.len()].copy_from_slice(&code);
    volume.extend(sent);
    volume
}

/// Runs the program with Secure Boot, which must allow only it, and says what came over the serial port. The keys
/// may not change.
fn keys_stay(program: Vec<u8>, disk: &[(&str, &[u8])]) -> Option<String> {
    let (code, vars) = (built("OVMF_CODE.fd")?, built("OVMF_VARS.secboot.fd")?);
    let vars = changed(&vars, |variables| allow(variables, &[hash(&program)]));
    let _turn = one_at_a_time();
    let disk = fat(&[&[(PROGRAM, &program[..])], disk].concat());
    let machine = Setup::new(code, &vars, &disk, DiskController::Nvme);
    let (end, log) = machine.run();
    assert_eq!(end, ExitReason::PowerOff, "{log}");
    let keys = |all: Vec<Variable>| {
        let signed = |v: &Variable| v.attributes & 0x20 != 0;
        let mut keys: Vec<_> = all.into_iter().filter(signed).map(|v| (v.name, v.time, v.data)).collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        keys
    };
    let (before, after) = (keys(Store::open(vars).unwrap().variables().unwrap()), keys(machine.variables()));
    assert_eq!(before.len(), 4);
    assert!(before == after, "{log}");
    Some(log)
}

/// Says the start's number and `SecureBoot`, and turns the machine off at the start `last`.
fn starts(last: u8) -> EfiProgram {
    let mut program = EfiProgram::new();
    let (count, secure) = (program.put(&[0]), program.put(&[0]));
    program.say("<");
    program.variable(EfiProgram::GET, "Count", GUESTHOUSE, 0, 1, count);
    program.about(&[0xfe, 0x05], count, &[]); // inc byte [count]
    program.variable(EfiProgram::SET, "Count", GUESTHOUSE, KEPT, 1, count);
    program.say_digit(count);
    program.variable(EfiProgram::GET, "SecureBoot", GLOBAL, 0, 1, secure);
    program.say_digit(secure);
    program.say(">");
    program.about(&[0x80, 0x3d], count, &[last]); // cmp byte [count], last
    program.code.extend([0x0f, 0x85, 0, 0, 0, 0]); // jne to what follows the end
    let from = program.code.len();
    program.reset_until(count, last);
    let over = (program.code.len() - from) as u32;
    program.code[from - 4..from].copy_from_slice(&over.to_le_bytes());
    program
}

/// The system writes its own code to where OVMF has unpacked its first, and pretends to wake up from a sleep, after
/// which OVMF wouldn't unpack it again.
#[test]
fn a_forged_wake_up_runs_nothing_the_system_left() {
    let evil = [0x66; 32];
    let sizes = [28 + 48, 0, 48].map(u32::to_le_bytes).concat();
    let list = [&SHA256[..], &sizes, &GUESTHOUSE, &evil].concat();
    let pkcs7 = guid(0x4aaf_d29d, 0x68df, 0x49ee, [0x8a, 0xa9, 0x34, 0x7d, 0x37, 0x56, 0x65, 0xa7]);
    let head = [&Time::day(2027, 1, 1).0[..], &24u32.to_le_bytes(), &[0, 2, 0xf1, 0x0e], &pkcs7].concat();
    let code = first_code(&[
        set_message(CUSTOM, "CustomMode", NON_VOLATILE | BOOT_SERVICE, &[1]),
        set_message(SECURITY_DATABASE, "db", KEPT | 0x60, &[head, list].concat()),
    ]);
    let mut program = starts(2);
    program.plant(&code, UNPACKED);
    program.code.extend(cmos(0x0f, 0xfe));
    program.code.extend(RESTART_NOW);
    let Some(log) = keys_stay(program.file(), &[]) else { return };
    assert_eq!(said(&log), ["OA1A1", "AA2A1"], "{log}");
    assert!(!log.contains('{'), "the system's code ran in the firmware's place: {log}");
}

/// Everything at once: all CMOS bytes, all RAM the firmware has for itself, with a memory of 32 MiB and 999
/// processors where other hypervisors say such things, and a file with variables as OVMF without Secure Boot
/// has it.
#[test]
fn the_firmware_starts_as_ever_after_a_system_that_spoiled_all_it_reads() {
    let mut program = starts(3);
    program.fill(FIRMWARE_RAM, 0xfe);
    let mut parameters = vec![0; 8 * 24 + 16];
    parameters[8..16].copy_from_slice(&0x2000u64.to_le_bytes());
    parameters[8 * 24..][..4].copy_from_slice(&999u32.to_le_bytes());
    program.plant(&parameters, PARAMETERS);
    for index in (0x0e..0x80).filter(|index| ![0x32, 0x37].contains(index)) {
        program.code.extend(cmos(index, 0xfe));
    }
    program.code.extend(RESTART_NOW);
    let Some(log) = keys_stay(program.file(), &[("NVVARS", &[0xfe; 5000])]) else { return };
    assert_eq!(said(&log), ["OA1A1", "AA2A1", "AA3A1"], "{log}");
}

/// Without a firmware that runs: the same places as the test above, seen from outside.
#[test]
fn a_reset_clears_the_firmware_s_ram_and_leaves_the_rest() {
    if WhpPartition::available().is_err() {
        eprintln!("skipped: no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let code = folder.path().join("code.fd");
    std::fs::write(&code, vec![0; 0x37_c000]).unwrap();
    let machine = Setup::new(code, &empty(0x8_4000, 0x4_0000), &[0; 512], DiskController::Nvme);
    let machine = WindowsMachine::new(&machine.cfg).unwrap();
    let after = u64::from(FIRMWARE_RAM.end) + (16 << 20);
    for place in (0..after).step_by(0x1000) {
        machine.mem.write_bytes(place, &[0xfe; 8]).unwrap();
    }
    machine.reset_devices().unwrap();
    let seen = |place| machine.mem.read_u64_le(place).unwrap();
    assert!((0..u64::from(FIRMWARE_RAM.end)).step_by(0x1000).all(|place| seen(place) == 0));
    assert_eq!(seen(after - 0x1000), u64::from_le_bytes([0xfe; 8]));
}
