// SPDX-License-Identifier: GPL-2.0-or-later
//! Windows 11 for ARM: where the installer comes from, the answers its setup is given, and what
//! the first logon runs.
//!
//! The person uses Microsoft's own form in their browser. Guesthouse can take the resulting
//! temporary link or check an ISO already on the Mac. It never submits that form.

use super::driver;
use guesthouse_account_core::common::{MOST_WINDOWS_NAME_CHARS, WINDOWS_RESERVED};
use guesthouse_answers_core::linux_host::editions::edition_key;
use guesthouse_answers_core::linux_host::zones;
use guesthouse_answers_core::windows_host::escape;
use std::path::{Path, PathBuf};

/// Both the app and its agent have the signed app's Resources folder as a sibling.
pub fn osmose_helper() -> Option<PathBuf> {
    osmose_in(&std::env::current_exe().ok()?)
}

fn osmose_in(executable: &Path) -> Option<PathBuf> {
    let contents = executable.parent()?.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let file = contents.join("Resources/GuesthouseOsmose.exe");
    std::fs::symlink_metadata(&file).ok()?.is_file().then_some(file)
}

pub mod get;
mod media;
mod scripts;
pub use guesthouse_answers_core::linux_host::editions::WINDOWS_EDITION as EDITION;
pub use media::{Installer, inspect_installer};
pub use scripts::{
    CLIPBOARD_INSTALL_FILE, CLIPBOARD_SOURCE_FILE, FIRST_LOGON_FILE, FIRST_START_FILE, OSMOSE_LOGON_FILE,
    REMOVE_FILE, STATUS_BYTES, STATUS_FILE, clipboard_files, clipboard_helper_files, first_logon_script,
    first_logon_script_with, first_start_script,
};
pub(crate) use scripts::{SIGN_IN_FILE, SIGN_IN_SCRIPT, logon_script, say_helper};

/// Microsoft's own page for the ARM installer, which the app opens for the person.
pub const INSTALLER_PAGE: &str = "https://www.microsoft.com/software-download/windows11arm64";

/// Smaller than this is not a Windows installer, whatever it is called.
const MIN_INSTALLER_BYTES: u64 = 2_000_000_000;

/// A file the person chose, checked for what can be checked without opening it.
pub fn check_installer(path: &Path) -> Result<PathBuf, String> {
    if !path.is_file() {
        return Err(format!("{} is not there.", path.display()));
    }
    let is_iso = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("iso"));
    if !is_iso {
        return Err("Choose the Windows 11 installer, a file ending in .iso.".into());
    }
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size < MIN_INSTALLER_BYTES {
        return Err("That file is too small to be a Windows installer.".into());
    }
    Ok(path.to_path_buf())
}

/// The guest's account, named after the Mac's user: letters, digits and dashes of the short name,
/// as many as Windows takes, and never one it keeps for itself.
pub fn account_name(mac_user: &str) -> String {
    let mut name: String = mac_user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MOST_WINDOWS_NAME_CHARS)
        .collect();
    if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        name = format!("user{name}").chars().take(MOST_WINDOWS_NAME_CHARS).collect();
    }
    if WINDOWS_RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        name.push('1');
    }
    name
}

/// The Mac's user, by its short name.
pub fn mac_user() -> String {
    std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default()
}

/// What the guest says on its serial port, which the host reads from the machine's `serial.log`.
pub mod marker {
    /// Every line the guest's own scripts say begins so; the firmware's lines do not.
    pub const GUEST_SAYS: &str = "guesthouse: ";
    pub const SYSTEM_INSTALLED: &str = "guesthouse: system installed";
    pub const DRIVER_INSTALLED: &str = "guesthouse: driver installed";
    /// Followed by the code Windows gave.
    pub const DRIVER_FAILED: &str = "guesthouse: driver failed";
    pub const DISPLAY_FAILED: &str = "guesthouse: display setup failed";
    pub const FIRST_START: &str = "guesthouse: first start ok";
}

/// The label of the small disk the driver's files are on.
pub const STICK_LABEL: &str = "RUXN";

