//! OBS Studio 32 multi-theme color palettes, density scaling, typography, and `egui` /
//! `egui_dock` theme integration.
//!
//! Provides the full OBS Studio 32 theme matrix via [`ThemePalette`] (`Yami`, `Yami - Grey`,
//! `Yami - Light`, `Yami - Classic`, `Yami - Rachni`, `Acri`, `Dark`, and `System`), live
//! [`robs_core::UiDensity`] spacing presets, scaled native OS typography, per-context live
//! palette storage ([`active_palette`]), and transient live-preview override slots used by the
//! Settings dialog before Apply/Cancel.
//!
//! All legacy OBS Yami dark color constants (`BG_WINDOW`, `BG_BASE`, `PRIMARY`, etc.) and
//! [`apply_yami_theme`] / [`yami_dock_style`] remain available for backwards compatibility.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use egui::epaint::text::{HintingTarget, SmoothHinting};
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Id, Margin,
    Stroke, Style, TextStyle, Visuals,
};
use robs_core::{AccessibilityConfig, UiConfig, UiDensity};

/// Main window and outer dock background (`#1D1F26`).
pub const BG_WINDOW: Color32 = Color32::from_rgb(0x1D, 0x1F, 0x26);

/// Base panel, list, and dock body surface (`#272A33`).
pub const BG_BASE: Color32 = Color32::from_rgb(0x27, 0x2A, 0x33);

/// Dark preview canvas surround and recessed well (`#13141A`).
pub const BG_PREVIEW: Color32 = Color32::from_rgb(0x13, 0x14, 0x1A);

/// Elevated surface / dock title bar / subtle border grey (`#323540`).
pub const GREY5: Color32 = Color32::from_rgb(0x32, 0x35, 0x40);

/// Subtle resting border stroke for modern OBS Yami buttons and inputs (`#383C4A`).
pub const SUBTLE_BORDER: Color32 = Color32::from_rgb(0x38, 0x3C, 0x4A);

/// Interactive button and text input resting background (`#3C404D`).
pub const INPUT_BG: Color32 = Color32::from_rgb(0x3C, 0x40, 0x4D);

/// Hovered button and interactive control background (`#464B59`).
pub const BUTTON_HOVER: Color32 = Color32::from_rgb(0x46, 0x4B, 0x59);

/// Resting input field and control border stroke (`#5B6273`).
pub const INPUT_BORDER: Color32 = Color32::from_rgb(0x5B, 0x62, 0x73);

/// Primary OBS Yami accent blue (`#284CB8`).
pub const PRIMARY: Color32 = Color32::from_rgb(0x28, 0x4C, 0xB8);

/// Highlighted / hovered primary accent blue (`#476BD7`).
pub const PRIMARY_LIGHT: Color32 = Color32::from_rgb(0x47, 0x6B, 0xD7);

/// Bright primary accent for focus rings and hyperlinks (`#718CDC`).
pub const PRIMARY_LIGHTER: Color32 = Color32::from_rgb(0x71, 0x8C, 0xDC);

/// Primary foreground text color (`#FFFFFF`).
pub const TEXT: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);

/// Muted / secondary foreground text color (`#969696`).
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x96, 0x96, 0x96);

/// Nominal / healthy status and audio meter green (`#37D247`).
pub const GREEN: Color32 = Color32::from_rgb(0x37, 0xD2, 0x47);

/// Dark green background track for audio meters and status badges (`#17641E`).
pub const GREEN_BG: Color32 = Color32::from_rgb(0x17, 0x64, 0x1E);

/// Warning / caution status and audio meter yellow (`#E5AF24`).
pub const YELLOW: Color32 = Color32::from_rgb(0xE5, 0xAF, 0x24);

/// Dark yellow background track for audio meters and warning badges (`#6E520D`).
pub const YELLOW_BG: Color32 = Color32::from_rgb(0x6E, 0x52, 0x0D);

/// Recording / live / clipping alert red (`#E33B57`).
pub const RED: Color32 = Color32::from_rgb(0xE3, 0x3B, 0x57);

/// Dark red background track for audio meters and active recording badges (`#7D1224`).
pub const RED_BG: Color32 = Color32::from_rgb(0x7D, 0x12, 0x24);

/// Secondary teal accent (`#0981B4`).
pub const TEAL: Color32 = Color32::from_rgb(0x09, 0x81, 0xB4);

/// Secondary purple accent (`#5B34BF`).
pub const PURPLE: Color32 = Color32::from_rgb(0x5B, 0x34, 0xBF);

/// Preview bounding-box selection outline red (`#FF0000`).
pub const SELECT_RED: Color32 = Color32::from_rgb(0xFF, 0x00, 0x00);

/// Preview hovered-item highlight blue (`#007FFF`).
pub const HOVER_BLUE: Color32 = Color32::from_rgb(0x00, 0x7F, 0xFF);

/// Preview cropped-edge indicator green (`#00FF00`).
pub const CROP_GREEN: Color32 = Color32::from_rgb(0x00, 0xFF, 0x00);

/// Preview alignment snap-guide cyan (`#00FFFF`).
pub const SNAP_CYAN: Color32 = Color32::from_rgb(0x00, 0xFF, 0xFF);

/// Minimum supported UI font scaling multiplier.
const MIN_FONT_SCALE: f32 = 0.5;

/// Maximum supported UI font scaling multiplier.
const MAX_FONT_SCALE: f32 = 2.5;

/// Internal `egui::FontDefinitions` key for the native OS proportional UI font.
const NATIVE_PROPORTIONAL_FONT: &str = "robs_native_proportional";

/// Internal `egui::FontDefinitions` key for the native OS monospace font.
const NATIVE_MONOSPACE_FONT: &str = "robs_native_monospace";

/// Internal `egui::FontDefinitions` key for the native OS CJK fallback font.
const NATIVE_CJK_FONT: &str = "robs_native_cjk";

/// Temp-memory key holding the currently active [`ThemePalette`] on an `egui::Context`.
const ACTIVE_PALETTE_KEY: &str = "robs_active_theme_palette";

/// Temp-memory key holding an optional live Settings preview [`UiConfig`] override.
const PREVIEW_THEME_OVERRIDE_KEY: &str = "robs_preview_theme_override";

/// Temp-memory key holding an optional live Settings preview [`AccessibilityConfig`] override.
const PREVIEW_ACCESSIBILITY_OVERRIDE_KEY: &str = "robs_preview_accessibility_override";

/// Resolved color token palette for an OBS Studio 32 theme and style variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    /// Whether this palette targets a dark (`true`) or light (`false`) UI mode.
    pub is_dark: bool,
    /// Main window backdrop, menu bar, status bar, and outer dock area fill.
    pub bg_window: Color32,
    /// Base dock card body, panel, list, and dialog background surface.
    pub bg_base: Color32,
    /// Recessed input well and dark surround background.
    pub bg_preview: Color32,
    /// Subtle lifted fill for the 26px OBS dock card title bar.
    pub dock_header_bg: Color32,
    /// Elevated surface, divider line, and dock card border stroke color.
    pub grey5: Color32,
    /// Subtle resting border stroke for flat buttons and text inputs.
    pub subtle_border: Color32,
    /// Interactive button and text input resting background fill.
    pub input_bg: Color32,
    /// Hovered button and list row highlight background fill.
    pub button_hover: Color32,
    /// Hovered and focused input field border stroke color.
    pub input_border: Color32,
    /// Primary theme accent color used for selections and primary actions.
    pub primary: Color32,
    /// Highlighted / hovered primary accent color.
    pub primary_light: Color32,
    /// Bright primary accent used for focus rings and readable hyperlinks.
    pub primary_lighter: Color32,
    /// Primary foreground text and icon color.
    pub text: Color32,
    /// Secondary / muted foreground text and label color.
    pub text_muted: Color32,
    /// High-contrast foreground text color placed on top of [`Self::primary`] fills.
    pub text_on_primary: Color32,
    /// Nominal / healthy status and audio meter green.
    pub green: Color32,
    /// Inactive background track green for audio meters.
    pub green_bg: Color32,
    /// Warning / caution status and audio meter yellow.
    pub yellow: Color32,
    /// Inactive background track yellow for audio meters.
    pub yellow_bg: Color32,
    /// Live / recording / error / clipping alert red.
    pub red: Color32,
    /// Inactive background track red for audio meters.
    pub red_bg: Color32,
    /// Secondary teal accent color.
    pub teal: Color32,
    /// Secondary purple accent color.
    pub purple: Color32,
    /// Preview selection bounding-box outline red.
    pub select_red: Color32,
    /// Preview hovered-item highlight blue.
    pub hover_blue: Color32,
    /// Preview cropped-edge dashed indicator green.
    pub crop_green: Color32,
    /// Preview alignment snap-guide cyan.
    pub snap_cyan: Color32,
    /// Neutral color for idle status bar icons and muted badges.
    pub icon_inactive: Color32,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::yami_default()
    }
}

