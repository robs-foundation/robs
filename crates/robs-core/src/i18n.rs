//! UI language selection and host operating-system locale detection.
//!
//! Provides a lightweight, zero-dependency [`UiLanguage`] enum shared across
//! `robs-core`, `robs-app`, and `robs-setup` so every frontend can normalize
//! BCP-47 / OBS locale tags (such as `"zh-CN"`, `"zh_CN"`, `"zh-Hans"`, or
//! `"en-US"`) and detect the host OS UI language on first launch.

/// Supported desktop UI display languages in ROBS Studio and ROBS Setup.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum UiLanguage {
    /// US English (`en-US`, default).
    #[default]
    EnUs,
    /// Simplified Chinese (`zh-CN`).
    ZhCn,
}

impl UiLanguage {
    /// Normalizes a locale tag (for example `"zh-CN"`, `"zh_CN"`, `"zh-Hans"`,
    /// `"zh-TW"`, or `"en-US"`) into the closest supported [`UiLanguage`].
    #[must_use]
    pub fn from_code(raw: &str) -> Self {
        let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
        if normalized == "zh" || normalized.starts_with("zh-") {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    /// Returns the canonical BCP-47 / OBS Studio locale tag for this language.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::EnUs => "en-US",
            Self::ZhCn => "zh-CN",
        }
    }

    /// Returns `true` when Simplified Chinese UI localization is active.
    #[must_use]
    pub const fn is_zh(self) -> bool {
        matches!(self, Self::ZhCn)
    }

    /// Selects between an English string and a Simplified Chinese string based on `self`.
    #[must_use]
    pub const fn pick<'a>(self, en: &'a str, zh: &'a str) -> &'a str {
        match self {
            Self::EnUs => en,
            Self::ZhCn => zh,
        }
    }
}

/// Detects the preferred [`UiLanguage`] from the host operating system's UI locale.
///
/// - On Windows, queries `kernel32!GetUserDefaultUILanguage` (`PRIMARYLANGID == LANG_CHINESE`).
/// - On Unix/macOS, inspects `LC_ALL`, `LC_MESSAGES`, and `LANG` environment variables.
/// - Falls back safely to [`UiLanguage::EnUs`] if unavailable or non-Chinese.
#[must_use]
pub fn detect_system_language() -> UiLanguage {
    #[cfg(target_os = "windows")]
    {
        const LANG_CHINESE: u16 = 0x04;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }

        // SAFETY: Parameterless Win32 query returning the current user's UI LANGID.
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        if (lang_id & 0x03FF) == LANG_CHINESE {
            return UiLanguage::ZhCn;
        }
        UiLanguage::EnUs
    }

    #[cfg(not(target_os = "windows"))]
    {
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("C") && !trimmed.eq_ignore_ascii_case("POSIX") {
                    let base = trimmed.split('.').next().unwrap_or(trimmed);
                    return UiLanguage::from_code(base);
                }
            }
        }
        UiLanguage::EnUs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_code_normalizes_chinese_and_english_variants() {
        assert_eq!(UiLanguage::default(), UiLanguage::EnUs);
        assert_eq!(UiLanguage::from_code("en-US"), UiLanguage::EnUs);
        assert_eq!(UiLanguage::from_code("en_US"), UiLanguage::EnUs);
        assert_eq!(UiLanguage::from_code(""), UiLanguage::EnUs);
        assert_eq!(UiLanguage::from_code("ja-JP"), UiLanguage::EnUs);

        assert_eq!(UiLanguage::from_code("zh"), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::from_code("zh-CN"), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::from_code("zh_CN"), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::from_code("zh-Hans"), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::from_code("zh-Hans-CN"), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::from_code("  ZH-TW  "), UiLanguage::ZhCn);
    }

    #[test]
    fn code_is_zh_and_pick_behave_consistently() {
        assert_eq!(UiLanguage::EnUs.code(), "en-US");
        assert_eq!(UiLanguage::ZhCn.code(), "zh-CN");
        assert!(!UiLanguage::EnUs.is_zh());
        assert!(UiLanguage::ZhCn.is_zh());
        assert_eq!(UiLanguage::EnUs.pick("Settings", "设置"), "Settings");
        assert_eq!(UiLanguage::ZhCn.pick("Settings", "设置"), "设置");
    }
}
