//! A Windows guest's `autounattend.xml` on the Linux host: Setup from a disc, which partitions the
//! disk, picks the edition by its image's name and its key, names the host's time zone, runs the
//! answer disc's `SetupComplete.cmd`, and makes one administrator who signs in by itself.

use super::editions::{WINDOWS_EDITION, edition_key};
use super::xml_text;

/// The template, as `guest/windows/autounattend.xml` holds it. The host reads its own copy from the program
/// folder when it installs.
pub const TEMPLATE: &str = include_str!("../../../../guest/windows/autounattend.xml");

/// Where the template takes the account's password, and its name. The guest's own scripts name the
/// account by the same mark.
pub const PASSWORD_MARK: &str = "@PASSWORD@";
pub const USER_MARK: &str = "@USER@";

const WINPE_SETUP_UI: &str = "<SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>";
const LOCALES_LINE: &str = "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>";

/// The answer file from `template`, for a host whose zone Windows names `zone_name`, making this
/// account, keeping the template's default `en-US` UI language.
pub fn fill(template: &str, zone_name: &str, user: &str, password: &str, edition: Option<&str>) -> String {
    fill_with_language(template, zone_name, user, password, edition, Some("en-US"))
}

/// The answer file from `template` with `ui_language` from the disc's `sources/lang.ini`.
///
/// Naming a UI language the installer disc does not carry makes Windows Setup stop on its language
/// page. When `ui_language` is `Some(lang)`, Setup's UI language and OOBE's locale take `lang`.
/// When `None`, the `windowsPE` UI language tags are omitted so Setup keeps the disc's own default,
/// while OOBE keeps `en-US`.
pub fn fill_with_language(
    template: &str,
    zone_name: &str,
    user: &str,
    password: &str,
    edition: Option<&str>,
    ui_language: Option<&str>,
) -> String {
    let edition = edition.unwrap_or(WINDOWS_EDITION);
    let key = edition_key(edition).map_or(String::new(), |key| {
        format!("<ProductKey><Key>{key}</Key><WillShowUI>OnError</WillShowUI></ProductKey>")
    });
    let with_lang = apply_ui_language(template, ui_language);
    let filled = with_lang
        .replace("<TimeZone>UTC<", &format!("<TimeZone>{zone_name}<"))
        .replace("@EDITION@", &xml_text(edition))
        .replace("@PRODUCT_KEY@", &key);
    filled.replace(USER_MARK, &xml_text(user)).replace(PASSWORD_MARK, &xml_text(password))
}

fn apply_ui_language(template: &str, ui_language: Option<&str>) -> String {
    match ui_language {
        Some("en-US") => template.to_owned(),
        Some(lang) => {
            let lang = xml_text(lang);
            let winpe_locales = format!(
                "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>{lang}</UILanguage><UserLocale>en-US</UserLocale>"
            );
            let oobe_locales = format!(
                "<InputLocale>{lang}</InputLocale><SystemLocale>{lang}</SystemLocale><UILanguage>{lang}</UILanguage><UserLocale>{lang}</UserLocale>"
            );
            let out = template.replacen(
                WINPE_SETUP_UI,
                &format!("<SetupUILanguage><UILanguage>{lang}</UILanguage></SetupUILanguage>"),
                1,
            );
            let out = out.replacen(LOCALES_LINE, &winpe_locales, 1);
            out.replacen(LOCALES_LINE, &oobe_locales, 1)
        }
        None => {
            let winpe_no_ui = "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UserLocale>en-US</UserLocale>";
            let out = template
                .replacen(&format!("      {WINPE_SETUP_UI}\r\n"), "", 1)
                .replacen(&format!("      {WINPE_SETUP_UI}\n"), "", 1)
                .replacen(WINPE_SETUP_UI, "", 1);
            out.replacen(LOCALES_LINE, winpe_no_ui, 1)
        }
    }
}