impl ThemePalette {
    /// Classic OBS Studio 28+ Yami dark palette (`#1D1F26` window, `#272A33` base, `#284CB8` accent).
    #[must_use]
    pub const fn yami_default() -> Self {
        Self {
            is_dark: true,
            bg_window: BG_WINDOW,
            bg_base: BG_BASE,
            bg_preview: BG_PREVIEW,
            dock_header_bg: Color32::from_rgb(0x2C, 0x2F, 0x3A),
            grey5: GREY5,
            subtle_border: SUBTLE_BORDER,
            input_bg: INPUT_BG,
            button_hover: BUTTON_HOVER,
            input_border: INPUT_BORDER,
            primary: PRIMARY,
            primary_light: PRIMARY_LIGHT,
            primary_lighter: PRIMARY_LIGHTER,
            text: TEXT,
            text_muted: TEXT_MUTED,
            text_on_primary: TEXT,
            green: GREEN,
            green_bg: GREEN_BG,
            yellow: YELLOW,
            yellow_bg: YELLOW_BG,
            red: RED,
            red_bg: RED_BG,
            teal: TEAL,
            purple: PURPLE,
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x78, 0x7E, 0x8F),
        }
    }

    /// OBS Studio Grey palette matching OBS 28+ Grey/Classic (`#3A393A` window/panels,
    /// `#4C4C4C` preview surround & buttons, `#1F1E1F` recessed lists, neutral `#464546` selection).
    #[must_use]
    pub const fn yami_grey() -> Self {
        Self {
            is_dark: true,
            bg_window: Color32::from_rgb(0x3A, 0x39, 0x3A),
            bg_base: Color32::from_rgb(0x1F, 0x1E, 0x1F),
            bg_preview: Color32::from_rgb(0x4C, 0x4C, 0x4C),
            dock_header_bg: Color32::from_rgb(0x46, 0x45, 0x46),
            grey5: Color32::from_rgb(0x2B, 0x2A, 0x2B),
            subtle_border: Color32::from_rgb(0x2B, 0x2A, 0x2B),
            input_bg: Color32::from_rgb(0x4C, 0x4C, 0x4C),
            button_hover: Color32::from_rgb(0x61, 0x61, 0x61),
            input_border: Color32::from_rgb(0x7A, 0x79, 0x7A),
            primary: Color32::from_rgb(0x46, 0x45, 0x46),
            primary_light: Color32::from_rgb(0x59, 0x58, 0x59),
            primary_lighter: Color32::from_rgb(0x7A, 0x79, 0x7A),
            text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text_muted: Color32::from_rgb(0xAD, 0xAD, 0xAD),
            text_on_primary: TEXT,
            green: GREEN,
            green_bg: GREEN_BG,
            yellow: YELLOW,
            yellow_bg: YELLOW_BG,
            red: RED,
            red_bg: RED_BG,
            teal: TEAL,
            purple: PURPLE,
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x88, 0x88, 0x88),
        }
    }

    /// OBS Studio Yami - Light studio palette (`#E5E7EB` window, `#F3F4F6` base, `#FFFFFF` inputs, `#111827` text).
    #[must_use]
    pub const fn yami_light() -> Self {
        Self {
            is_dark: false,
            bg_window: Color32::from_rgb(0xE5, 0xE7, 0xEB),
            bg_base: Color32::from_rgb(0xF3, 0xF4, 0xF6),
            bg_preview: Color32::from_rgb(0xD1, 0xD5, 0xDB),
            dock_header_bg: Color32::from_rgb(0xEA, 0xEC, 0xF0),
            grey5: Color32::from_rgb(0xCB, 0xD5, 0xE1),
            subtle_border: Color32::from_rgb(0xC7, 0xCF, 0xDA),
            input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            button_hover: Color32::from_rgb(0xE2, 0xE8, 0xF0),
            input_border: Color32::from_rgb(0x94, 0xA3, 0xB8),
            primary: Color32::from_rgb(0x25, 0x63, 0xEB),
            primary_light: Color32::from_rgb(0x3B, 0x82, 0xF6),
            primary_lighter: Color32::from_rgb(0x1D, 0x4E, 0xD8),
            text: Color32::from_rgb(0x11, 0x18, 0x27),
            text_muted: Color32::from_rgb(0x4B, 0x55, 0x63),
            text_on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            green: Color32::from_rgb(0x16, 0xA3, 0x4A),
            green_bg: Color32::from_rgb(0xBB, 0xF7, 0xD0),
            yellow: Color32::from_rgb(0xCA, 0x8A, 0x04),
            yellow_bg: Color32::from_rgb(0xFE, 0xF0, 0x8A),
            red: Color32::from_rgb(0xDC, 0x26, 0x26),
            red_bg: Color32::from_rgb(0xFE, 0xCA, 0xCA),
            teal: Color32::from_rgb(0x02, 0x84, 0xC7),
            purple: Color32::from_rgb(0x7C, 0x3A, 0xED),
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x6B, 0x72, 0x80),
        }
    }

    /// OBS Studio Yami - Classic palette from `Yami_Classic.ovt` (`#3A393A` window, `#1F1E1F` base,
    /// `#4C4C4C` preview surround, `#19344C` steel-blue accent).
    #[must_use]
    pub const fn yami_classic() -> Self {
        Self {
            is_dark: true,
            bg_window: Color32::from_rgb(0x3A, 0x39, 0x3A),
            bg_base: Color32::from_rgb(0x1F, 0x1E, 0x1F),
            bg_preview: Color32::from_rgb(0x4C, 0x4C, 0x4C),
            dock_header_bg: Color32::from_rgb(0x46, 0x45, 0x46),
            grey5: Color32::from_rgb(0x2B, 0x2A, 0x2B),
            subtle_border: Color32::from_rgb(0x2B, 0x2A, 0x2B),
            input_bg: Color32::from_rgb(0x4C, 0x4C, 0x4C),
            button_hover: Color32::from_rgb(0x61, 0x61, 0x61),
            input_border: Color32::from_rgb(0x7A, 0x79, 0x7A),
            primary: Color32::from_rgb(0x19, 0x34, 0x4C),
            primary_light: Color32::from_rgb(0x21, 0x47, 0x6D),
            primary_lighter: Color32::from_rgb(0x3B, 0x6F, 0xA0),
            text: Color32::from_rgb(0xFA, 0xFA, 0xFA),
            text_muted: Color32::from_rgb(0xAD, 0xAD, 0xAD),
            text_on_primary: TEXT,
            green: GREEN,
            green_bg: GREEN_BG,
            yellow: YELLOW,
            yellow_bg: YELLOW_BG,
            red: RED,
            red_bg: RED_BG,
            teal: TEAL,
            purple: PURPLE,
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x7E, 0x7B, 0x7E),
        }
    }

    /// OBS Studio Yami - Rachni cool grey-blue palette (`#232629` window, `#31363B` base, `#3DAEE9` accent).
    #[must_use]
    pub const fn yami_rachni() -> Self {
        Self {
            is_dark: true,
            bg_window: Color32::from_rgb(0x23, 0x26, 0x29),
            bg_base: Color32::from_rgb(0x31, 0x36, 0x3B),
            bg_preview: Color32::from_rgb(0x18, 0x1A, 0x1D),
            dock_header_bg: Color32::from_rgb(0x2B, 0x30, 0x35),
            grey5: Color32::from_rgb(0x3F, 0x46, 0x4D),
            subtle_border: Color32::from_rgb(0x46, 0x4E, 0x56),
            input_bg: Color32::from_rgb(0x3B, 0x41, 0x47),
            button_hover: Color32::from_rgb(0x48, 0x50, 0x58),
            input_border: Color32::from_rgb(0x61, 0x6B, 0x75),
            primary: Color32::from_rgb(0x3D, 0xAE, 0xE9),
            primary_light: Color32::from_rgb(0x5B, 0xC0, 0xF2),
            primary_lighter: Color32::from_rgb(0x84, 0xD3, 0xF8),
            text: Color32::from_rgb(0xEF, 0xF0, 0xF1),
            text_muted: Color32::from_rgb(0x9A, 0xA4, 0xAE),
            text_on_primary: Color32::from_rgb(0x10, 0x18, 0x20),
            green: GREEN,
            green_bg: GREEN_BG,
            yellow: YELLOW,
            yellow_bg: YELLOW_BG,
            red: RED,
            red_bg: RED_BG,
            teal: Color32::from_rgb(0x29, 0x80, 0xB9),
            purple: PURPLE,
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x7C, 0x86, 0x90),
        }
    }

    /// OBS Studio Acri dark graphite palette with crisp violet accents (`#181819` window, `#242426` base, `#9B59B6` accent).
    #[must_use]
    pub const fn acri() -> Self {
        Self {
            is_dark: true,
            bg_window: Color32::from_rgb(0x18, 0x18, 0x19),
            bg_base: Color32::from_rgb(0x24, 0x24, 0x26),
            bg_preview: Color32::from_rgb(0x10, 0x10, 0x12),
            dock_header_bg: Color32::from_rgb(0x2B, 0x2B, 0x2E),
            grey5: Color32::from_rgb(0x36, 0x36, 0x3B),
            subtle_border: Color32::from_rgb(0x3E, 0x3E, 0x44),
            input_bg: Color32::from_rgb(0x31, 0x31, 0x36),
            button_hover: Color32::from_rgb(0x40, 0x40, 0x47),
            input_border: Color32::from_rgb(0x63, 0x58, 0x70),
            primary: Color32::from_rgb(0x9B, 0x59, 0xB6),
            primary_light: Color32::from_rgb(0xB3, 0x70, 0xCF),
            primary_lighter: Color32::from_rgb(0xCE, 0x96, 0xE6),
            text: Color32::from_rgb(0xF6, 0xF6, 0xF8),
            text_muted: Color32::from_rgb(0x9A, 0x9A, 0xA4),
            text_on_primary: TEXT,
            green: Color32::from_rgb(0x2E, 0xCC, 0x71),
            green_bg: Color32::from_rgb(0x14, 0x5A, 0x32),
            yellow: Color32::from_rgb(0xF1, 0xC4, 0x0F),
            yellow_bg: Color32::from_rgb(0x6E, 0x58, 0x08),
            red: Color32::from_rgb(0xE8, 0x43, 0x69),
            red_bg: Color32::from_rgb(0x78, 0x18, 0x30),
            teal: Color32::from_rgb(0x1A, 0xBC, 0x9C),
            purple: Color32::from_rgb(0x9B, 0x59, 0xB6),
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x7A, 0x7A, 0x86),
        }
    }

    /// High-contrast OBS Dark palette (`#181A1F` window, `#22252C` base, `#3A7BD5` accent).
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            bg_window: Color32::from_rgb(0x18, 0x1A, 0x1F),
            bg_base: Color32::from_rgb(0x22, 0x25, 0x2C),
            bg_preview: Color32::from_rgb(0x0E, 0x10, 0x14),
            dock_header_bg: Color32::from_rgb(0x28, 0x2C, 0x34),
            grey5: Color32::from_rgb(0x32, 0x37, 0x42),
            subtle_border: Color32::from_rgb(0x39, 0x3F, 0x4D),
            input_bg: Color32::from_rgb(0x31, 0x36, 0x42),
            button_hover: Color32::from_rgb(0x3F, 0x46, 0x56),
            input_border: Color32::from_rgb(0x5A, 0x64, 0x78),
            primary: Color32::from_rgb(0x3A, 0x7B, 0xD5),
            primary_light: Color32::from_rgb(0x54, 0x92, 0xE6),
            primary_lighter: Color32::from_rgb(0x7C, 0xB0, 0xF2),
            text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text_muted: Color32::from_rgb(0x98, 0xA0, 0xB0),
            text_on_primary: TEXT,
            green: GREEN,
            green_bg: GREEN_BG,
            yellow: YELLOW,
            yellow_bg: YELLOW_BG,
            red: RED,
            red_bg: RED_BG,
            teal: TEAL,
            purple: PURPLE,
            select_red: SELECT_RED,
            hover_blue: HOVER_BLUE,
            crop_green: CROP_GREEN,
            snap_cyan: SNAP_CYAN,
            icon_inactive: Color32::from_rgb(0x74, 0x7D, 0x8F),
        }
    }

    /// System theme palette adapting to an explicit OS light/dark preference.
    #[must_use]
    pub const fn system_for_dark_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self {
                is_dark: true,
                bg_window: Color32::from_rgb(0x1E, 0x20, 0x24),
                bg_base: Color32::from_rgb(0x29, 0x2C, 0x32),
                bg_preview: Color32::from_rgb(0x14, 0x16, 0x19),
                dock_header_bg: Color32::from_rgb(0x30, 0x34, 0x3B),
                grey5: Color32::from_rgb(0x3B, 0x40, 0x48),
                subtle_border: Color32::from_rgb(0x43, 0x49, 0x52),
                input_bg: Color32::from_rgb(0x38, 0x3D, 0x46),
                button_hover: Color32::from_rgb(0x45, 0x4B, 0x56),
                input_border: Color32::from_rgb(0x60, 0x68, 0x76),
                primary: Color32::from_rgb(0x00, 0x78, 0xD4),
                primary_light: Color32::from_rgb(0x26, 0x91, 0xE6),
                primary_lighter: Color32::from_rgb(0x60, 0xB5, 0xF5),
                text: Color32::from_rgb(0xF3, 0xF4, 0xF6),
                text_muted: Color32::from_rgb(0x9C, 0xA3, 0xAF),
                text_on_primary: TEXT,
                green: GREEN,
                green_bg: GREEN_BG,
                yellow: YELLOW,
                yellow_bg: YELLOW_BG,
                red: RED,
                red_bg: RED_BG,
                teal: TEAL,
                purple: PURPLE,
                select_red: SELECT_RED,
                hover_blue: HOVER_BLUE,
                crop_green: CROP_GREEN,
                snap_cyan: SNAP_CYAN,
                icon_inactive: Color32::from_rgb(0x7B, 0x82, 0x8F),
            }
        } else {
            Self {
                is_dark: false,
                bg_window: Color32::from_rgb(0xEC, 0xEE, 0xF2),
                bg_base: Color32::from_rgb(0xF8, 0xF9, 0xFB),
                bg_preview: Color32::from_rgb(0xD8, 0xDC, 0xE3),
                dock_header_bg: Color32::from_rgb(0xEF, 0xF1, 0xF5),
                grey5: Color32::from_rgb(0xD0, 0xD5, 0xDD),
                subtle_border: Color32::from_rgb(0xC9, 0xCF, 0xD9),
                input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                button_hover: Color32::from_rgb(0xE6, 0xEA, 0xF0),
                input_border: Color32::from_rgb(0x98, 0xA2, 0xB3),
                primary: Color32::from_rgb(0x00, 0x67, 0xC0),
                primary_light: Color32::from_rgb(0x19, 0x7A, 0xCF),
                primary_lighter: Color32::from_rgb(0x00, 0x52, 0x9B),
                text: Color32::from_rgb(0x18, 0x1C, 0x24),
                text_muted: Color32::from_rgb(0x52, 0x5B, 0x6B),
                text_on_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                green: Color32::from_rgb(0x16, 0xA3, 0x4A),
                green_bg: Color32::from_rgb(0xBB, 0xF7, 0xD0),
                yellow: Color32::from_rgb(0xCA, 0x8A, 0x04),
                yellow_bg: Color32::from_rgb(0xFE, 0xF0, 0x8A),
                red: Color32::from_rgb(0xDC, 0x26, 0x26),
                red_bg: Color32::from_rgb(0xFE, 0xCA, 0xCA),
                teal: Color32::from_rgb(0x02, 0x84, 0xC7),
                purple: Color32::from_rgb(0x7C, 0x3A, 0xED),
                select_red: SELECT_RED,
                hover_blue: HOVER_BLUE,
                crop_green: CROP_GREEN,
                snap_cyan: SNAP_CYAN,
                icon_inactive: Color32::from_rgb(0x6D, 0x75, 0x85),
            }
        }
    }

    /// System theme palette honoring the host OS's current dark/light preference.
    #[must_use]
    pub fn system() -> Self {
        Self::system_for_dark_mode(detect_os_dark_mode())
    }

    /// Resolves an OBS Studio 32 `(theme, style)` pair into its corresponding [`ThemePalette`].
    ///
    /// Supports both human-readable OBS names (`"Yami"`, `"Grey"`, `"Light"`, `"Classic"`,
    /// `"Rachni"`, `"Acri"`, `"Dark"`, `"System"`) and reverse-DNS OBS 32 theme identifiers
    /// (`"com.obsproject.Yami"`, `"com.obsproject.Yami.Grey"`, `"com.obsproject.Yami.Light"`,
    /// `"com.obsproject.Yami.Classic"`, `"com.obsproject.Yami.Rachni"`, `"com.obsproject.Acri"`).
    #[must_use]
    pub fn for_obs_theme(theme: &str, style: &str) -> Self {
        // Explicit non-default style/variant takes priority (e.g. Theme="Yami", Style="Light").
        if let Some(from_style) = resolve_named_palette(style, false) {
            return from_style;
        }
        // Otherwise resolve from the primary theme identifier.
        if let Some(from_theme) = resolve_named_palette(theme, true) {
            return from_theme;
        }
        Self::yami_default()
    }
}

