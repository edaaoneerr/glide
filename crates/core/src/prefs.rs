//! Panel preferences of one computer (language, theme), kept apart from
//! config.toml so the panel can change them without touching the setup.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UiPrefs {
    /// "" (follow the system), "en" or "tr".
    pub lang: String,
    /// "" (follow the system), "light" or "dark".
    pub theme: String,
    /// Offer test builds (GitHub pre-releases) as updates.
    pub beta: bool,
}

const FILE: &str = "ui.toml";

pub fn load(dir: &Path) -> UiPrefs {
    std::fs::read_to_string(dir.join(FILE)).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
}

/// Apply `{"lang": .., "theme": ..}` from the panel and save.
pub fn update(dir: &Path, lang: Option<&str>, theme: Option<&str>) -> UiPrefs {
    save(dir, |p| {
        if let Some(l) = lang {
            p.lang = if matches!(l, "en" | "tr") { l.into() } else { String::new() };
        }
        if let Some(t) = theme {
            p.theme = if matches!(t, "light" | "dark") { t.into() } else { String::new() };
        }
    })
}

pub fn set_beta(dir: &Path, beta: bool) -> UiPrefs {
    save(dir, |p| p.beta = beta)
}

fn save(dir: &Path, f: impl FnOnce(&mut UiPrefs)) -> UiPrefs {
    let mut p = load(dir);
    f(&mut p);
    let _ = std::fs::create_dir_all(dir);
    if let Ok(s) = toml::to_string(&p) {
        let _ = std::fs::write(dir.join(FILE), s);
    }
    p
}

/// Turkish texts in native menus?  `system_turkish`: the OS language.
pub fn turkish(dir: &Path, system_turkish: bool) -> bool {
    match load(dir).lang.as_str() {
        "tr" => true,
        "en" => false,
        _ => system_turkish,
    }
}

/// Pick the text for the current language.
pub fn pick<'a>(turkish: bool, en: &'a str, tr: &'a str) -> &'a str {
    if turkish {
        tr
    } else {
        en
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn roundtrip() {
        let d = std::env::temp_dir().join(format!("monkvm-prefs-{}", std::process::id()));
        assert_eq!(super::load(&d), super::UiPrefs::default());
        super::update(&d, Some("en"), None);
        let p = super::update(&d, None, Some("dark"));
        assert_eq!((p.lang.as_str(), p.theme.as_str()), ("en", "dark"));
        assert_eq!(super::update(&d, Some("xx"), Some("auto")), super::UiPrefs::default());
        let _ = std::fs::remove_dir_all(&d);
    }
}