/// What the answer file is made from.
pub struct Answers<'a> {
    /// The account's name, from `account_name`.
    pub account: &'a str,
    /// The account's password, from `password::check`: letters, digits and dashes, so it needs no
    /// quoting where it is written.
    pub password: &'a str,
    pub computer_name: &'a str,
    /// The edition to install, by its name in the installer ("Windows 11 Pro").
    pub edition: &'a str,
    /// The language Setup shows its own pages in and the system is installed in, when it is
    /// known to be on the installer (`en-US`). With none, the installer's own default stands.
    pub ui_language: Option<&'a str>,
    /// The Windows time zone name (`Pacific Standard Time`), or `None` for UTC.
    pub time_zone: Option<&'a str>,
    /// Whether to include the Lean Windows specialize step in `autounattend.xml`.
    pub lean: bool,
}

/// Maps an IANA time zone name (`America/Los_Angeles`) to Windows' name through the shared table.
pub fn windows_time_zone(iana: &str) -> &'static str {
    zones::table()
        .into_iter()
        .find_map(|(zone, windows)| (zone == iana).then_some(windows))
        .unwrap_or(zones::FALLBACK)
}

/// The Mac's current time zone as Windows names it, read from `/etc/localtime`, or UTC.
pub fn host_time_zone() -> &'static str {
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| {
            let text = target.to_string_lossy();
            text.split_once("zoneinfo/").map(|(_, iana)| windows_time_zone(iana))
        })
        .unwrap_or(zones::FALLBACK)
}

/// The file on a Windows installer disc that lists the languages its Setup carries.
pub const LANGUAGES_FILE: &str = "sources/lang.ini";

/// The language Setup is to show, from the disc's `sources/lang.ini`: the first of its
/// "Available UI Languages", written as Setup writes it (`en-US`). None when the file says
/// none, or something that is not a language's name.
pub fn disc_ui_language(lang_ini: &[u8]) -> Option<String> {
    let text = if lang_ini.starts_with(&[0xff, 0xfe]) {
        let units: Vec<u16> =
            lang_ini[2..].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(lang_ini).into_owned()
    };
    let mut in_list = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_list = line.eq_ignore_ascii_case("[Available UI Languages]");
            continue;
        }
        if !in_list || line.is_empty() {
            continue;
        }
        let name = line.split('=').next().unwrap_or_default().trim();
        return language_name(name);
    }
    None
}

/// `en-us` as `en-US`: the language in small letters, the region in capitals. None for anything
/// that is not two or three letters, a dash and a region of two letters.
fn language_name(name: &str) -> Option<String> {
    let (language, region) = name.split_once('-')?;
    let letters = |part: &str, sizes: &[usize]| {
        sizes.contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphabetic())
    };
    (letters(language, &[2, 3]) && letters(region, &[2]))
        .then(|| format!("{}-{}", language.to_ascii_lowercase(), region.to_ascii_uppercase()))
}

/// The locale Setup and the installed system start with: the same as the Linux host's answer file
/// gives, which never leaves a language page or a keyboard page to be answered by hand.
const LOCALE: &str = "en-US";

/// The component that settles Setup's language and keyboard pages, as the shared answer file for
/// the Linux host has it. Its UI language is the one thing left to the installer when none is known:
/// naming one the installer does not carry makes Setup stop, and a single-language installer
/// shows no language page.
fn international_core(ui_language: Option<&str>) -> String {
    let ui = ui_language.map_or(String::new(), |language| {
        let language = escape(language);
        format!("<SetupUILanguage><UILanguage>{language}</UILanguage></SetupUILanguage><UILanguage>{language}</UILanguage>")
    });
    format!(
        r#"<component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      {ui}<InputLocale>{LOCALE}</InputLocale><SystemLocale>{LOCALE}</SystemLocale><UserLocale>{LOCALE}</UserLocale>
    </component>
    "#
    )
}

/// The component that settles OOBE's country, region and keyboard pages, matching the Linux and
/// Windows hosts' answer files.
fn oobe_international_core(ui_language: Option<&str>) -> String {
    let locale = escape(ui_language.unwrap_or(LOCALE));
    format!(
        r#"<component name="Microsoft-Windows-International-Core" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <InputLocale>{locale}</InputLocale><SystemLocale>{locale}</SystemLocale><UILanguage>{locale}</UILanguage><UserLocale>{locale}</UserLocale>
    </component>
    "#
    )
}

/// Setup's `<ProductKey>`: the generic key Microsoft publishes for the edition, from the shared
/// table (`edition_key`). It only tells Setup which edition to install, so the product key page
/// is not shown; Windows stays unactivated. An edition the table does not have gets none.
fn product_key(edition: &str) -> String {
    edition_key(edition).map_or(String::new(), |key| {
        format!("<ProductKey><Key>{key}</Key><WillShowUI>OnError</WillShowUI></ProductKey>")
    })
}