/// Normalizes an OBS theme or style token into a concrete [`ThemePalette`].
///
/// When `allow_default_yami` is `false`, `"default"` / `"yami"` / `""` return `None` so callers
/// fall through to the primary theme selector.
fn resolve_named_palette(raw: &str, allow_default_yami: bool) -> Option<ThemePalette> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }

    let normalized = trimmed
        .strip_prefix("com.obsproject.")
        .unwrap_or(trimmed.as_str());

    match normalized {
        "yami.grey" | "yami - grey" | "yami_grey" | "grey" | "gray" => {
            Some(ThemePalette::yami_grey())
        }
        "yami.light" | "yami - light" | "yami_light" | "light" => Some(ThemePalette::yami_light()),
        "yami.classic" | "yami - classic" | "yami_classic" | "classic" => {
            Some(ThemePalette::yami_classic())
        }
        "yami.rachni" | "yami - rachni" | "yami_rachni" | "rachni" => {
            Some(ThemePalette::yami_rachni())
        }
        "acri" => Some(ThemePalette::acri()),
        "dark" => Some(ThemePalette::dark()),
        "system" => Some(ThemePalette::system()),
        "yami" | "default" | "yami.default" | "yami - default" => {
            allow_default_yami.then(ThemePalette::yami_default)
        }
        _ => None,
    }
}

