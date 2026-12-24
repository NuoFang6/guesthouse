//! The Windows host's pieces, as its own tests in `host-windows` held them. Its answer files are
//! pinned byte for byte there, in `tests/answers-golden/`.

use super::ubuntu::account;
use super::*;

#[test]
fn the_answer_file_makes_the_named_administrator() {
    let file = answer_file("guest", "p&ss<word>", DEFAULT_LANGUAGE);
    assert!(file.contains("<Name>guest</Name>"));
    assert!(file.contains("<Value>p&amp;ss&lt;word&gt;</Value>"));
    assert!(file.contains("<Group>Administrators</Group>"));
}

#[test]
fn the_answer_file_names_the_images_language_alone() {
    let file = answer_file("guest", "p", "de-DE");
    for setting in ["InputLocale", "SystemLocale", "UILanguage", "UserLocale"] {
        assert!(file.contains(&format!("<{setting}>de-DE</{setting}>")), "{setting}");
    }
    assert!(!file.contains(DEFAULT_LANGUAGE));
}

#[test]
fn a_guest_starts_with_a_keyboard_that_can_type_its_password() {
    for (language, keyboards) in [
        ("ru-RU", "en-US;ru-RU"),
        ("sr-Cyrl-RS", "en-US;sr-Cyrl-RS"),
        ("sr-Latn-RS", "sr-Latn-RS"),
        ("fr-FR", "fr-FR"),
    ] {
        let file = answer_file("guest", "p", language);
        assert!(file.contains(&format!(
            "<InputLocale>{keyboards}</InputLocale><SystemLocale>{language}</SystemLocale>"
        )));
    }
}

#[test]
fn the_escape_leaves_the_apostrophe() {
    assert_eq!(escape("a<b>&\"c'"), "a&lt;b&gt;&amp;&quot;c'");
    assert_eq!(escape("&amp;"), "&amp;amp;");
}

#[test]
fn the_account_line_is_user_then_password() {
    assert_eq!(account("ana", "0123abcd"), "ana 0123abcd\n");
}