/// The most Windows takes in one of the answer file's command lines.
pub const MOST_COMMAND_CHARS: usize = 1024;

/// The answer file Windows setup reads from the disc it is given: the disk laid out for UEFI, the
/// checks for a TPM and Secure Boot waived (the machine has neither), one administrator, with the password it was given,
/// who signs in by itself, and the first logon's commands.
pub fn autounattend(answers: &Answers) -> String {
    answer_file(answers, false)
}

/// Windows Setup collects the product key, licence consent and account. The installed OS
/// needs NetKVM before OOBE, since the inbox image has no driver for our network device.
pub fn express_answers(answers: &Answers) -> String {
    answer_file(answers, true)
}

fn answer_file(answers: &Answers, express: bool) -> String {
    let (user_data, sign_in, network, ram) = if express {
        (
            "<UserData><AcceptEula>false</AcceptEula></UserData>".into(),
            String::new(),
            r#"<Path>powershell -NoProfile -Command "for ($i=0; $i -lt 15; $i++) { $d = (Get-Volume -FileSystemLabel RUXN -ErrorAction SilentlyContinue).DriveLetter; if ($d) { pnputil /add-driver ('{0}:\netkvm.inf' -f $d) /install; break }; Start-Sleep -Seconds 2 }"</Path>"#,
            "",
        )
    } else {
        let account = escape(answers.account);
        let password = escape(answers.password);
        let key = product_key(answers.edition);
        (
            format!(
                r#"<UserData>{key}<AcceptEula>true</AcceptEula><FullName>{account}</FullName><Organization>Guesthouse</Organization></UserData>"#
            ),
            format!(
                r#"      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
            <Name>{account}</Name>
            <DisplayName>{account}</DisplayName>
            <Group>Administrators</Group>
            <Password><Value>{password}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <LogonCount>2</LogonCount>
        <Username>{account}</Username>
        <Password><Value>{password}</Value><PlainText>true</PlainText></Password>
      </AutoLogon>
"#
            ),
            r#"<Path>reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path>"#,
            r#"        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>3</Order>
          <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
"#,
        )
    };
    let script = escape(&scripts::first_logon_command());
    let time_zone = escape(answers.time_zone.unwrap_or(zones::FALLBACK));
    let lean_step = if answers.lean {
        r#"
        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>3</Order>
          <Path>cmd /c for %i in (D E F G H) do if exist %i:\lean.ps1 powershell -NoProfile -ExecutionPolicy Bypass -File %i:\lean.ps1 -Data %i:\lean.json</Path>
        </RunSynchronousCommand>"#
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend">
  <settings pass="windowsPE">
    {international}<component name="Microsoft-Windows-Setup" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>1</Order>
          <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>2</Order>
          <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
{ram}      </RunSynchronous>
      <DiskConfiguration>
        <Disk wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <DiskID>0</DiskID>
          <WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
            <CreatePartition wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Order>1</Order><Type>EFI</Type><Size>260</Size></CreatePartition>
            <CreatePartition wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Order>2</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall>
        <OSImage>
          <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>
          <InstallFrom><MetaData wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State"><Key>/IMAGE/NAME</Key><Value>{edition}</Value></MetaData></InstallFrom>
        </OSImage>
      </ImageInstall>
      {user_data}
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>{computer}</ComputerName>
      <TimeZone>{time_zone}</TimeZone>
    </component>
    <component name="Microsoft-Windows-Deployment" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>1</Order>
          {network}
        </RunSynchronousCommand>
        <RunSynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>2</Order>
          <Path>bcdedit /set testsigning on</Path>
        </RunSynchronousCommand>{lean_step}
      </RunSynchronous>
    </component>
  </settings>
  <settings pass="oobeSystem">
    {oobe_international}<component name="Microsoft-Windows-Shell-Setup" processorArchitecture="arm64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
{sign_in}      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Order>1</Order>
          <CommandLine>powershell -NoProfile -ExecutionPolicy Bypass -Command "{script}"</CommandLine>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"#,
        international = international_core(answers.ui_language),
        oobe_international = oobe_international_core(answers.ui_language),
        edition = escape(answers.edition),
        computer = escape(answers.computer_name),
    )
}

#[cfg(test)]
mod tests;