/// Detects whether the host OS currently prefers dark mode (`true` by default on headless or
/// unsupported platforms).
fn detect_os_dark_mode() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;

        const HKEY_CURRENT_USER: isize = -2147483647_i32 as isize; // 0x8000_0001
        const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn RegGetValueW(
                hkey: isize,
                lp_sub_key: *const u16,
                lp_value: *const u16,
                dw_flags: u32,
                pdw_type: *mut u32,
                pv_data: *mut c_void,
                pcb_data: *mut u32,
            ) -> i32;
        }

        let subkey: Vec<u16> =
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
                .encode_utf16()
                .collect();
        let value: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
        let mut data: u32 = 0;
        let mut data_size: u32 = std::mem::size_of::<u32>() as u32;
        // SAFETY: Valid null-terminated UTF-16 registry path/name and stack `u32` buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast::<c_void>(),
                &mut data_size,
            )
        };
        if status == 0 {
            return data == 0;
        }
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// Returns the currently active [`ThemePalette`] stored on `ctx`, falling back to
/// [`ThemePalette::yami_default`] if no theme has been applied yet.
#[must_use]
pub fn active_palette(ctx: &egui::Context) -> ThemePalette {
    ctx.data(|d| d.get_temp::<ThemePalette>(Id::unique(ACTIVE_PALETTE_KEY)))
        .unwrap_or_else(ThemePalette::yami_default)
}

/// Stores or clears a transient live-preview [`UiConfig`] override while the Settings dialog
/// is open so Appearance edits preview immediately and revert cleanly on Cancel.
pub fn set_preview_theme_override(ctx: &egui::Context, override_cfg: Option<UiConfig>) {
    ctx.data_mut(|d| match override_cfg {
        Some(cfg) => {
            d.insert_temp(Id::unique(PREVIEW_THEME_OVERRIDE_KEY), cfg);
        }
        None => {
            let _ = d.remove_temp::<UiConfig>(Id::unique(PREVIEW_THEME_OVERRIDE_KEY));
        }
    });
}

/// Returns the active live-preview [`UiConfig`] override set by the Settings dialog, if any.
#[must_use]
pub fn preview_theme_override(ctx: &egui::Context) -> Option<UiConfig> {
    ctx.data(|d| d.get_temp::<UiConfig>(Id::unique(PREVIEW_THEME_OVERRIDE_KEY)))
}

/// Stores or clears a transient live-preview [`AccessibilityConfig`] override while the Settings
/// dialog is open so color-preset and picker changes preview immediately on the canvas and mixer.
pub fn set_preview_accessibility_override(
    ctx: &egui::Context,
    override_acc: Option<AccessibilityConfig>,
) {
    ctx.data_mut(|d| match override_acc {
        Some(acc) => {
            d.insert_temp(Id::unique(PREVIEW_ACCESSIBILITY_OVERRIDE_KEY), acc);
        }
        None => {
            let _ = d.remove_temp::<AccessibilityConfig>(Id::unique(
                PREVIEW_ACCESSIBILITY_OVERRIDE_KEY,
            ));
        }
    });
}

/// Returns the active live-preview [`AccessibilityConfig`] override set by the Settings dialog,
/// if any.
#[must_use]
pub fn preview_accessibility_override(ctx: &egui::Context) -> Option<AccessibilityConfig> {
    ctx.data(|d| {
        d.get_temp::<AccessibilityConfig>(Id::unique(PREVIEW_ACCESSIBILITY_OVERRIDE_KEY))
    })
}

/// Cached raw font bytes loaded once from the host operating system's font directory.
struct NativeFontBytes {
    proportional: Option<Vec<u8>>,
    monospace: Option<Vec<u8>>,
    cjk: Option<Vec<u8>>,
}

/// Process-wide cache so native font files are read from disk at most once.
static NATIVE_FONT_CACHE: OnceLock<NativeFontBytes> = OnceLock::new();

