use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const BYTES: u64 = 40 << 30;

fn own() -> OwnDrive {
    OwnDrive { serial: "gh0123456789abcdef".into(), naa: [0x31, 2, 3, 4, 5, 6, 7, 8], bytes: BYTES }
}

/// What our own drive says of itself.
fn ours() -> Says {
    Says { iscsi: true, serial: own().serial, naa: vec![own().naa.to_vec()], bytes: BYTES }
}

/// A drive in the PC, as large as ours.
fn real() -> Says {
    Says { iscsi: false, serial: "S7YBNJ0X123456".into(), naa: Vec::new(), bytes: BYTES }
}

/// Which drives were opened to be set, or set offline or online, by their serial numbers.
type Touched = Rc<RefCell<Vec<(String, Option<bool>)>>>;

/// The PC's drives. Each time one is opened, the list goes on to the next of `lists`, and stays with
/// the last.
struct Fake {
    lists: Vec<Vec<(u32, Says)>>,
    opened: Cell<usize>,
    touched: Touched,
}

struct FakeDrive {
    says: Says,
    may_set: bool,
    touched: Touched,
}

impl Fake {
    fn new(lists: &[&[(u32, Says)]]) -> Self {
        let lists = lists.iter().map(|list| list.to_vec()).collect();
        Fake { lists, opened: Cell::new(0), touched: Rc::default() }
    }

    fn open(&self, number: u32, may_set: bool) -> Option<FakeDrive> {
        let list = &self.lists[self.opened.get().min(self.lists.len() - 1)];
        self.opened.set(self.opened.get() + 1);
        let says = list.iter().find(|(at, _)| *at == number)?.1.clone();
        if may_set {
            self.touched.borrow_mut().push((says.serial.clone(), None));
        }
        Some(FakeDrive { says, may_set, touched: Rc::clone(&self.touched) })
    }

    fn set(&self) -> Vec<(String, bool)> {
        self.touched.borrow().iter().filter_map(|(drive, how)| Some((drive.clone(), (*how)?))).collect()
    }

    fn untouched(&self) -> bool {
        self.touched.borrow().is_empty()
    }
}

impl Drives for Fake {
    type Drive = FakeDrive;

    fn to_ask(&self, number: u32) -> Result<Option<FakeDrive>, String> {
        Ok(self.open(number, false))
    }

    fn to_set(&self, number: u32) -> Result<Option<FakeDrive>, String> {
        Ok(self.open(number, true))
    }
}

impl Drive for FakeDrive {
    fn says(&self) -> Result<Says, String> {
        Ok(self.says.clone())
    }

    fn set_offline(&self, offline: bool) -> Result<(), String> {
        assert!(self.may_set, "it was only opened to be asked");
        self.touched.borrow_mut().push((self.says.serial.clone(), Some(offline)));
        Ok(())
    }
}

#[test]
fn our_drive_is_set_offline_and_online_again() {
    let drives = Fake::new(&[&[(0, real()), (3, ours())]]);
    own().check(&drives, 3).unwrap();
    assert!(drives.untouched());
    own().set_offline(&drives, 3, true).unwrap();
    own().set_offline(&drives, 3, false).unwrap();
    assert_eq!(drives.set(), [(own().serial, true), (own().serial, false)]);
}

#[test]
fn a_real_drive_with_the_number_is_not_touched() {
    let drives = Fake::new(&[&[(0, real()), (3, real())]]);
    for offline in [true, false] {
        let refused = own().set_offline(&drives, 3, offline).unwrap_err();
        assert!(refused.starts_with("Drive 3 isn't the one that Guesthouse serves: it isn't on iSCSI, "));
        assert!(own().set_offline(&drives, 2, offline).unwrap_err().contains("no drive 2 any more"));
    }
    assert!(drives.untouched());
}

/// Each of them by itself is enough.
#[test]
fn a_drive_that_differs_in_one_thing_is_not_touched() {
    let others = [
        (Says { iscsi: false, ..ours() }, "it isn't on iSCSI"),
        (Says { serial: "gh0123456789abcdee".into(), ..ours() }, "its serial number is"),
        (
            Says { naa: vec![vec![0x31, 2, 3, 4, 5, 6, 7, 9]], ..ours() },
            "its identifier is 3102030405060709 and not 3102030405060708",
        ),
        (Says { bytes: BYTES + 512, ..ours() }, "it has 42949673472 bytes and not 42949672960"),
        (Says { bytes: BYTES - 512, ..ours() }, "bytes and not"),
        (Says { serial: String::new(), naa: Vec::new(), ..ours() }, "no serial number and no identifier"),
    ];
    for (says, why) in others {
        let drives = Fake::new(&[&[(3, says)]]);
        let refused = own().set_offline(&drives, 3, true).unwrap_err();
        assert!(refused.contains(why) && !refused.contains(", "), "{refused}");
        assert!(drives.untouched());
    }
}

/// Windows needn't pass on both.
#[test]
fn one_of_serial_number_and_identifier_is_enough() {
    for says in [Says { serial: String::new(), ..ours() }, Says { naa: Vec::new(), ..ours() }] {
        own().check(&Fake::new(&[&[(3, says)]]), 3).unwrap();
    }
}

/// Another machine's drive is on iSCSI too, and may be as large. One that says all the same is one
/// too many, whichever of them has the number.
#[test]
fn of_two_that_look_alike_ours_is_taken_and_of_two_that_are_the_same_none() {
    let others = Says { serial: "ghfedcba9876543210".into(), naa: vec![vec![0x39; 8]], ..ours() };
    let drives = Fake::new(&[&[(2, others), (3, ours())]]);
    own().set_offline(&drives, 3, true).unwrap();
    assert_eq!(drives.set(), [(own().serial, true)]);
    own().set_offline(&drives, 2, true).unwrap_err();
    assert_eq!(drives.set().len(), 1);

    let drives = Fake::new(&[&[(2, ours()), (3, ours())]]);
    for number in [2, 3] {
        let refused = own().set_offline(&drives, number, true).unwrap_err();
        assert!(refused.contains("say the same of themselves"), "{refused}");
    }
    assert!(drives.untouched());
}

/// Whenever the number goes to a real drive, that one isn't set, and it's noticed by the next check.
#[test]
fn a_number_that_changes_in_between_leads_to_no_other_drive() {
    let (before, after) = ([(0, real()), (3, ours())], [(0, real()), (3, real()), (4, ours())]);
    let opens = {
        let drives = Fake::new(&[&before]);
        own().set_offline(&drives, 3, true).unwrap();
        drives.opened.get()
    };
    for changes_at in 0..=opens {
        let lists: Vec<&[(u32, Says)]> =
            (0..=changes_at).map(|at| if at < changes_at { &before[..] } else { &after[..] }).collect();
        let drives = Fake::new(&lists);
        let done = own().set_offline(&drives, 3, true);
        assert_eq!(done.is_ok(), changes_at == opens, "{changes_at}: {done:?}");
        assert!(drives.set().iter().all(|(drive, _)| *drive == own().serial), "{changes_at}");
        own().check(&drives, 3).unwrap_err();
    }
}
