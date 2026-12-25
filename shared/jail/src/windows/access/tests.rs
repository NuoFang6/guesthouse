use super::*;
use crate::windows::{Container, Jail};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
use windows_sys::Win32::Security::{
    DuplicateTokenEx, RevertToSelf, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
    TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TokenImpersonation, TokenIntegrityLevel, WinLowLabelSid,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
use windows_sys::Win32::System::Threading::SetThreadToken;

const READ: u32 = FILE_GENERIC_READ;
const CHANGE: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE;

/// A folder of this test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-access-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        fs::create_dir(&folder).unwrap();
        Folder(folder)
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, name).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn container(name: &str) -> Container {
    Container::derive(name).unwrap()
}

/// The file's access list, in Windows' words for it.
fn list(path: &Path) -> String {
    let file = open(path).unwrap();
    let mut descriptor = vec![0u64; LONGEST / size_of::<u64>()];
    let (mut text, mut size) = (null_mut(), 0);
    // SAFETY: the buffer is as long as said, and Windows gives a text that ends in a zero, to be freed.
    unsafe {
        let (raw, what) = (file.as_raw_handle(), DACL_SECURITY_INFORMATION);
        let descriptor = descriptor.as_mut_ptr().cast();
        check(GetKernelObjectSecurity(raw, what, descriptor, LONGEST as u32, &mut size)).unwrap();
        check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            1,
            what,
            &mut text,
            null_mut(),
        ))
        .unwrap();
        let length = (0..).take_while(|&index| *text.add(index) != 0).count();
        let copy = String::from_utf16(slice::from_raw_parts(text, length)).unwrap();
        LocalFree(text.cast());
        copy
    }
}

/// Gives the file the list `sddl`, for a test to find it with.
fn give_list(path: &Path, sddl: &str) {
    let file = open(path).unwrap();
    let mut descriptor = null_mut();
    // SAFETY: the text ends in a zero, and Windows makes a descriptor of it, to be freed.
    unsafe {
        let text = wide(OsStr::new(sddl)).unwrap();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))
        .unwrap();
        check(SetKernelObjectSecurity(file.as_raw_handle(), DACL_SECURITY_INFORMATION, descriptor)).unwrap();
        LocalFree(descriptor);
    }
}

#[test]
fn a_container_has_the_last_access_it_was_given_and_no_other_line_changes() {
    let folder = Folder::new();
    let file = folder.file("disk");
    let (one, another) = (container("guesthouse.jail-test.one"), container("guesthouse.jail-test.another"));
    let [first, second] =
        [&one, &another].map(|container| super::super::machine::text(container.sid).unwrap());
    // What a user might have there: something denied, something allowed, a list that came with a folder it is
    // no longer in, and one cut off from its folder.
    for flags in ["AI", "PAI", "P", ""] {
        let (denied, theirs, folders) = ("(D;;DC;;;BG)", "(A;;FA;;;WD)", "(A;ID;0x1200a9;;;BU)");
        let folders = if flags.starts_with('P') { "" } else { folders };
        let before = format!("D:{flags}{denied}{theirs}{folders}");
        give_list(
            &file,
            &format!("D:{flags}{}{denied}{theirs}{folders}", if flags.contains("AI") { "AR" } else { "" }),
        );
        assert_eq!(list(&file), before);

        set(&file, Line::Of(another.bytes(), Some(READ))).unwrap();
        let others = format!("(A;;FR;;;{second})");
        for (access, line) in
            [(CHANGE, format!("(A;;0x12019f;;;{first})")), (READ, format!("(A;;FR;;;{first})"))]
        {
            for _ in 0..2 {
                set(&file, Line::Of(one.bytes(), Some(access))).unwrap();
                assert_eq!(list(&file), format!("D:{flags}{denied}{line}{others}{theirs}{folders}"));
            }
        }
        for _ in 0..2 {
            set(&file, Line::Of(one.bytes(), None)).unwrap();
            assert_eq!(list(&file), format!("D:{flags}{denied}{others}{theirs}{folders}"));
        }
        set(&file, Line::Of(another.bytes(), None)).unwrap();
        assert_eq!(list(&file), before);
    }
}