/// Candidate filesystem paths for the host OS's native proportional UI font.
fn proportional_font_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\arial.ttf"]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ]
    }
}

/// Candidate filesystem paths for the host OS's native monospace font.
fn monospace_font_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[
            r"C:\Windows\Fonts\consola.ttf",
            r"C:\Windows\Fonts\cascadiamono.ttf",
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &["/System/Library/Fonts/Menlo.ttc"]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        ]
    }
}

/// Candidate filesystem paths for a native OS CJK (Chinese/Japanese/Korean) fallback font.
fn cjk_font_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let win_dir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = win_dir.join("Fonts");
        vec![
            fonts_dir.join("msyh.ttc"),
            PathBuf::from(r"C:\Windows\Fonts\msyh.ttc"),
            fonts_dir.join("msyh.ttf"),
            fonts_dir.join("Deng.ttf"),
            fonts_dir.join("simhei.ttf"),
            fonts_dir.join("simsun.ttc"),
            fonts_dir.join("NotoSansSC-VF.ttf"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
            PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
            PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
            PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"),
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        vec![
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansSC-Regular.otf"),
            PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf"),
            PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
            PathBuf::from("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"),
        ]
    }
}

/// Reads the first existing, non-empty font file from `candidates`.
fn load_first_existing_font(candidates: &[&str]) -> Option<Vec<u8>> {
    for path_str in candidates {
        let path = Path::new(path_str);
        if let Ok(bytes) = std::fs::read(path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

/// Reads the first existing, non-empty font file from owned [`PathBuf`] candidates.
fn load_first_existing_font_paths(candidates: &[PathBuf]) -> Option<Vec<u8>> {
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

/// Loads (and caches once per process) the host OS's native proportional, monospace, and CJK fonts.
fn native_font_bytes() -> &'static NativeFontBytes {
    NATIVE_FONT_CACHE.get_or_init(|| NativeFontBytes {
        proportional: load_first_existing_font(proportional_font_candidates()),
        monospace: load_first_existing_font(monospace_font_candidates()),
        cjk: load_first_existing_font_paths(&cjk_font_candidates()),
    })
}

/// Builds crisp desktop [`FontTweak`] settings that enable full TrueType horizontal + vertical
/// grid-fitting and disable blurry sub-pixel horizontal binning on 1x/high-DPI desktop screens.
#[must_use]
fn crisp_desktop_font_tweak() -> FontTweak {
    FontTweak {
        hinting: Some(true),
        hinting_target: HintingTarget::Smooth(SmoothHinting {
            light: false,
            symmetric_rendering: false,
            preserve_linear_metrics: false,
        }),
        subpixel_binning: Some(false),
        ..FontTweak::default()
    }
}

/// Builds [`FontDefinitions`] placing any available native OS proportional/monospace fonts
/// at priority index `0` while retaining all of `egui`'s built-in fonts as fallbacks.
#[cfg(test)]
fn build_native_font_definitions(
    proportional: Option<&[u8]>,
    monospace: Option<&[u8]>,
) -> Option<FontDefinitions> {
    build_native_font_definitions_with_cjk(proportional, monospace, None)
}

/// Builds [`FontDefinitions`] placing any available native OS proportional/monospace fonts
/// at priority index `0`, followed immediately by a native CJK fallback font (when available),
/// while retaining all of `egui`'s built-in fonts as secondary fallbacks.
fn build_native_font_definitions_with_cjk(
    proportional: Option<&[u8]>,
    monospace: Option<&[u8]>,
    cjk: Option<&[u8]>,
) -> Option<FontDefinitions> {
    if proportional.is_none() && monospace.is_none() && cjk.is_none() {
        return None;
    }

    let mut fonts = FontDefinitions::default();
    let crisp_tweak = crisp_desktop_font_tweak();

    if let Some(bytes) = proportional {
        let mut data = FontData::from_owned(bytes.to_vec());
        data.tweak = crisp_tweak.clone();
        fonts
            .font_data
            .insert(NATIVE_PROPORTIONAL_FONT.to_owned(), Arc::new(data));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, NATIVE_PROPORTIONAL_FONT.to_owned());
    }

    if let Some(bytes) = monospace {
        let mut data = FontData::from_owned(bytes.to_vec());
        data.tweak = crisp_tweak.clone();
        fonts
            .font_data
            .insert(NATIVE_MONOSPACE_FONT.to_owned(), Arc::new(data));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, NATIVE_MONOSPACE_FONT.to_owned());
    }

    if let Some(bytes) = cjk {
        let mut data = FontData::from_owned(bytes.to_vec());
        data.tweak = crisp_tweak;
        fonts
            .font_data
            .insert(NATIVE_CJK_FONT.to_owned(), Arc::new(data));
        let prop_idx = usize::from(proportional.is_some());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(prop_idx, NATIVE_CJK_FONT.to_owned());

        let mono_idx = usize::from(monospace.is_some());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(mono_idx, NATIVE_CJK_FONT.to_owned());
    }

    Some(fonts)
}

/// Installs native operating-system UI, monospace, and CJK fallback fonts into `ctx` at most once.
///
/// Replaces `egui`'s thin default `Ubuntu-Light` with crisp native fonts (`Segoe UI` +
/// `Consolas` + `Microsoft YaHei` on Windows, `SFNS`/`Helvetica` + `Menlo` + `PingFang` on macOS,
/// `DejaVuSans`/`LiberationSans` + `DejaVuSansMono` + `Noto Sans CJK`/`WenQuanYi` on Linux) while
/// preserving `egui`'s bundled fonts as fallbacks, and disables blurry sub-pixel horizontal
/// binning with full TrueType grid-fitting enabled.
pub fn install_native_fonts(ctx: &egui::Context) {
    let installed_key = Id::unique("robs_native_fonts_installed");
    let should_install = ctx.data_mut(|data| {
        if data.get_temp::<bool>(installed_key).unwrap_or(false) {
            false
        } else {
            data.insert_temp(installed_key, true);
            true
        }
    });

    if !should_install {
        return;
    }

    // Disable epaint's blurry 4-bin fractional subpixel horizontal rasterization and enable
    // full pixel-grid font hinting across both dark and light styles so UI text is razor-sharp.
    ctx.all_styles_mut(|style| {
        style.visuals.text_options.font_hinting = true;
        style.visuals.text_options.subpixel_binning = false;
    });

    let cached = native_font_bytes();
    if let Some(fonts) = build_native_font_definitions_with_cjk(
        cached.proportional.as_deref(),
        cached.monospace.as_deref(),
        cached.cjk.as_deref(),
    ) {
        ctx.set_fonts(fonts);
    }
}

/// Applies the full OBS Studio 32 appearance configuration (theme family, style variant,
/// spacing density, and font scale) live to `ctx` and caches the resolved [`ThemePalette`]
/// in `ctx` temp memory for [`active_palette`] consumers.
///
/// Non-finite `font_scale` values fall back to `1.0`, and finite values are clamped to
/// `[0.5, 2.5]`.
pub fn apply_obs_theme(ctx: &egui::Context, appearance: &UiConfig) {
    install_native_fonts(ctx);

    let scale = if appearance.font_scale.is_finite() {
        appearance.font_scale.clamp(MIN_FONT_SCALE, MAX_FONT_SCALE)
    } else {
        1.0
    };

    let palette = ThemePalette::for_obs_theme(&appearance.theme, &appearance.theme_variant);
    ctx.data_mut(|d| d.insert_temp(Id::unique(ACTIVE_PALETTE_KEY), palette));

    ctx.set_theme(if palette.is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.all_styles_mut(|style| {
        configure_obs_style(style, &palette, appearance.density, scale);
    });
}

/// Applies the OBS Studio Yami dark theme, native OS fonts, spacing, and scaled typography to `ctx`.
///
/// Delegates to [`apply_obs_theme`] with default Yami Dark appearance settings and the requested
/// `font_scale`. Non-finite `font_scale` values fall back to `1.0`, and finite values are clamped
/// to `[0.5, 2.5]`.
pub fn apply_yami_theme(ctx: &egui::Context, font_scale: f32) {
    let cfg = UiConfig {
        font_scale,
        ..UiConfig::default()
    };
    apply_obs_theme(ctx, &cfg);
}

/// Populates an [`egui::Style`] with the resolved [`ThemePalette`], [`UiDensity`] spacing metrics,
/// and font-scaled typography.
fn configure_obs_style(style: &mut Style, palette: &ThemePalette, density: UiDensity, scale: f32) {
    style
        .text_styles
        .insert(TextStyle::Small, FontId::new(11.0 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(13.0 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::new(13.0 * scale, FontFamily::Proportional));
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0 * scale, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(16.0 * scale, FontFamily::Proportional),
    );

    match density {
        UiDensity::Classic => {
            style.spacing.item_spacing = egui::vec2(5.0, 3.0);
            style.spacing.button_padding = egui::vec2(6.0, 2.5);
            style.spacing.window_margin = Margin::same(6);
            style.spacing.indent = 12.0;
            style.spacing.interact_size = egui::vec2(32.0, 20.0);
        }
        UiDensity::Compact => {
            style.spacing.item_spacing = egui::vec2(4.0, 2.5);
            style.spacing.button_padding = egui::vec2(5.5, 2.0);
            style.spacing.window_margin = Margin::same(5);
            style.spacing.indent = 11.0;
            style.spacing.interact_size = egui::vec2(30.0, 19.0);
        }
        UiDensity::Normal => {
            style.spacing.item_spacing = egui::vec2(6.0, 4.0);
            style.spacing.button_padding = egui::vec2(8.0, 4.0);
            style.spacing.window_margin = Margin::same(8);
            style.spacing.indent = 14.0;
            style.spacing.interact_size = egui::vec2(36.0, 22.0);
        }
        UiDensity::Comfortable => {
            style.spacing.item_spacing = egui::vec2(9.0, 6.0);
            style.spacing.button_padding = egui::vec2(11.0, 6.0);
            style.spacing.window_margin = Margin::same(11);
            style.spacing.indent = 18.0;
            style.spacing.interact_size = egui::vec2(42.0, 26.0);
        }
    }
    style.spacing.slider_width = 140.0;
    style.spacing.combo_width = 140.0;

    let mut visuals = if palette.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let radius = CornerRadius::same(4);

    visuals.dark_mode = palette.is_dark;
    visuals.text_options.font_hinting = true;
    visuals.text_options.subpixel_binning = false;
    visuals.override_text_color = None;
    visuals.panel_fill = palette.bg_window;
    visuals.window_fill = palette.bg_base;
    visuals.window_stroke = Stroke::new(1.0, palette.grey5);
    visuals.window_corner_radius = CornerRadius::same(6);
    visuals.menu_corner_radius = radius;
    visuals.extreme_bg_color = palette.bg_preview;
    visuals.faint_bg_color = palette.grey5;
    visuals.hyperlink_color = palette.primary_lighter;
    visuals.warn_fg_color = palette.yellow;
    visuals.error_fg_color = palette.red;
    visuals.selection.bg_fill = palette.primary;
    visuals.selection.stroke = Stroke::new(1.0, palette.primary_lighter);
    visuals.slider_trailing_fill = true;

    visuals.widgets.noninteractive.bg_fill = palette.bg_base;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_base;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.grey5);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.noninteractive.corner_radius = radius;
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = palette.input_bg;
    visuals.widgets.inactive.weak_bg_fill = palette.input_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.subtle_border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.inactive.corner_radius = radius;
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = palette.button_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.button_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.input_border);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.hovered.corner_radius = radius;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = palette.primary;
    visuals.widgets.active.weak_bg_fill = palette.primary;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.primary_lighter);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.text_on_primary);
    visuals.widgets.active.corner_radius = radius;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = palette.grey5;
    visuals.widgets.open.weak_bg_fill = palette.grey5;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, palette.primary_light);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.open.corner_radius = radius;
    visuals.widgets.open.expansion = 0.0;

    style.visuals = visuals;
}

