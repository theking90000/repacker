//! Minimal French/English localisation: each UI text is written in place as
//! `tr!("français", "english")`, or `trf!` for `format!` strings.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

static FRENCH: AtomicBool = AtomicBool::new(false);

pub fn french() -> bool {
    FRENCH.load(Ordering::Relaxed)
}

/// Picks the French or English text for the current language.
macro_rules! tr {
    ($fr:expr, $en:expr $(,)?) => {
        if $crate::i18n::french() { $fr } else { $en }
    };
}

/// `format!` with a French and an English template sharing the same arguments.
macro_rules! trf {
    ($fr:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::french() {
            format!($fr $(, $arg)*)
        } else {
            format!($en $(, $arg)*)
        }
    };
}

/// Language preference stored with the user settings.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LanguageChoice {
    #[default]
    System,
    English,
    French,
}

impl LanguageChoice {
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::English,
            Self::English => Self::French,
            Self::French => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => tr!("Langue : Windows", "Language: Windows"),
            Self::English => tr!("Langue : English", "Language: English"),
            Self::French => tr!("Langue : Français", "Language: Français"),
        }
    }

    /// Makes this preference the active language. English is used unless
    /// French is chosen or Windows displays French.
    pub fn apply(self) {
        let french = match self {
            Self::System => system_is_french(),
            Self::English => false,
            Self::French => true,
        };
        FRENCH.store(french, Ordering::Relaxed);
    }
}

#[cfg(windows)]
fn system_is_french() -> bool {
    const LANG_FRENCH: u16 = 0x0C;
    // SAFETY: no arguments; returns the user's UI language identifier.
    let language = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    language & 0x3FF == LANG_FRENCH
}

#[cfg(not(windows))]
fn system_is_french() -> bool {
    false
}