#[test]
fn a_file_of_one_container_alone_is_closed_to_every_other() {
    let folder = Folder::new();
    let file = folder.file("state");
    let (one, another) = (container("guesthouse.jail-test.one"), container("guesthouse.jail-test.another"));
    let own = super::super::machine::text(one.sid).unwrap();
    // The user's, and that of all the containers there are, which is no machine's to take away.
    let others = "(A;;FA;;;WD)(A;;FR;;;AC)";
    give_list(&file, &format!("D:P{others}"));
    for container in [&one, &another] {
        set(&file, Line::Of(container.bytes(), Some(CHANGE))).unwrap();
    }
    for _ in 0..2 {
        set(&file, Line::OnlyOf(one.bytes(), CHANGE)).unwrap();
        assert_eq!(list(&file), format!("D:P(A;;0x12019f;;;{own}){others}"));
    }
    set(&file, Line::Of(another.bytes(), Some(READ))).unwrap();
    for _ in 0..2 {
        super::super::close_to_containers(&file).unwrap();
        assert_eq!(list(&file), format!("D:P{others}"));
    }
    give_list(&file, "D:NO_ACCESS_CONTROL");
    super::super::close_to_containers(&file).unwrap();
    assert_eq!(list(&file), "D:NO_ACCESS_CONTROL");
}

#[test]
fn a_file_without_a_list_keeps_having_none() {
    let folder = Folder::new();
    let file = folder.file("open to all");
    let container = container("guesthouse.jail-test.one");
    give_list(&file, "D:NO_ACCESS_CONTROL");
    let refused = set(&file, Line::Of(container.bytes(), Some(READ))).unwrap_err();
    assert!(refused.to_string().contains("no access list"), "{refused}");
    set(&file, Line::Of(container.bytes(), None)).unwrap();
    // As on a volume that keeps none, where a file looks the same and nobody is kept out.
    set_line(&open(&file).unwrap(), Line::Of(container.bytes(), Some(READ)), false).unwrap();
    assert_eq!(list(&file), "D:NO_ACCESS_CONTROL");
    assert!(keeps_lists(&open(&file).unwrap()).unwrap());
}

/// With the lock held by somebody else, as it is for a moment each time another machine starts.
#[test]
fn only_a_change_waits_for_its_turn() {
    let folder = Folder::new();
    let file = folder.file("disk");
    let for_one = |access| set(&file, Line::Of(container("guesthouse.jail-test.one").bytes(), access));
    let for_another =
        |access| set(&file, Line::Of(container("guesthouse.jail-test.another").bytes(), access));
    for_one(Some(READ)).unwrap();
    let turn = Turn::wait().unwrap();
    thread::scope(|scope| {
        let [there, gone] = scope.spawn(|| [for_one(Some(READ)), for_another(None)]).join().unwrap();
        there.unwrap();
        gone.unwrap();
        let new = scope.spawn(|| for_another(Some(READ)));
        thread::sleep(Duration::from_millis(200));
        assert!(!new.is_finished());
        drop(turn);
        new.join().unwrap().unwrap();
    });
    assert_eq!(list(&file).matches("S-1-15-2-").count(), 2);
}

/// This PC's own disk by way of its network, which an administrator can open even with few rights.
#[test]
fn a_file_on_a_share_is_refused() {
    let folder = Folder::new();
    let file = folder.file("disk");
    let container = container("guesthouse.jail-test.one");
    let share = PathBuf::from(format!(r"\\localhost\{}", file.display().to_string().replacen(':', "$", 1)));
    if let Err(error) = fs::metadata(&share) {
        eprintln!("skipped: this PC's disk isn't shared with its administrators, or this isn't one: {error}");
        return;
    }
    let before = list(&file);
    let refused = set(&share, Line::Of(container.bytes(), Some(READ))).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Unsupported, "{refused}");
    assert_eq!(list(&file), before);
    set(&share, Line::Of(container.bytes(), None)).unwrap();
}

