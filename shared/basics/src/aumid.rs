//! Strict validation of Windows packaged (Store) Application User Model IDs (`aumid:...`).
//!
//! Enforces Microsoft's PackageFamilyName (`ST_PackageName` + Crockford Base32 `PublisherId`)
//! and MSIX `ST_ApplicationId` (`ST_AsciiWindowsId`) rules identically on host and guest.
//! Validated identifiers remain opaque and can never contain path separators, whitespace,
//! URL syntax, or shell argument characters.

pub const AUMID_PREFIX: &str = "aumid:";
/// Length of a Windows package `PublisherId` (Crockford Base32 of the publisher hash).
const PUBLISHER_LEN: usize = 13;

/// Legacy DOS device names prohibited as dot-separated segments by both `ST_PackageName`
/// and `ST_ApplicationId`.
fn is_reserved_device_name(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    match bytes.len() {
        3 => {
            segment.eq_ignore_ascii_case("CON")
                || segment.eq_ignore_ascii_case("PRN")
                || segment.eq_ignore_ascii_case("AUX")
                || segment.eq_ignore_ascii_case("NUL")
        }
        4 => {
            let (prefix, last) = bytes.split_at(3);
            matches!(last[0], b'1'..=b'9')
                && (prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
        }
        _ => false,
    }
}

/// Validates a Windows package name (`ST_PackageName` / `Identity/@Name`):
/// 3..=50 ASCII bytes from `[A-Za-z0-9.-]`, never ending with `.`, with no dot-separated
/// segment equal to a reserved device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`,
/// `LPT1`..`LPT9`) or starting with `xn--` (ASCII case-insensitive).
fn is_package_name(name: &str) -> bool {
    if !(3..=50).contains(&name.len())
        || name.ends_with('.')
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return false;
    }
    name.split('.').all(|seg| {
        !is_reserved_device_name(seg)
            && !seg.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("xn--"))
    })
}

/// Validates a 13-character Crockford Base32 `PublisherId` (`[0-9A-Za-z]` without I/L/O/U).
fn is_publisher_id(publisher: &str) -> bool {
    publisher.len() == PUBLISHER_LEN
        && publisher.bytes().all(|b| {
            b.is_ascii_alphanumeric() && !matches!(b.to_ascii_lowercase(), b'i' | b'l' | b'o' | b'u')
        })
}

/// Validates an MSIX `ST_ApplicationId` (`ST_AsciiWindowsId`, 1..=64 bytes):
/// dot-separated segments matching `([A-Za-z][A-Za-z0-9]*)(\.[A-Za-z][A-Za-z0-9]*)*`,
/// with no segment equal to a reserved Windows device name.
fn is_application_id(app: &str) -> bool {
    if !(1..=64).contains(&app.len()) {
        return false;
    }
    app.split('.').all(|seg| {
        let mut bytes = seg.bytes();
        bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
            && bytes.all(|b| b.is_ascii_alphanumeric())
            && !is_reserved_device_name(seg)
    })
}

/// Whether `aumid` is a valid Windows packaged Application User Model ID:
/// `<PackageName>_<PublisherId>!<ApplicationId>`.
pub fn is_packaged_aumid(aumid: &str) -> bool {
    let Some((family, app)) = aumid.split_once('!') else {
        return false;
    };
    let Some((name, publisher)) = family.split_once('_') else {
        return false;
    };
    is_package_name(name) && is_publisher_id(publisher) && is_application_id(app)
}

/// Whether `id` starts with the `aumid:` prefix (in any ASCII case).
pub fn has_aumid_prefix(id: &str) -> bool {
    id.get(..AUMID_PREFIX.len()).is_some_and(|start| start.eq_ignore_ascii_case(AUMID_PREFIX))
}

/// Whether `id` is an `aumid:<PackageFamilyName>!<ApplicationId>` menu identifier.
pub fn is_packaged_id(id: &str) -> bool {
    id.strip_prefix(AUMID_PREFIX).is_some_and(is_packaged_aumid)
}