/// Builds an [`egui_dock::Style`] styled with an arbitrary [`ThemePalette`].
#[must_use]
pub fn dock_style_for_palette(style: &Style, palette: &ThemePalette) -> egui_dock::Style {
    let mut dock = egui_dock::Style::from_egui(style);

    let top_rounding = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    let bottom_rounding = CornerRadius {
        nw: 0,
        ne: 0,
        sw: 6,
        se: 6,
    };

    dock.main_surface_border_stroke = Stroke::new(1.0, palette.grey5);
    dock.main_surface_border_rounding = CornerRadius::same(6);

    dock.separator.width = 4.0;
    dock.separator.extra_interact_width = 4.0;
    dock.separator.color_idle = palette.bg_window;
    dock.separator.color_hovered = palette.primary_light;
    dock.separator.color_dragged = palette.primary_lighter;

    dock.tab_bar.bg_fill = palette.grey5;
    dock.tab_bar.height = 26.0;
    dock.tab_bar.inner_margin = Margin::ZERO;
    dock.tab_bar.hline_color = palette.bg_window;
    dock.tab_bar.corner_radius = top_rounding;

    dock.tab.hline_below_active_tab_name = true;
    dock.tab.spacing = 2.0;

    dock.tab.active.bg_fill = palette.bg_base;
    dock.tab.active.outline_color = palette.grey5;
    dock.tab.active.text_color = palette.text;
    dock.tab.active.corner_radius = top_rounding;

    dock.tab.focused.bg_fill = palette.bg_base;
    dock.tab.focused.outline_color = palette.primary_light;
    dock.tab.focused.text_color = palette.text;
    dock.tab.focused.corner_radius = top_rounding;

    dock.tab.inactive.bg_fill = palette.grey5;
    dock.tab.inactive.outline_color = palette.bg_window;
    dock.tab.inactive.text_color = palette.text_muted;
    dock.tab.inactive.corner_radius = top_rounding;

    dock.tab.hovered.bg_fill = palette.input_bg;
    dock.tab.hovered.outline_color = palette.input_border;
    dock.tab.hovered.text_color = palette.text;
    dock.tab.hovered.corner_radius = top_rounding;

    dock.tab.active_with_kb_focus = dock.tab.focused.clone();
    dock.tab.focused_with_kb_focus = dock.tab.focused.clone();
    dock.tab.inactive_with_kb_focus = dock.tab.hovered.clone();

    dock.tab.tab_body.bg_fill = palette.bg_base;
    dock.tab.tab_body.stroke = Stroke::new(1.0, palette.grey5);
    dock.tab.tab_body.inner_margin = Margin::same(6);
    dock.tab.tab_body.corner_radius = bottom_rounding;

    dock.buttons.close_tab_color = palette.text_muted;
    dock.buttons.close_tab_active_color = palette.text;
    dock.buttons.close_tab_bg_fill = palette.button_hover;
    dock.buttons.add_tab_color = palette.text_muted;
    dock.buttons.add_tab_active_color = palette.text;
    dock.buttons.add_tab_bg_fill = palette.button_hover;

    dock.overlay.selection_color = Color32::from_rgba_unmultiplied(
        palette.primary.r(),
        palette.primary.g(),
        palette.primary.b(),
        110,
    );
    dock.overlay.button_color = palette.text_on_primary;
    dock.overlay.button_border_stroke = Stroke::new(1.0, palette.primary_light);

    dock
}

