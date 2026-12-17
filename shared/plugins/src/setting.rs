//! A plugin's settings, as rows Guesthouse draws itself: a toggle, a choice, a whole number or a line
//! of text, each with its value when the user hasn't set one. A plugin has no page of its own, so the
//! rows are all it can ask, and each value is checked against its row before the plugin is told it.

use crate::failure::{Failure, Result};
use crate::shape::{NAME_LONGEST, is_word, plain_line, shown};
use guesthouse_basics::text::is_hidden;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const KEY_LONGEST: usize = 32;
pub const SETTINGS_MOST: usize = 24;
pub const CHOICES_MOST: usize = 16;
/// How long a text row is when the manifest doesn't say, and the most it may say.
pub const TEXT_USUAL_LONGEST: usize = 200;
pub const TEXT_LONGEST: usize = 1000;
const CHOICES_FEWEST: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingKind {
    Toggle,
    Choice,
    Number,
    Text,
}

/// Whose a value is: the machine's, so each machine has its own, or the app's, one for every machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Machine,
    App,
}

/// A setting's value, as the manifest, a machine's file and the link all write it: `true`, `5` or
/// `"auto"`. A choice's value is its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SettingValue {
    Toggle(bool),
    Number(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub key: String,
    pub label: String,
    pub kind: SettingKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    /// The most characters a text row takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest: Option<usize>,
    pub default: SettingValue,
    #[serde(default)]
    pub scope: Scope,
}

impl Setting {
    fn text_longest(&self) -> usize {
        self.longest.unwrap_or(TEXT_USUAL_LONGEST)
    }

    /// Whether a value is one this row can have. A value kept by an older version of the plugin may
    /// not be, and then the row's default is used.
    pub fn fits(&self, value: &SettingValue) -> bool {
        match (self.kind, value) {
            (SettingKind::Toggle, SettingValue::Toggle(_)) => true,
            (SettingKind::Choice, SettingValue::Text(text)) => self.choices.contains(text),
            (SettingKind::Number, SettingValue::Number(number)) => {
                self.min.is_none_or(|min| *number >= min) && self.max.is_none_or(|max| *number <= max)
            }
            (SettingKind::Text, SettingValue::Text(text)) => {
                text.chars().count() <= self.text_longest() && !text.chars().any(is_hidden)
            }
            _ => false,
        }
    }

    /// The value a person typed, as `guesthouse-vm plugins set` and the Plugins card take it, or why it
    /// won't do.
    pub fn value_from_text(&self, text: &str) -> Result<SettingValue> {
        let value = match self.kind {
            SettingKind::Toggle => match text {
                "on" | "true" => SettingValue::Toggle(true),
                "off" | "false" => SettingValue::Toggle(false),
                _ => return Err(Failure(format!("{} is on or off.", self.key))),
            },
            SettingKind::Number => match text.parse() {
                Ok(number) => SettingValue::Number(number),
                Err(_) => return Err(Failure(format!("{} is a whole number.", self.key))),
            },
            SettingKind::Choice | SettingKind::Text => SettingValue::Text(text.to_owned()),
        };
        if self.fits(&value) {
            return Ok(value);
        }
        Err(Failure(match self.kind {
            SettingKind::Choice => format!("{} is one of {}.", self.key, self.choices.join(", ")),
            SettingKind::Number => format!("{} is {}.", self.key, self.range()),
            _ => format!(
                "{} is one line of plain text of at most {} characters.",
                self.key,
                self.text_longest()
            ),
        }))
    }

    fn range(&self) -> String {
        match (self.min, self.max) {
            (Some(min), Some(max)) => format!("from {min} to {max}"),
            (Some(min), None) => format!("{min} or more"),
            (None, Some(max)) => format!("{max} or less"),
            (None, None) => "a whole number".to_owned(),
        }
    }

    fn check(&self) -> Result<()> {
        let key = &self.key;
        if !is_word(key, KEY_LONGEST, '_') {
            return Err(Failure(format!(
                "\"{}\" is not a key a setting can have. A key is up to {KEY_LONGEST} lowercase letters, \
                 digits and underscores, starting with a letter.",
                shown(key)
            )));
        }
        plain_line(&format!("label of {key}"), &self.label, NAME_LONGEST)?;
        let only = |present: bool, field: &str, kind: &str| {
            if present {
                return Err(Failure(format!("{key} has {field}, which only a {kind} setting has.")));
            }
            Ok(())
        };
        only(self.kind != SettingKind::Choice && !self.choices.is_empty(), "choices", "choice")?;
        only(
            self.kind != SettingKind::Number && (self.min.is_some() || self.max.is_some()),
            "min or max",
            "number",
        )?;
        only(self.kind != SettingKind::Text && self.longest.is_some(), "longest", "text")?;
        if self.kind == SettingKind::Choice {
            if !(CHOICES_FEWEST..=CHOICES_MOST).contains(&self.choices.len()) {
                return Err(Failure(format!(
                    "{key} is a choice, so it has {CHOICES_FEWEST} to {CHOICES_MOST} choices."
                )));
            }
            let mut seen = BTreeSet::new();
            for choice in &self.choices {
                plain_line(&format!("choice of {key}"), choice, NAME_LONGEST)?;
                if !seen.insert(choice) {
                    return Err(Failure(format!("{key} has the choice {choice} twice.")));
                }
            }
        }
        if let (Some(min), Some(max)) = (self.min, self.max)
            && min > max
        {
            return Err(Failure(format!("{key}'s min is more than its max.")));
        }
        if self.longest.is_some_and(|longest| longest == 0 || longest > TEXT_LONGEST) {
            return Err(Failure(format!("{key}'s longest is from 1 to {TEXT_LONGEST}.")));
        }
        if !self.fits(&self.default) {
            let kind = match self.kind {
                SettingKind::Toggle => "true or false".to_owned(),
                SettingKind::Choice => format!("one of its choices, {}", self.choices.join(", ")),
                SettingKind::Number => self.range(),
                SettingKind::Text => {
                    format!("one line of plain text of at most {} characters", self.text_longest())
                }
            };
            return Err(Failure(format!("{key}'s default must be {kind}.")));
        }
        Ok(())
    }
}

pub(crate) fn check_settings(settings: &[Setting]) -> Result<()> {
    if settings.len() > SETTINGS_MOST {
        return Err(Failure(format!("A plugin has at most {SETTINGS_MOST} settings.")));
    }
    let mut keys = BTreeSet::new();
    for setting in settings {
        setting.check()?;
        if !keys.insert(&setting.key) {
            return Err(Failure(format!("The plugin has the setting {} twice.", setting.key)));
        }
    }
    Ok(())
}