/// What the Windows shell starts a packaged program by, from the `aumid:...` id `apps` gave it.
pub fn packaged_shell_path(id: &str) -> Option<String> {
    let aumid = id.strip_prefix(AUMID_PREFIX).filter(|aumid| is_packaged_aumid(aumid))?;
    Some(format!("shell:AppsFolder\\{aumid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_AUMIDS: &[&str] = &[
        "Contoso.Editor_8wekyb3d8bbwe!App",
        "Contoso..Editor_8wekyb3d8bbwe!App",
        ".Contoso_8wekyb3d8bbwe!App",
        "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App",
        "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
        "My-App.1_0123456789abc!App1.Main2",
        "CON-App.NUL1_8wekyb3d8bbwe!App.COM0",
        "a-b_0123456789abc!a",
    ];

    const INVALID_AUMIDS: &[&str] = &[
        "",
        "Contoso.Editor_8wekyb3d8bbwe",
        "Contoso.Editor_8wekyb3d8bbwe!",
        "Contoso.Editor_8wekyb3d8bbwe!App!Extra",
        "ab_8wekyb3d8bbwe!App",
        "Contoso_Extra_8wekyb3d8bbwe!App",
        "Contoso.Editor_8wekyb3d8bbw!App",
        "Contoso.Editor_8wekyb3d8bbwee!App",
        "Contoso.Editor_8wekyb3d8bbwi!App",
        "Contoso.Editor_8wekyb3d8bbwl!App",
        "Contoso.Editor_8wekyb3d8bbwo!App",
        "Contoso.Editor_8wekyb3d8bbwu!App",
        "Contoso.Editor_.............!App",
        "Contoso._8wekyb3d8bbwe!App",
        "..._8wekyb3d8bbwe!App",
        // Reserved Windows device names and punycode prefixes in PackageName.
        "NUL_8wekyb3d8bbwe!App",
        "nul_8wekyb3d8bbwe!App",
        "CON_8wekyb3d8bbwe!App",
        "PRN_8wekyb3d8bbwe!App",
        "AUX_8wekyb3d8bbwe!App",
        "COM1_8wekyb3d8bbwe!App",
        "com9_8wekyb3d8bbwe!App",
        "LPT1_8wekyb3d8bbwe!App",
        "lpt9_8wekyb3d8bbwe!App",
        "NUL.Editor_8wekyb3d8bbwe!App",
        "Contoso.NUL_8wekyb3d8bbwe!App",
        "Contoso.CON.Editor_8wekyb3d8bbwe!App",
        "xn--punycode_8wekyb3d8bbwe!App",
        "Contoso.XN--test_8wekyb3d8bbwe!App",
        // Invalid MSIX ST_ApplicationId forms.
        "Contoso.Editor_8wekyb3d8bbwe!A.123",
        "Contoso.Editor_8wekyb3d8bbwe!1App",
        "Contoso.Editor_8wekyb3d8bbwe!App_1",
        "Contoso.Editor_8wekyb3d8bbwe!App-1",
        "Contoso.Editor_8wekyb3d8bbwe!.App",
        "Contoso.Editor_8wekyb3d8bbwe!App.",
        "Contoso.Editor_8wekyb3d8bbwe!App..x",
        "Contoso.Editor_8wekyb3d8bbwe!NUL",
        "Contoso.Editor_8wekyb3d8bbwe!App.COM1",
        "Contoso.Editor_8wekyb3d8bbwe!LPT9.Main",
        // Path, argument, URL, colon, and control-character injections.
        "Contoso.Editor_8wekyb3d8bbwe!App /c calc",
        "Contoso.Editor_8wekyb3d8bbwe!App\\evil",
        "Contoso.Editor_8wekyb3d8bbwe!App/evil",
        "Contoso.Editor_8wekyb3d8bbwe!App:extra",
        "Contoso.Editor_8wekyb3d8bbwe!App?q=1",
        "http://evil.example_8wekyb3d8bbwe!App",
        "C:\\Windows\\cmd.exe",
        "Contoso.Editor_8wekyb3d8bbwe!App\0",
        "Contoso.Editor_8wekyb3d8bbwe!App\n",
    ];

    #[test]
    fn packaged_aumid_matches_microsoft_family_and_msix_application_id_rules() {
        for good in VALID_AUMIDS {
            assert!(is_packaged_aumid(good), "expected valid: {good}");
            let id = format!("{AUMID_PREFIX}{good}");
            assert!(is_packaged_id(&id), "expected valid id: {id}");
            assert_eq!(
                packaged_shell_path(&id).as_deref(),
                Some(format!("shell:AppsFolder\\{good}").as_str())
            );
        }
        let max_name = format!("{}_8wekyb3d8bbwe!{}", "a".repeat(50), "A".repeat(64));
        assert!(is_packaged_aumid(&max_name));

        for bad in INVALID_AUMIDS {
            assert!(!is_packaged_aumid(bad), "expected invalid: {bad}");
            let id = format!("{AUMID_PREFIX}{bad}");
            assert!(!is_packaged_id(&id), "expected invalid id: {id}");
            assert_eq!(packaged_shell_path(&id), None);
        }
        let too_long_name = format!("{}_8wekyb3d8bbwe!App", "a".repeat(51));
        assert!(!is_packaged_aumid(&too_long_name));
        let too_long_app = format!("Contoso.Editor_8wekyb3d8bbwe!{}", "a".repeat(65));
        assert!(!is_packaged_aumid(&too_long_app));

        assert!(!is_packaged_id("AUMID:Contoso.Editor_8wekyb3d8bbwe!App"));
        assert!(!is_packaged_id("Tools/aumid:Contoso.Editor_8wekyb3d8bbwe!App"));
        assert_eq!(packaged_shell_path("AUMID:Contoso.Editor_8wekyb3d8bbwe!App"), None);
        assert!(has_aumid_prefix("AUMID:anything"));
        assert!(!has_aumid_prefix("Tools/Editor"));
    }
}
