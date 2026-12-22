//! Where the pipes are: a key of the registry that is gone at the next restart, which only SYSTEM and
//! administrators may change and everyone may read, with the session pipe's name, and in it a key
//! only SYSTEM and administrators may read, with the control pipe's. And the Run value, which names
//! the helper Windows starts at sign-in.

use super::wide;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_OPEN_CREATE_OPTIONS, REG_OPTION_NON_VOLATILE,
    REG_OPTION_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};

const PARENT: &str = r"SOFTWARE\Guesthouse";
const NAME: &str = "Session";
const AGENT_NAME: &str = "Agent";
const CONTROL_VALUE: &str = "Control";
/// SYSTEM and administrators may do anything with the key and those in it, and users may read them.
/// Nothing from above.
const SESSION_KEY_SECURITY: &str = "D:P(A;CI;KA;;;SY)(A;CI;KA;;;BA)(A;CI;KR;;;BU)";
/// The control pipe's key: SYSTEM's and administrators' alone.
const AGENT_KEY_SECURITY: &str = "D:P(A;CI;KA;;;SY)(A;CI;KA;;;BA)";
const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "GuesthouseSession";

/// An open key, closed when it goes.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by this module and closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

fn failed(what: &str, error: u32) -> String {
    format!("{what}: {}", std::io::Error::from_raw_os_error(error as i32))
}

/// Makes a key, or opens the one there, with these rules for a new one.
fn create(
    parent: HKEY,
    name: &str,
    options: REG_OPEN_CREATE_OPTIONS,
    sddl: Option<&str>,
) -> Result<Key, String> {
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    if let Some(sddl) = sddl {
        let rules = wide(sddl);
        // SAFETY: the text ends with a nul; the descriptor is written by the call and freed below.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rules.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if made == 0 {
            return Err(failed(name, std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32));
        }
    }
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let text = wide(name);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the name ends with a nul, the rules live until after the call, and the key is written
    // by it.
    let error = unsafe {
        let error = RegCreateKeyExW(
            parent,
            text.as_ptr(),
            0,
            std::ptr::null(),
            options,
            KEY_READ | KEY_WRITE,
            if descriptor.is_null() { std::ptr::null() } else { &security },
            &mut key,
            std::ptr::null_mut(),
        );
        if !descriptor.is_null() {
            LocalFree(descriptor);
        }
        error
    };
    if error != ERROR_SUCCESS {
        return Err(failed(name, error));
    }
    Ok(Key(key))
}

/// Deletes a key and all in it; one that isn't there is fine.
fn delete_tree(parent: &Key, name: &str) -> Result<(), String> {
    let text = wide(name);
    // SAFETY: the name ends with a nul.
    match unsafe { RegDeleteTreeW(parent.0, text.as_ptr()) } {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        error => Err(failed(name, error)),
    }
}

fn set_text(key: &Key, name: &str, value: &str) -> Result<(), String> {
    let text = wide(name);
    let data = wide(value);
    // SAFETY: the name ends with a nul; the data is the value's characters and its nul, in bytes.
    let error = unsafe {
        RegSetValueExW(key.0, text.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
    };
    if error != ERROR_SUCCESS {
        return Err(failed(name, error));
    }
    Ok(())
}

/// Tells where the pipes are, in place of whatever was told before.
pub fn publish(session: &str, control: &str) -> Result<(), String> {
    let parent = create(HKEY_LOCAL_MACHINE, PARENT, REG_OPTION_NON_VOLATILE, None)?;
    delete_tree(&parent, NAME)?;
    let key = create(parent.0, NAME, REG_OPTION_VOLATILE, Some(SESSION_KEY_SECURITY))?;
    set_text(&key, "Pipe", session)?;
    // The control pipe's name only for those who may use it: nothing a user runs has any business
    // with it. A service from before, in the same boot, put it here.
    let control_name = wide(CONTROL_VALUE);
    // SAFETY: the name ends with a nul.
    unsafe { RegDeleteValueW(key.0, control_name.as_ptr()) };
    let agent = create(key.0, AGENT_NAME, REG_OPTION_VOLATILE, Some(AGENT_KEY_SECURITY))?;
    set_text(&agent, CONTROL_VALUE, control)
}

/// Says the pipes are gone, as well as it can.
pub fn withdraw() {
    let text = wide(PARENT);
    let mut parent: HKEY = std::ptr::null_mut();
    // SAFETY: the name ends with a nul, and the key is written by the call.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, text.as_ptr(), 0, KEY_READ | KEY_WRITE, &mut parent) }
        == ERROR_SUCCESS
    {
        let parent = Key(parent);
        let _ = delete_tree(&parent, NAME);
    }
}

/// The Run value that starts the helper at sign-in, with what it names in it, if it is text.
pub fn run_value() -> Option<String> {
    text_value(RUN_KEY, RUN_VALUE)
}

/// The control pipe's name, as [`publish`] told it, for one who may read it.
pub fn control_pipe() -> Option<String> {
    text_value(&format!(r"{PARENT}\{NAME}\{AGENT_NAME}"), CONTROL_VALUE)
}

fn text_value(key: &str, value: &str) -> Option<String> {
    let key = wide(key);
    let value = wide(value);
    let mut buffer: Vec<u16> = vec![0; 260];
    for _ in 0..4 {
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: the names end with a nul, and the buffer holds `size` bytes.
        let error = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                // Takes text with variables in it too, and fills them in. Asking for that type by name
                // as well is refused, but for a caller that wants them left alone.
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if error == ERROR_MORE_DATA {
            buffer.resize((size as usize).div_ceil(2) + 1, 0);
            continue;
        }
        if error != ERROR_SUCCESS {
            return None;
        }
        return Some(until_nul(&buffer[..(size as usize / 2).min(buffer.len())]));
    }
    None
}

/// The text before the first nul. Windows gives the size the text had before its variables were filled
/// in, so where that made it shorter, the end of the old text comes after the nul.
fn until_nul(text: &[u16]) -> String {
    let end = text.iter().position(|&unit| unit == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows has `windir` as `%SystemRoot%`, filled in where it is read, as a Run value may be.
    #[test]
    fn text_is_read_with_its_variables_filled_in() {
        let key = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let windows = text_value(key, "windir").unwrap();
        assert!(!windows.contains(['%', '\0']) && windows.contains('\\'), "{windows}");
        assert_eq!(text_value(key, "guesthouse-no-such-value"), None);
    }

    #[test]
    fn what_is_left_behind_the_end_of_a_text_is_not_read() {
        let units: Vec<u16> = "C:\\Windows\0%\0".encode_utf16().collect();
        assert_eq!(until_nul(&units), "C:\\Windows");
        assert_eq!(until_nul(&units[..4]), "C:\\W");
        assert_eq!(until_nul(&[]), "");
    }
}