#[test]
fn a_link_leads_to_no_other_file() {
    let folder = Folder::new();
    let container = container("guesthouse.jail-test.one");
    fs::create_dir(folder.0.join("theirs")).unwrap();
    let theirs = folder.file(r"theirs\secret");
    let before = list(&theirs);

    let junction = folder.0.join("machine");
    let made = Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&junction)
        .arg(folder.0.join("theirs"))
        .output();
    assert!(made.unwrap().status.success());
    let refused = set(&junction.join("secret"), Line::Of(container.bytes(), Some(READ))).unwrap_err();
    assert!(refused.to_string().contains("link on the way"), "{refused}");

    let hard = folder.0.join("disk");
    fs::hard_link(&theirs, &hard).unwrap();
    let refused = set(&hard, Line::Of(container.bytes(), Some(READ))).unwrap_err();
    assert!(refused.to_string().contains("hard link"), "{refused}");
    assert_eq!(list(&theirs), before);
    // A program is found where Windows finds it.
    set_for_program(&junction.join("secret"), Line::Of(container.bytes(), Some(READ))).unwrap();
    assert_ne!(list(&theirs), before);
    // Taking something away does no harm to the other file.
    set(&hard, Line::Of(container.bytes(), None)).unwrap();
    assert_eq!(list(&theirs), before);
}

#[test]
fn only_a_file_on_a_disk_is_opened() {
    let folder = Folder::new();
    let container = container("guesthouse.jail-test.one");
    let kind = |path: &Path| set(path, Line::Of(container.bytes(), Some(READ))).unwrap_err().kind();
    assert_eq!(kind(&folder.0), ErrorKind::IsADirectory);
    assert_eq!(kind(&folder.0.join("nothing")), ErrorKind::NotFound);
    assert_eq!(kind(Path::new(r"\\.\pipe\something")), ErrorKind::InvalidInput);
    assert_eq!(kind(Path::new("NUL")), ErrorKind::InvalidInput);
    assert_eq!(kind(&folder.0.join("a\0b")), ErrorKind::InvalidInput);

    // Other ways to say the same.
    let file = folder.file("disk");
    for path in [
        PathBuf::from(format!(r"\\?\{}", file.display())),
        PathBuf::from(file.to_str().unwrap().to_uppercase()),
        folder.0.join(r"nothing\..\disk"),
    ] {
        set(&path, Line::Of(container.bytes(), Some(READ))).unwrap();
        assert!(list(&file).contains("S-1-15-2-"), "{}", path.display());
        set(&path, Line::Of(container.bytes(), None)).unwrap();
        assert!(!list(&file).contains("S-1-15-2-"), "{}", path.display());
    }
}

/// With a thread of low integrity, for a user who may do less than the service that asks for them.
#[test]
fn files_are_opened_by_the_rights_of_the_thread() {
    let folder = Folder::new();
    let file = folder.file("disk");
    let jail = Jail::for_machine(1, 0);
    let own = crate::windows::own_token(TOKEN_DUPLICATE | TOKEN_QUERY).unwrap();
    let mut low = [0u32; 17];
    let mut size = size_of_val(&low) as u32;
    let low = low.as_mut_ptr().cast();
    let mut token = null_mut();
    // SAFETY: the buffers are as long as said, and what they are for goes with the class. The token is a new
    // one, for this thread alone, and is freed at the end.
    let refused = unsafe {
        check(windows_sys::Win32::Security::CreateWellKnownSid(WinLowLabelSid, null_mut(), low, &mut size))
            .unwrap();
        let access = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT;
        let (raw, kind) = (own.as_raw_handle(), TokenImpersonation);
        check(DuplicateTokenEx(raw, access, null(), SecurityImpersonation, kind, &mut token)).unwrap();
        let token = OwnedHandle::from_raw_handle(token);
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: low, Attributes: 0x20 } };
        let length = size_of_val(&label) as u32;
        check(SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const label).cast(),
            length,
        ))
        .unwrap();
        check(SetThreadToken(null(), token.as_raw_handle())).unwrap();
        let refused = [jail.clone().reads(&file).let_in().map(drop), jail.take_back(&file)];
        check(RevertToSelf()).unwrap();
        refused
    };
    for result in refused {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
    }
    jail.reads(&file).let_in().unwrap();
}

