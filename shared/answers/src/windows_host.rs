//! The Windows host's answer-file pieces, as they were in `host-windows`:
//!
//! - [`answer_file`], a Windows guest's `unattend.xml` for the oobeSystem pass, on an image applied
//!   offline with DISM, so no partitions, edition, key or time zone;
//! - [`escape`], its XML escape, which leaves the apostrophe as it is;
//! - [`ubuntu`], the line an Ubuntu guest's `install.sh` makes its administrator from.
//!
//! An Ubuntu guest's `user-data` and `meta-data` are files of the host's own that go on its files
//! disk as they are, so they stay in `host-windows` with the guest's scripts.

pub mod ubuntu;

const COMPONENT: &str = r#"processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS""#;

/// The language of an image that doesn't say which it has.
pub const DEFAULT_LANGUAGE: &str = "en-US";

/// The languages of Windows' images whose keyboard has no Latin letters.
const WITHOUT_LATIN_LETTERS: [&str; 7] = ["ar", "bg", "el", "he", "ru", "th", "uk"];

/// The keyboards of a guest in `language`, the first of which it starts with. The password that the host makes has Latin
/// letters, and is typed at the first sign-in, so there is one that has them.
fn keyboards(language: &str) -> String {
    let mut parts = language.split('-');
    let has_none = parts.next().is_some_and(|name| WITHOUT_LATIN_LETTERS.contains(&name))
        || parts.next() == Some("Cyrl");
    if has_none { format!("{DEFAULT_LANGUAGE};{language}") } else { language.to_owned() }
}

/// An answer file for the oobeSystem pass: every first-start question skipped, and one local administrator.
/// `language` is the image's, such as `de-DE`, and the keyboard and the formats are that one's too,
/// with the US one before it where that has no Latin letters. Windows stops and asks if it's named a language that it
/// doesn't have.
pub fn answer_file(user: &str, password: &str, language: &str) -> String {
    let (user, password, language) = (escape(user), escape(password), escape(language));
    let keyboards = keyboards(&language);
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" {COMPONENT}>
      <InputLocale>{keyboards}</InputLocale><SystemLocale>{language}</SystemLocale><UILanguage>{language}</UILanguage><UserLocale>{language}</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" {COMPONENT}>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{user}</Name>
            <Group>Administrators</Group>
            <Password><Value>{password}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
    </component>
  </settings>
</unattend>
"#
    )
}

/// The text as it goes inside an XML element or attribute's double quotes. The apostrophe stays as
/// it is.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
#[path = "windows_host/tests.rs"]
mod tests;
