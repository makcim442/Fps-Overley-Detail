use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "ru")]
    Russian,
}

impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "EN",
            Self::Russian => "RU",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Russian => "Русский",
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::English as u8);

pub fn set(language: Language) {
    CURRENT.store(language as u8, Ordering::Relaxed);
}

pub fn get() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::Russian,
        _ => Language::English,
    }
}

pub fn is_russian() -> bool {
    get() == Language::Russian
}

/// Pick a UI string for the active language. Put the English text first so the
/// source stays readable and English remains the default.
pub fn tr(english: &'static str, russian: &'static str) -> &'static str {
    if is_russian() { russian } else { english }
}

#[macro_export]
macro_rules! tr {
    ($english:literal, $russian:literal) => {
        $crate::i18n::tr($english, $russian)
    };
}

/// Localized `format!`. The active branch is evaluated once, so arguments with
/// side effects and inline format captures behave like a normal `format!`.
#[macro_export]
macro_rules! tr_fmt {
    ($english:literal, $russian:literal, $($args:tt)*) => {
        if $crate::i18n::is_russian() {
            format!($russian, $($args)*)
        } else {
            format!($english, $($args)*)
        }
    };
    ($english:literal, $russian:literal) => {
        if $crate::i18n::is_russian() {
            format!($russian)
        } else {
            format!($english)
        }
    };
}