#[test]
fn a_broken_or_a_full_list_is_refused() {
    let sid = [7u8; 40];
    assert!(with_line(&[2, 0, 8, 0], Line::Of(&sid, Some(1))).is_err());
    assert!(with_line(&[2, 0, 8, 0, 1, 0, 0, 0], Line::Of(&sid, Some(1))).is_err());
    assert!(with_line(&[2, 0, 12, 0, 1, 0, 0, 0, 0, 0, 0, 0], Line::Of(&sid, Some(1))).is_err());
    assert!(with_line(&[2, 0, 12, 0, 1, 0, 0, 0, 0, 0, 200, 0], Line::Of(&sid, Some(1))).is_err());

    let mut list = vec![2, 0, 8, 0, 0, 0, 0, 0];
    let full = (0u32..).find_map(|other| {
        let sid = [&other.to_le_bytes()[..], &sid].concat();
        list = match with_line(&list, Line::Of(&sid, Some(1))) {
            Ok(longer) => longer,
            Err(error) => return Some(error),
        };
        None
    });
    assert!(full.unwrap().to_string().contains("full"));
    assert!(list.len() > (64 << 10) - 100);
}

/// Whoever denied it may have had a reason, and Windows' own lines say more than what is asked for here.
#[test]
fn what_a_list_says_of_a_group_stays() {
    let folder = Folder::new();
    let file = folder.file("program");
    let (group, run) = (&[1, 2, 0, 0, 0, 0, 0, 15, 2, 0, 0, 0, 2, 0, 0, 0], 0x1200a9);
    let allow = || set(&file, Line::AlsoOf(group, run)).map(|()| list(&file));
    let theirs = "(A;;FA;;;WD)";
    let ours = "(A;;0x1200a9;;;S-1-15-2-2)";
    for (before, after) in [
        (theirs.to_owned(), format!("{ours}{theirs}")),
        (format!("{ours}{theirs}"), format!("{ours}{theirs}")),
        (format!("{theirs}(A;;FA;;;S-1-15-2-2)"), format!("{theirs}(A;;FA;;;S-1-15-2-2)")),
        // It has too little, or can't write, which it isn't to have anyway.
        (format!("{theirs}(A;;FR;;;S-1-15-2-2)"), format!("{ours}{theirs}(A;;FR;;;S-1-15-2-2)")),
        (format!("(D;;DC;;;S-1-15-2-2){theirs}"), format!("(D;;DC;;;S-1-15-2-2){ours}{theirs}")),
    ] {
        give_list(&file, &format!("D:P{before}"));
        for _ in 0..2 {
            assert_eq!(allow().unwrap(), format!("D:P{after}"), "{before}");
        }
    }
    for denied in ["P(D;;FX;;;S-1-15-2-2)(A;;FA;;;WD)", "AIAR(A;;FA;;;WD)(D;ID;FA;;;S-1-15-2-2)"] {
        give_list(&file, &format!("D:{denied}"));
        let before = list(&file);
        assert!(allow().unwrap_err().to_string().contains("denies it"), "{denied}");
        assert_eq!(list(&file), before);
    }
}
