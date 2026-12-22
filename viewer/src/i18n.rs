//! Bilingual EN / ES UI localization + persisted user preference.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    pub const fn code(self) -> &'static str {
        match self {
            Lang::En => "EN",
            Lang::Es => "ES",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Lang::En => Lang::Es,
            Lang::Es => Lang::En,
        }
    }

    /// Pick English or Spanish string without allocation.
    #[inline]
    pub const fn t<'a>(self, en: &'a str, es: &'a str) -> &'a str {
        match self {
            Lang::En => en,
            Lang::Es => es,
        }
    }

    /// Detect preferred language from OS settings (`es*` -> Spanish, else English).
    pub fn detect_system() -> Self {
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetUserDefaultUILanguage() -> u16;
            }
            // Win32 PRIMARYLANGID = lang_id & 0x3FF; LANG_SPANISH = 0x0A.
            let lang_id = unsafe { GetUserDefaultUILanguage() };
            if (lang_id & 0x03FF) == 0x0A {
                return Lang::Es;
            }
            Lang::En
        }
        #[cfg(not(windows))]
        {
            for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
                if let Ok(val) = std::env::var(var) {
                    let v = val.trim().to_ascii_lowercase();
                    if !v.is_empty() && v != "c" && v != "posix" {
                        return if v.starts_with("es") {
                            Lang::Es
                        } else {
                            Lang::En
                        };
                    }
                }
            }
            Lang::En
        }
    }

    pub fn load_or_detect() -> Self {
        if let Some(saved) = load_prefs().and_then(|p| p.lang) {
            return saved;
        }
        Self::detect_system()
    }

    pub fn save(self) {
        let mut prefs = load_prefs().unwrap_or_default();
        prefs.lang = Some(self);
        save_prefs(&prefs);
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ViewerPrefs {
    #[serde(default)]
    lang: Option<Lang>,
}

fn prefs_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("BeichenBiomes").join("prefs.json")
}

fn load_prefs() -> Option<ViewerPrefs> {
    let text = std::fs::read_to_string(prefs_path()).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_prefs(prefs: &ViewerPrefs) {
    let path = prefs_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_string_pretty(prefs) {
        let _ = std::fs::write(&path, body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_and_translate_roundtrip() {
        assert_eq!(Lang::En.toggled(), Lang::Es);
        assert_eq!(Lang::Es.toggled(), Lang::En);
        assert_eq!(Lang::En.t("Options", "Opciones"), "Options");
        assert_eq!(Lang::Es.t("Options", "Opciones"), "Opciones");
    }
}