/// Builds an [`egui_dock::Style`] styled with the OBS Studio Yami dark palette.
#[must_use]
pub fn yami_dock_style(style: &Style) -> egui_dock::Style {
    dock_style_for_palette(style, &ThemePalette::yami_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yami_color_constants_match_obs_hex_spec() {
        assert_eq!(BG_WINDOW, Color32::from_rgb(0x1D, 0x1F, 0x26));
        assert_eq!(BG_BASE, Color32::from_rgb(0x27, 0x2A, 0x33));
        assert_eq!(BG_PREVIEW, Color32::from_rgb(0x13, 0x14, 0x1A));
        assert_eq!(GREY5, Color32::from_rgb(0x32, 0x35, 0x40));
        assert_eq!(SUBTLE_BORDER, Color32::from_rgb(0x38, 0x3C, 0x4A));
        assert_eq!(INPUT_BG, Color32::from_rgb(0x3C, 0x40, 0x4D));
        assert_eq!(BUTTON_HOVER, Color32::from_rgb(0x46, 0x4B, 0x59));
        assert_eq!(INPUT_BORDER, Color32::from_rgb(0x5B, 0x62, 0x73));
        assert_eq!(PRIMARY, Color32::from_rgb(0x28, 0x4C, 0xB8));
        assert_eq!(PRIMARY_LIGHT, Color32::from_rgb(0x47, 0x6B, 0xD7));
        assert_eq!(PRIMARY_LIGHTER, Color32::from_rgb(0x71, 0x8C, 0xDC));
        assert_eq!(TEXT, Color32::from_rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(TEXT_MUTED, Color32::from_rgb(0x96, 0x96, 0x96));
        assert_eq!(GREEN, Color32::from_rgb(0x37, 0xD2, 0x47));
        assert_eq!(GREEN_BG, Color32::from_rgb(0x17, 0x64, 0x1E));
        assert_eq!(YELLOW, Color32::from_rgb(0xE5, 0xAF, 0x24));
        assert_eq!(YELLOW_BG, Color32::from_rgb(0x6E, 0x52, 0x0D));
        assert_eq!(RED, Color32::from_rgb(0xE3, 0x3B, 0x57));
        assert_eq!(RED_BG, Color32::from_rgb(0x7D, 0x12, 0x24));
        assert_eq!(TEAL, Color32::from_rgb(0x09, 0x81, 0xB4));
        assert_eq!(PURPLE, Color32::from_rgb(0x5B, 0x34, 0xBF));
        assert_eq!(SELECT_RED, Color32::from_rgb(0xFF, 0x00, 0x00));
        assert_eq!(HOVER_BLUE, Color32::from_rgb(0x00, 0x7F, 0xFF));
        assert_eq!(CROP_GREEN, Color32::from_rgb(0x00, 0xFF, 0x00));
        assert_eq!(SNAP_CYAN, Color32::from_rgb(0x00, 0xFF, 0xFF));
    }

    #[test]
    fn obs_themes_produce_distinct_palettes_and_support_reverse_dns_ids() {
        let yami = ThemePalette::for_obs_theme("Yami", "Default");
        let grey = ThemePalette::for_obs_theme("Yami", "Grey");
        let light = ThemePalette::for_obs_theme("Yami", "Light");
        let classic = ThemePalette::for_obs_theme("Yami", "Classic");
        let rachni = ThemePalette::for_obs_theme("Yami", "Rachni");
        let acri = ThemePalette::for_obs_theme("Acri", "Default");
        let dark = ThemePalette::for_obs_theme("Dark", "Default");
        let sys_dark = ThemePalette::system_for_dark_mode(true);
        let sys_light = ThemePalette::system_for_dark_mode(false);

        // Reverse-DNS OBS 32 identifiers map identically to display names.
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Yami", ""),
            yami
        );
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Yami", "com.obsproject.Yami.Grey"),
            grey
        );
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Yami", "com.obsproject.Yami.Light"),
            light
        );
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Yami", "com.obsproject.Yami.Classic"),
            classic
        );
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Yami", "com.obsproject.Yami.Rachni"),
            rachni
        );
        assert_eq!(
            ThemePalette::for_obs_theme("com.obsproject.Acri", "Default"),
            acri
        );
        assert_eq!(ThemePalette::for_obs_theme("Light", "Default"), light);
        assert_eq!(ThemePalette::for_obs_theme("Grey", "Default"), grey);

        // Dark vs Light mode flags.
        assert!(yami.is_dark);
        assert!(grey.is_dark);
        assert!(!light.is_dark);
        assert!(classic.is_dark);
        assert!(rachni.is_dark);
        assert!(acri.is_dark);
        assert!(dark.is_dark);
        assert!(sys_dark.is_dark);
        assert!(!sys_light.is_dark);

        // Exact key colors match the OBS 32 palette specification.
        assert_eq!(yami.bg_window, Color32::from_rgb(0x1D, 0x1F, 0x26));
        assert_eq!(grey.bg_window, Color32::from_rgb(0x3A, 0x39, 0x3A));
        assert_eq!(grey.bg_base, Color32::from_rgb(0x1F, 0x1E, 0x1F));
        assert_eq!(grey.bg_preview, Color32::from_rgb(0x4C, 0x4C, 0x4C));
        assert_eq!(light.bg_window, Color32::from_rgb(0xE5, 0xE7, 0xEB));
        assert_eq!(light.bg_base, Color32::from_rgb(0xF3, 0xF4, 0xF6));
        assert_eq!(light.input_bg, Color32::from_rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(light.text, Color32::from_rgb(0x11, 0x18, 0x27));
        assert_eq!(classic.bg_window, Color32::from_rgb(0x3A, 0x39, 0x3A));
        assert_eq!(classic.primary, Color32::from_rgb(0x19, 0x34, 0x4C));
        assert_eq!(rachni.bg_window, Color32::from_rgb(0x23, 0x26, 0x29));
        assert_eq!(rachni.primary, Color32::from_rgb(0x3D, 0xAE, 0xE9));
        assert_eq!(acri.bg_window, Color32::from_rgb(0x18, 0x18, 0x19));
        assert_eq!(acri.primary, Color32::from_rgb(0x9B, 0x59, 0xB6));
        assert_eq!(dark.bg_window, Color32::from_rgb(0x18, 0x1A, 0x1F));

        // All 9 resolved palettes are pairwise visually distinct.
        let all = [
            yami, grey, light, classic, rachni, acri, dark, sys_dark, sys_light,
        ];
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                assert_ne!(
                    (all[i].bg_window, all[i].bg_base, all[i].primary),
                    (all[j].bg_window, all[j].bg_base, all[j].primary),
                    "palettes {i} and {j} should be visually distinct"
                );
            }
        }
    }

    #[test]
    fn apply_obs_theme_roundtrips_active_palette_and_switches_light_dark_visuals() {
        let ctx = egui::Context::default();
        // Before applying, active_palette safely falls back to Yami Default.
        assert_eq!(active_palette(&ctx), ThemePalette::yami_default());

        // Apply Yami Light -> light visuals & light palette stored in ctx.
        let light_cfg = UiConfig {
            theme: "Yami".to_owned(),
            theme_variant: "Light".to_owned(),
            density: UiDensity::Comfortable,
            font_scale: 1.25,
            ..UiConfig::default()
        };
        apply_obs_theme(&ctx, &light_cfg);

        let pal = active_palette(&ctx);
        assert_eq!(pal, ThemePalette::yami_light());
        assert!(!pal.is_dark);

        let style = ctx.global_style();
        assert!(!style.visuals.dark_mode);
        assert_eq!(style.visuals.panel_fill, pal.bg_window);
        assert_eq!(style.visuals.window_fill, pal.bg_base);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, pal.input_bg);
        assert_eq!(style.visuals.widgets.noninteractive.fg_stroke.color, pal.text);
        assert!((style.text_styles[&TextStyle::Body].size - 13.0 * 1.25).abs() < 1e-4);

        // Switch live to Acri -> dark visuals & Acri palette stored in ctx.
        let acri_cfg = UiConfig {
            theme: "Acri".to_owned(),
            theme_variant: "Default".to_owned(),
            density: UiDensity::Compact,
            font_scale: 1.0,
            ..UiConfig::default()
        };
        apply_obs_theme(&ctx, &acri_cfg);
        assert_eq!(active_palette(&ctx), ThemePalette::acri());
        assert!(ctx.global_style().visuals.dark_mode);
        assert_eq!(ctx.global_style().visuals.panel_fill, ThemePalette::acri().bg_window);
        assert_eq!(ctx.global_style().visuals.selection.bg_fill, ThemePalette::acri().primary);
    }

    #[test]
    fn density_presets_scale_spacing_and_margins_monotonically() {
        let ctx = egui::Context::default();

        let apply_density = |density: UiDensity| {
            apply_obs_theme(
                &ctx,
                &UiConfig {
                    density,
                    ..UiConfig::default()
                },
            );
            ctx.global_style().spacing.clone()
        };

        let compact = apply_density(UiDensity::Compact);
        let classic = apply_density(UiDensity::Classic);
        let normal = apply_density(UiDensity::Normal);
        let comfortable = apply_density(UiDensity::Comfortable);

        assert!(compact.item_spacing.x < normal.item_spacing.x);
        assert!(compact.item_spacing.y < normal.item_spacing.y);
        assert!(normal.item_spacing.x < comfortable.item_spacing.x);
        assert!(normal.item_spacing.y < comfortable.item_spacing.y);

        assert!(compact.button_padding.x < normal.button_padding.x);
        assert!(normal.button_padding.x < comfortable.button_padding.x);

        assert!(compact.window_margin.left < normal.window_margin.left);
        assert!(normal.window_margin.left < comfortable.window_margin.left);

        assert!(classic.item_spacing.y < normal.item_spacing.y);
        assert!(classic.interact_size.y < normal.interact_size.y);
        assert!(normal.interact_size.y < comfortable.interact_size.y);
    }

    #[test]
    fn preview_override_slots_roundtrip_and_clear_cleanly() {
        let ctx = egui::Context::default();
        assert!(preview_theme_override(&ctx).is_none());
        assert!(preview_accessibility_override(&ctx).is_none());

        let cfg = UiConfig {
            theme: "Acri".to_owned(),
            ..UiConfig::default()
        };
        set_preview_theme_override(&ctx, Some(cfg.clone()));
        assert_eq!(preview_theme_override(&ctx), Some(cfg));
        set_preview_theme_override(&ctx, None);
        assert!(preview_theme_override(&ctx).is_none());

        let acc = AccessibilityConfig::color_blind_preset();
        set_preview_accessibility_override(&ctx, Some(acc.clone()));
        assert_eq!(preview_accessibility_override(&ctx), Some(acc));
        set_preview_accessibility_override(&ctx, None);
        assert!(preview_accessibility_override(&ctx).is_none());
    }

    #[test]
    fn apply_yami_theme_sets_visuals_and_clamps_font_scale() {
        let ctx = egui::Context::default();
        apply_yami_theme(&ctx, 1.5);

        let style = ctx.global_style();
        assert!(style.visuals.dark_mode);
        assert_eq!(style.visuals.panel_fill, BG_WINDOW);
        assert_eq!(style.visuals.window_fill, BG_BASE);
        assert_eq!(style.visuals.extreme_bg_color, BG_PREVIEW);
        assert_eq!(style.visuals.selection.bg_fill, PRIMARY);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, INPUT_BG);
        assert_eq!(
            style.visuals.widgets.inactive.bg_stroke,
            Stroke::new(1.0, SUBTLE_BORDER)
        );
        assert_eq!(
            style.visuals.widgets.inactive.corner_radius,
            CornerRadius::same(4)
        );
        assert_eq!(style.visuals.widgets.hovered.bg_fill, BUTTON_HOVER);
        assert_eq!(style.visuals.widgets.active.bg_fill, PRIMARY);
        assert!((style.text_styles[&TextStyle::Body].size - 19.5).abs() < 1e-4);

        // Non-finite scale sanitizes to 1.0 and extreme scales clamp to [0.5, 2.5].
        apply_yami_theme(&ctx, f32::NAN);
        assert!((ctx.global_style().text_styles[&TextStyle::Body].size - 13.0).abs() < 1e-4);

        apply_yami_theme(&ctx, 10.0);
        assert!(
            (ctx.global_style().text_styles[&TextStyle::Body].size - (13.0 * MAX_FONT_SCALE))
                .abs()
                < 1e-4
        );

        apply_yami_theme(&ctx, 0.1);
        assert!(
            (ctx.global_style().text_styles[&TextStyle::Body].size - (13.0 * MIN_FONT_SCALE))
                .abs()
                < 1e-4
        );
    }

    #[test]
    fn yami_dock_style_uses_yami_palette() {
        let ctx = egui::Context::default();
        apply_yami_theme(&ctx, 1.0);
        let style = ctx.global_style();
        let dock = yami_dock_style(&style);

        assert_eq!(dock.tab_bar.bg_fill, GREY5);
        assert_eq!(dock.tab.tab_body.bg_fill, BG_BASE);
        assert_eq!(dock.tab.active.bg_fill, BG_BASE);
        assert_eq!(dock.tab.active.text_color, TEXT);
        assert_eq!(dock.tab.inactive.text_color, TEXT_MUTED);
        assert_eq!(dock.separator.color_idle, BG_WINDOW);
        assert_eq!(dock.separator.color_hovered, PRIMARY_LIGHT);
    }

    #[test]
    fn native_font_definitions_prepend_native_and_preserve_fallbacks() {
        assert!(build_native_font_definitions(None, None).is_none());

        let defs = build_native_font_definitions(Some(b"fake-prop"), Some(b"fake-mono"))
            .expect("should build definitions when font bytes exist");

        let prop_family = &defs.families[&FontFamily::Proportional];
        assert_eq!(prop_family[0], NATIVE_PROPORTIONAL_FONT);
        assert!(
            prop_family.len() > 1,
            "default egui fallback fonts must remain after native proportional font"
        );

        let mono_family = &defs.families[&FontFamily::Monospace];
        assert_eq!(mono_family[0], NATIVE_MONOSPACE_FONT);
        assert!(
            mono_family.len() > 1,
            "default egui fallback fonts must remain after native monospace font"
        );
    }

    #[test]
    fn native_font_definitions_insert_cjk_fallback_after_primary_fonts() {
        let defs = build_native_font_definitions_with_cjk(
            Some(b"fake-prop"),
            Some(b"fake-mono"),
            Some(b"fake-cjk"),
        )
        .expect("should build definitions when CJK font exists");

        let prop_family = &defs.families[&FontFamily::Proportional];
        assert_eq!(prop_family[0], NATIVE_PROPORTIONAL_FONT);
        assert_eq!(prop_family[1], NATIVE_CJK_FONT);

        let mono_family = &defs.families[&FontFamily::Monospace];
        assert_eq!(mono_family[0], NATIVE_MONOSPACE_FONT);
        assert_eq!(mono_family[1], NATIVE_CJK_FONT);

        let cjk_only = build_native_font_definitions_with_cjk(None, None, Some(b"fake-cjk"))
            .expect("should build definitions with CJK font alone");
        assert_eq!(cjk_only.families[&FontFamily::Proportional][0], NATIVE_CJK_FONT);
        assert_eq!(cjk_only.families[&FontFamily::Monospace][0], NATIVE_CJK_FONT);
    }

    #[test]
    fn install_native_fonts_is_idempotent_per_context() {
        let ctx = egui::Context::default();
        install_native_fonts(&ctx);
        install_native_fonts(&ctx);

        let installed = ctx.data(|d| {
            d.get_temp::<bool>(Id::unique("robs_native_fonts_installed"))
                .unwrap_or(false)
        });
        assert!(installed);
        let (hinting, subpixel) = {
            let style = ctx.global_style();
            (
                style.visuals.text_options.font_hinting,
                style.visuals.text_options.subpixel_binning,
            )
        };
        assert!(hinting, "font hinting must be enabled for crisp text");
        assert!(
            !subpixel,
            "subpixel binning must be disabled to prevent blurry desktop text"
        );
    }
}
