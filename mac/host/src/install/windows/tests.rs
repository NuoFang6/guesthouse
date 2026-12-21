// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use std::fs;

fn sample<'a>(edition: &'a str, ui_language: Option<&'a str>, time_zone: Option<&'a str>) -> Answers<'a> {
    Answers {
        account: "nick",
        password: "k7mn-p3xq-ab9d-w4ht",
        computer_name: "GUESTHOUSE",
        edition,
        ui_language,
        time_zone,
        lean: false,
    }
}

#[test]
fn the_account_is_the_macs_user_made_fit_for_windows() {
    assert_eq!(account_name("nick"), "nick");
    assert_eq!(account_name("Pat O'Brien"), "PatOBrien");
    assert_eq!(account_name("1abc"), "user1abc");
    assert_eq!(account_name(""), "user");
    assert_eq!(account_name("administrator"), "administrator1");
    assert_eq!(account_name("Guest"), "Guest1");
    // The shared list is the rule now: it has the setup-made names, and not "admin".
    assert_eq!(account_name("defaultuser0"), "defaultuser01");
    assert_eq!(account_name("admin"), "admin");
    assert_eq!(account_name("a-very-long-short-name-indeed").len(), MOST_WINDOWS_NAME_CHARS);
}

#[test]
fn the_answers_name_the_account_with_its_password_and_trust_the_public_certificate() {
    let text = autounattend(&sample("Windows 11 Pro", None, None));
    assert!(text.contains("<Name>nick</Name>"));
    assert!(text.contains("<DisplayName>nick</DisplayName>"));
    assert!(text.contains("<Username>nick</Username>"));
    // The password, said plainly, twice: the account and the automatic sign-in.
    assert_eq!(
        text.matches("<Password><Value>k7mn-p3xq-ab9d-w4ht</Value><PlainText>true</PlainText></Password>")
            .count(),
        2
    );
    // The driver is installed by its setup program, silently; trusting a test-signed package's
    // certificate and turning test signing on are the setup's own, so nothing here does either.
    let script = first_logon_script();
    assert!(script.contains(r#"("{0}:\guesthouse-guest-setup.exe" -f $d) -ArgumentList '--silent' -Wait"#));
    assert!(!script.contains("certutil") && !script.contains("testsigning") && !script.contains(".cer"));
    // The driver counts as installed only when Windows' driver store has it, after the package's
    // script and before the guest says so.
    let store = script.find("DriverStore\\FileRepository").expect("driver store check");
    assert!(script.contains("-Filter 'ruxnwddm-full.inf_*'") && script.contains("driver failed 0xnostore"));
    assert!(
        script.find("guesthouse-guest-setup.exe").unwrap() < store
            && store < script.find(marker::DRIVER_INSTALLED).unwrap()
    );
    assert!(!script.contains("wddm.ps1") && !script.contains("pfx"));
    assert!(text.contains("BypassTPMCheck") && text.contains("BypassSecureBootCheck"));
    assert!(text.contains("<Value>Windows 11 Pro</Value>"));
    assert!(text.contains(r#"processorArchitecture="arm64""#));
    // The driver comes from the stick by its label, and each outcome is written to GHSTAT.TXT.
    assert!(text.contains("Get-Volume -FileSystemLabel RUXN"));
    assert!(text.contains(marker::DRIVER_FAILED), "no stick is said from the answer file itself");
    assert!(script.contains(STATUS_FILE));
    for line in [marker::SYSTEM_INSTALLED, marker::DRIVER_INSTALLED, marker::DRIVER_FAILED] {
        assert!(script.contains(line), "{line}");
    }
}

#[test]
fn what_a_person_types_cannot_break_the_answers_out_of_their_place() {
    let answers = Answers {
        account: "a<b>&\"c",
        password: "x",
        computer_name: "X",
        edition: "E",
        ui_language: None,
        time_zone: None,
        lean: false,
    };
    let text = autounattend(&answers);
    assert!(text.contains("<Name>a&lt;b&gt;&amp;&quot;c</Name>"));
    assert!(!text.contains("a<b>"));

    let mut lean_answers = sample("Windows 11 Pro", None, None);
    assert!(!autounattend(&lean_answers).contains("lean.ps1"));
    lean_answers.lean = true;
    let lean_xml = autounattend(&lean_answers);
    assert!(lean_xml.contains("lean.ps1") && lean_xml.contains("<Order>3</Order>"));
}

#[test]
fn only_a_big_iso_is_taken_as_the_installer() {
    let dir = std::env::temp_dir().join(format!("gh-win-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    assert!(check_installer(&dir.join("nothing.iso")).unwrap_err().contains("not there"));
    let text = dir.join("notes.txt");
    fs::write(&text, "x").unwrap();
    assert!(check_installer(&text).unwrap_err().contains(".iso"));
    let small = dir.join("small.ISO");
    fs::write(&small, "x").unwrap();
    assert!(check_installer(&small).unwrap_err().contains("too small"));
    let big = dir.join("Win11_arm64.iso");
    let file = fs::File::create(&big).unwrap();
    file.set_len(MIN_INSTALLER_BYTES + 1).unwrap();
    assert_eq!(check_installer(&big).unwrap(), big);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_second_start_saves_our_display_alone_and_reports_ready() {
    let text = autounattend(&sample("E", None, None));
    let logon = first_logon_script();
    assert!(
        logon.contains(FIRST_START_FILE)
            && logon.contains(r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Run")
    );
    assert!(!logon.contains("first start ok"), "first start is reported after reboot, not before");
    assert!(!text.contains("first start ok"));
    let first = first_start_script();
    assert!(first.contains("SetDisplayConfig"));
    assert!(first.contains("VEN_1AF4&DEV_10F1"));
    assert!(!first.contains("VEN_106B"));
    assert!(first.contains("SDC_SAVE_TO_DATABASE"));
    assert!(first.contains(STATUS_FILE));
    let success = first.find(marker::FIRST_START).unwrap();
    let failed = first.find(marker::DISPLAY_FAILED).unwrap();
    assert!(first[failed..success].contains("exit 1"));
    assert!(first[success..].contains("Remove-ItemProperty"));
    assert!(logon.contains("if (-not (Test-Path"));
    assert!(
        !logon.contains("New-Item -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run' -Force")
    );
}

#[test]
fn setup_gets_the_generic_key_of_the_edition_so_the_product_key_page_is_not_shown() {
    let pro = autounattend(&sample("Windows 11 Pro", None, None));
    assert!(pro.contains(
        "<UserData><ProductKey><Key>W269N-WFGWX-YVC9B-4J6C9-T83GX</Key><WillShowUI>OnError</WillShowUI></ProductKey><AcceptEula>true</AcceptEula><FullName>nick</FullName><Organization>Guesthouse</Organization></UserData>"
    ));
    let pro_n = autounattend(&sample("Windows 11 Pro N", None, None));
    assert!(pro_n.contains("<Key>MH37W-N47XK-V7XM9-C7227-GCQG9</Key>"));
    let other = autounattend(&sample("Windows 11 Home", None, None));
    assert!(!other.contains("<ProductKey>") && other.contains("<UserData><AcceptEula>"));
}

#[test]
fn setup_and_oobe_get_locale_bypass_nro_and_time_zone_so_no_page_waits_for_a_person() {
    let text = autounattend(&sample("E", None, Some("Pacific Standard Time")));
    let pe = text.split(r#"<settings pass="specialize">"#).next().unwrap();
    let international = pe.find("Microsoft-Windows-International-Core-WinPE").expect("winpe locale");
    assert!(international < pe.find("Microsoft-Windows-Setup").unwrap());
    assert!(pe.contains(
        "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UserLocale>en-US</UserLocale>"
    ));
    // No UILanguage in windowsPE when the disc did not name one.
    assert!(!pe.contains("<UILanguage>") && !pe.contains("<SetupUILanguage>"));

    // specialize: BypassNRO, TimeZone, and test signing, which must be on one start before the
    // first logon installs the driver.
    assert!(text.contains("BypassNRO /t REG_DWORD /d 1 /f"));
    let specialize = text.split(r#"<settings pass="specialize">"#).nth(1).unwrap();
    let specialize = specialize.split("</settings>").next().unwrap();
    assert!(specialize.contains("<Path>bcdedit /set testsigning on</Path>"));
    assert!(text.contains("<TimeZone>Pacific Standard Time</TimeZone>"));

    // oobeSystem: International-Core and HideLocalAccountScreen.
    let oobe = text.split(r#"<settings pass="oobeSystem">"#).nth(1).unwrap();
    assert!(oobe.contains(r#"name="Microsoft-Windows-International-Core""#));
    assert!(oobe.contains("<UILanguage>en-US</UILanguage>"));
    assert!(oobe.contains("<HideLocalAccountScreen>true</HideLocalAccountScreen>"));

    let named = autounattend(&sample("E", Some("de-DE"), None));
    assert!(named.contains(
        "<SetupUILanguage><UILanguage>de-DE</UILanguage></SetupUILanguage><UILanguage>de-DE</UILanguage>"
    ));
    let named_oobe = named.split(r#"<settings pass="oobeSystem">"#).nth(1).unwrap();
    assert!(named_oobe.contains("<UILanguage>de-DE</UILanguage>"));
}

#[test]
fn iana_time_zones_map_through_the_shared_table() {
    assert_eq!(windows_time_zone("America/Los_Angeles"), "Pacific Standard Time");
    assert_eq!(windows_time_zone("Unknown/Nowhere"), "UTC");
}

#[test]
fn setups_language_is_the_first_the_disc_lists_written_as_setup_writes_it() {
    let english =
        b"\r\n[Available UI Languages]\r\nen-us = 3\r\n\r\n[Fallback Languages]\r\nen-us = en-us\r\n";
    assert_eq!(disc_ui_language(english).as_deref(), Some("en-US"));
    let two = b"[Fallback Languages]\nfr-fr = fr-fr\n[Available UI Languages]\nde-de = 3\nfr-fr = 3\n";
    assert_eq!(disc_ui_language(two).as_deref(), Some("de-DE"));
    let utf16: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain("[Available UI Languages]\r\nja-jp = 3\r\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(disc_ui_language(&utf16).as_deref(), Some("ja-JP"));
}

#[test]
fn no_language_is_named_when_the_disc_does_not_say_one_plainly() {
    assert_eq!(disc_ui_language(b""), None);
    assert_eq!(disc_ui_language(b"[Fallback Languages]\nen-us = en-us\n"), None);
    assert_eq!(disc_ui_language(b"[Available UI Languages]\nenglish = 3\n"), None);
    assert_eq!(disc_ui_language(b"[Available UI Languages]\nen-us</UILanguage> = 3\n"), None);
}

#[test]
fn the_boot_partition_is_formatted_so_setup_can_put_the_boot_files_on_it() {
    let text = autounattend(&sample("Windows 11 Pro", None, None));
    assert!(text.contains("<PartitionID>1</PartitionID><Format>FAT32</Format>"));
    assert!(text.contains("<PartitionID>3</PartitionID><Format>NTFS</Format>"));
}

#[test]
fn the_first_logon_command_fits_in_what_windows_takes_and_avoids_char_plus_string() {
    // (Get-Volume).DriveLetter is [System.Char] in PowerShell; `$d + ':\...'` throws a type
    // conversion error and skips the script entirely.
    let text = autounattend(&sample("Windows 11 Pro", None, None));
    for command in text.split("<CommandLine>").skip(1) {
        let command = command.split("</CommandLine>").next().unwrap();
        let unescaped =
            command.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"");
        assert!(
            unescaped.chars().count() <= MOST_COMMAND_CHARS,
            "{} characters: {unescaped}",
            unescaped.chars().count()
        );
        assert!(!unescaped.contains("$d + '"), "must not add string to [char] DriveLetter: {unescaped}");
    }
    assert!(text.contains(FIRST_LOGON_FILE));
    assert!(text.contains("-FileSystemLabel RUXN"));
    let script = first_logon_script();
    assert!(script.contains(marker::DRIVER_INSTALLED));
    assert!(script.contains("foreach ($name in 'netkvm.inf')") && script.contains("pnputil /add-driver"));
}

/// The first logon installs virtio-win's drivers and the clipboard's helper only once the graphics
/// driver is in the store, and before it says it is done and restarts. Neither can fail it. The
/// serial driver and the helper go in through their update entries, whose result lines it passes
/// on, so the Mac records both as in.
#[test]
fn the_first_logon_installs_the_serial_driver_and_the_clipboard_helper_before_it_restarts() {
    use crate::driver_update::carrier::{CLIPBOARD_HELPER, VIRTIO_SERIAL};
    let script = first_logon_script();
    let at = |what: &str| script.find(what).unwrap_or_else(|| panic!("{what} is not in the script"));
    let store_checked = at("0xnostore");
    let drivers = at("pnputil /add-driver $virtioInf");
    let entries = at(&format!("foreach ($name in '{}', '{}')", VIRTIO_SERIAL.file, CLIPBOARD_HELPER.file));
    let done = at(&format!("Say $d '{}'", marker::DRIVER_INSTALLED));
    assert!(store_checked < drivers && drivers < entries && entries < done && done < at("shutdown /r"));
    let run = at("-File ('{0}:\\{1}' -f $d, $name) -Drive $d 2>$null");
    assert!(entries < run && run < done);
    assert!(script[run..done].contains("Where-Object { $_.StartsWith('guesthouse: ') }"));
    assert!(script[run..done].contains("if ($said) { Say $d $said }"));
    assert!(
        !script[entries..at("$path = Join-Path $env:LOCALAPPDATA")].contains("exit"),
        "the entries cannot end the first logon"
    );
    let names: Vec<&str> = clipboard_files().iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            CLIPBOARD_SOURCE_FILE,
            CLIPBOARD_INSTALL_FILE,
            REMOVE_FILE,
            OSMOSE_LOGON_FILE,
            VIRTIO_SERIAL.file,
            CLIPBOARD_HELPER.file
        ]
    );
}

/// The helper speaks to the port the Mac's QEMU line names, with the core's limit, and its install
/// script compiles the source it is put beside on the stick and starts it at every sign-in.
#[test]
fn the_clipboard_helper_matches_the_mac_s_port_and_limits_and_is_installed_for_every_sign_in() {
    let files = clipboard_helper_files();
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, [CLIPBOARD_SOURCE_FILE, CLIPBOARD_INSTALL_FILE, REMOVE_FILE, OSMOSE_LOGON_FILE]);
    let (source, install) = (files[0].1, files[1].1);
    let port = format!(r#"@"\\.\Global\{}""#, crate::clipboard::PORT_NAME);
    assert!(source.contains(&port), "the helper opens {port}");
    assert_eq!(guesthouse_clipboard_core::MOST_CLIPBOARD_TEXT, 1 << 20);
    assert!(source.contains("MostTextBytes = 1 << 20;"));
    assert!(source.contains("AddClipboardFormatListener") && source.contains("TextDataFormat.UnicodeText"));
    let hello = guesthouse_clipboard_core::wire::extended_hello();
    // A cold open and an idle probe advertise exactly the same formats.
    let prefix = r#"{"hello":2,"#;
    let kinds = serde_json::to_string(hello.strip_prefix(prefix).unwrap()).unwrap();
    assert!(source.contains(&format!("const string Kinds = {kinds};")));
    for (name, header) in [("Hello", prefix), ("Start", r#"{"hello":2,"start":true,"#)] {
        let quoted = serde_json::to_string(header).unwrap();
        assert!(source.contains(&format!("{name} = Encoding.ASCII.GetBytes({quoted} + Kinds)")));
    }
    assert!(install.contains("Microsoft.CSharp.dll"));
    assert!(source.contains("class OverlappedPort"));
    assert!(source.contains("ErrorPipeNotConnected = 233"));
    assert!(!source.contains("new FileStream("));
    assert_eq!(crate::clipboard::MOST_DATA, 64 << 20);
    assert!(source.contains("Limit = 64 << 20;") && source.contains("class FileTree"));
    assert!(install.contains(&format!("Join-Path $PSScriptRoot '{CLIPBOARD_SOURCE_FILE}'")));
    assert!(install.contains(r"HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run"));
    assert!(install.contains("-OutputType WindowsApplication"));
    // C# 5 is all the compiler that comes with Windows speaks: no `$"..."` or `?.`.
    // A reserved device name such as "CONOUT$" ends in a literal dollar sign.
    assert!(
        !source
            .match_indices("$\"")
            .any(|(i, _)| { source[..i].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric()) })
    );
    assert!(!source.contains("?."));
}

#[test]
fn the_first_logon_keeps_the_display_on_so_a_power_button_press_is_not_spent_waking_it() {
    let script = first_logon_script();
    assert!(script.contains("powercfg /change monitor-timeout-ac 0"));
    assert!(script.contains("powercfg /change monitor-timeout-dc 0"));
    assert!(script.find("monitor-timeout").unwrap() < script.find("guesthouse-guest-setup.exe").unwrap());
}

#[test]
fn automatic_sign_in_ends_after_the_first_desktop_unless_automation_opts_in() {
    assert!(autounattend(&sample(EDITION, None, None)).contains("<LogonCount>2</LogonCount>"));
    let logon = first_logon_script();
    let before = |text: &str, a: &str, b: &str| assert!(text.find(a).unwrap() < text.find(b).unwrap());
    before(&logon, SIGN_IN_FILE, "guesthouse-guest-setup.exe");
    before(&logon, "0xlogon", "shutdown /r");
    assert!(!logon.contains("-Keep"));
    assert!(logon_script(Default::default(), false, true).contains(r#"guesthouse-logon.ps1" -f $d) -Keep"#));
    assert!(!logon_script(Default::default(), true, false).contains(SIGN_IN_FILE));
    before(SIGN_IN_SCRIPT, "AutoLogonCount -Value 1", "Move-LeftPassword $key");
    before(SIGN_IN_SCRIPT, "Move-LeftPassword $key", "Register-ScheduledTask");
    before(SIGN_IN_SCRIPT, "-User SYSTEM", "if ($Keep) { Remove-ItemProperty");
    before(&first_start_script(), "guesthouse: first start ok' -Required", "-Name GuesthouseFirstStart");
    before(SIGN_IN_SCRIPT, "-notcontains 'GuesthouseFirstStart'", "finally { Stop-SetupLogon }");
    before(SIGN_IN_SCRIPT, "finally { Stop-SetupLogon }", "Unregister-ScheduledTask");
    for expected in [
        "if ($FinishSid) {\n    if (!$Keep)",
        "-AtLogOn -User $user.Name",
        "-lt 150",
        "AutoAdminLogon -Value '0'",
        "'DefaultPassword','AutoLogonCount','DefaultUserName','DefaultDomainName'",
        "Save-LogonSecret -Clear",
        "LsaStorePrivateData(policy, ref key, IntPtr.Zero)",
        r"Panther\unattend.xml",
    ] {
        assert!(SIGN_IN_SCRIPT.contains(expected), "{expected}");
    }
}

#[test]
fn the_first_logon_and_a_driver_update_turn_fast_startup_off_so_the_start_time_task_runs() {
    let power = r"Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Power' -Name HiberbootEnabled -Value 0";
    assert!(first_logon_script().contains(power));
    assert!(crate::driver_update::windows_task::graphics_driver_script("0.3.208").contains(power));
}

#[test]
fn the_first_logon_registers_the_start_time_task_before_the_driver_and_the_first_start_says_its_version() {
    use crate::driver_update::{report, windows_task};
    let logon = first_logon_script();
    let register = logon
        .find(&format!(r#"-File ("{{0}}:\{}" -f $d) -Register"#, windows_task::START_TASK_FILE))
        .expect("the task is registered from the stick");
    assert!(
        register < logon.find("guesthouse-guest-setup.exe").unwrap(),
        "a failed driver still leaves the task"
    );
    let start = first_start_script();
    assert!(start.contains("function Get-GuesthouseDriverVersion"));
    let version = start.find(&format!("'{} '", report::version_line_start())).unwrap();
    assert!(version < start.find(marker::FIRST_START).unwrap(), "said before the install stops listening");
}

fn specialize_orders(xml: &str) -> Vec<&str> {
    let specialize = xml.split("pass=\"specialize\"").nth(1).unwrap().split("</settings>").next().unwrap();
    specialize.split("<Order>").skip(1).map(|part| part.split("</Order>").next().unwrap()).collect()
}

#[test]
fn express_leaves_the_licence_and_credentials_to_windows_and_stages_network_and_bypass_nro() {
    let xml = express_answers(&sample(EDITION, Some("de-DE"), None));
    assert!(xml.contains("<AcceptEula>false</AcceptEula>"));
    assert!(xml.contains("<Value>Windows 11 Pro</Value>"));
    for forbidden in ["nick", "k7mn", "ProductKey", "<UserAccounts>", "<AutoLogon>", "<OOBE>", "HideEULAPage"]
    {
        assert!(!xml.contains(forbidden), "{forbidden}");
    }
    let specialize = xml.split("pass=\"specialize\"").nth(1).unwrap().split("</settings>").next().unwrap();
    assert!(!specialize.contains("netkvm.inf"));
    assert!(specialize.contains("BypassNRO /t REG_DWORD /d 1 /f"));
    assert_eq!(specialize_orders(&xml), ["1", "2"]);

    let mut lean = sample("", Some("de-DE"), None);
    lean.lean = true;
    let lean_xml = express_answers(&lean);
    assert!(!lean_xml.contains("<InstallFrom>"));
    assert!(lean_xml.contains("<InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>"));
    assert_eq!(specialize_orders(&lean_xml), ["1", "2", "3"]);
    assert!(lean_xml.contains("<Order>1</Order>\n          <Path>reg add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path>"));
    assert!(lean_xml.contains("<Order>3</Order>") && lean_xml.contains("lean.ps1"));

    let logon = logon_script(Default::default(), true, false);
    assert!(!logon.contains("AutoLogonCount"));
    assert!(logon.contains("netkvm.inf") && logon.contains("pnputil /add-driver"));
    assert!(logon.contains("Get-ScheduledTask -TaskName GuesthouseStart"));
    assert!(first_start_script().contains("guesthouse: network ready"));
}

#[test]
fn osmose_comes_only_from_the_app_bundle_for_both_executables() {
    let dir = std::env::temp_dir().join(format!("gh-osmose-{}", std::process::id()));
    let contents = dir.join("Guesthouse.app/Contents");
    let file = contents.join("Resources/GuesthouseOsmose.exe");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"MZ").unwrap();
    for exe in ["Helpers/guesthouse-agent", "MacOS/Guesthouse"] {
        assert_eq!(osmose_in(&contents.join(exe)), Some(file.clone()));
    }
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &file).unwrap();
    assert!(osmose_in(&contents.join("Helpers/guesthouse-agent")).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_mac_remover_delegates_graphics_and_only_removes_driver_trust_on_request() {
    let files = clipboard_helper_files();
    let remove = files.iter().find(|f| f.0 == REMOVE_FILE).unwrap().1;
    assert!(files[1].1.contains("Join-Path $folder 'guesthouse-remove.ps1'"));
    for name in [
        "GuesthouseStart",
        "GuesthouseAgentRestart",
        "GuesthouseAgent",
        "Guesthouse Osmose",
        "Guesthouse Clipboard Resume",
        "guesthouse-osmose-logon.ps1",
        "Guesthouse Display Resize",
        "gpupv-share",
        "GuesthouseClipboard",
        "GuesthouseFirstStart",
        "Guesthouse-OpenSSH-In",
        "DisabledRules",
        "Reset-PortClass",
        "--uninstall",
        "--silent",
        "media.ps1",
        "ruxn-driver.cer",
        "TrustedPublisher",
        "Thumbprint",
        "testsigning off",
        "#Requires -RunAsAdministrator",
        "Kept",
        "Removed",
    ] {
        assert!(remove.contains(name), "{name}");
    }
    assert!(
        remove.find("if ($RemoveCertificate -and $thumb)").unwrap()
            < remove.find("Cert:\\LocalMachine").unwrap()
    );
    assert!(remove.find("if ($DisableTestSigning)").unwrap() < remove.find("bcdedit.exe").unwrap());
    assert!(!remove.contains("-Recurse"));
    assert!(!remove.contains("Subject -like"));
    assert!(!remove.contains("AutoAdminLogon"));
}
