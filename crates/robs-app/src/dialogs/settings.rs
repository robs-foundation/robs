//! Full 1:1 OBS Studio 32.0.2 9-tab Settings dialog for `robs-app`.
//!
//! Renders the classic left-sidebar (`145px`) + right-scroll-page + pinned `OK | Cancel | Apply`
//! Settings window covering all nine OBS Studio configuration pages:
//! 1. **General** - language, updates, output confirmations & auto-record/replay, source snapping,
//!    projectors, system tray, preview overflow/guides, importers, Studio Mode, and Multiview
//! 2. **Appearance** - theme family, variant, density, font scaling, and workspace chrome toggles
//! 3. **Stream** - [`ServiceRegistry`] service & server selectors, custom server, authentication,
//!    bandwidth test, Twitch add-ons, Multitrack Video / Enhanced Broadcasting, and WHIP simulcast
//! 4. **Output** - Simple mode and full 4-sub-tab Advanced mode (`Streaming`, `Recording`,
//!    `Audio`, `Replay Buffer`) including Standard & Custom FFmpeg recording and file splitting
//! 5. **Audio** - sample rate, channel layout, global desktop & mic/aux device pickers, meter
//!    decay/peak type, monitoring device, audio ducking, and low-latency buffering
//! 6. **Video** - base/output resolutions with live aspect-ratio readouts, downscale filter, and
//!    Common / Integer / Fractional FPS modes
//! 7. **Hotkeys** - grouped interactive key recorder (`General / Outputs`, `Scenes`, `Sources`,
//!    `Transitions`) with name filter, Filter-by-Hotkey capture, multi-combo support, and conflict badges
//! 8. **Accessibility** - preset selector (`Default`, `Color Blind`, `Custom`) and all 9 editable
//!    OBS source-border and active/inactive audio-meter sRGB color pickers
//! 9. **Advanced** - process priority, video renderer/color/HDR nits, recording formatting/remux,
//!    stream delay with live memory estimate, auto-reconnect, network IP/congestion/pacing,
//!    browser hardware acceleration, hotkey focus behavior, and live OBS WebSocket v5 server control.

use std::collections::HashSet;

use egui::{RichText, Sense, Vec2};
use robs_capture::{CaptureKind, CaptureTarget};
use robs_core::{
    AccessibilityConfig, AccessibilityPreset, AdvancedRecType, ColorFormat, ColorRange, ColorSpace,
    FpsType, GlobalConfig, HotkeyAction, HotkeyBinding, HotkeyFocusType, IpFamily, KeyCombination,
    KeyModifiers, MeterDecayRate, OutputMode, PeakMeterType, ProcessPriority, ProfileConfig,
    ScaleType, SceneId, SourceId, SpeakerLayout, SplitFileMode, TransitionId, UiDensity,
};
use robs_media::ServiceRegistry;

use crate::i18n::{
    UiLanguage, active_language, set_active_language, set_preview_language_override, tr,
    tr_hotkey_label, tr_target_label,
};
use crate::icons::{Icon, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::{SettingsTab, UiState};
use crate::theme::{
    GREEN, PRIMARY, TEXT_MUTED, YELLOW, active_palette, apply_obs_theme,
    set_preview_accessibility_override, set_preview_theme_override,
};

/// Standard OBS Studio resolution presets offered in the Video settings tab.
pub const RESOLUTION_PRESETS: &[(&str, u32, u32)] = &[
    ("3840x2160 (4K UHD)", 3840, 2160),
    ("2560x1440 (1440p)", 2560, 1440),
    ("1920x1080 (1080p)", 1920, 1080),
    ("1536x864", 1536, 864),
    ("1366x768", 1366, 768),
    ("1280x720 (720p)", 1280, 720),
    ("1152x648", 1152, 648),
    ("1024x576", 1024, 576),
    ("960x540", 960, 540),
    ("852x480", 852, 480),
    ("640x360", 640, 360),
    ("1080x1920 (9:16 Vertical)", 1080, 1920),
];

/// Core OBS Studio frame-rate presets `(label, numerator, denominator)`.
pub const FPS_PRESETS: &[(&str, u32, u32)] = &[
    ("24", 24, 1),
    ("29.97", 30_000, 1001),
    ("30", 30, 1),
    ("59.94", 60_000, 1001),
    ("60", 60, 1),
    ("120", 120, 1),
];

/// Complete OBS Studio 32.0.2 Common FPS Values list `(label, numerator, denominator)`.
pub const COMMON_FPS_VALUES: &[(&str, u32, u32)] = &[
    ("10", 10, 1),
    ("20", 20, 1),
    ("24 NTSC", 24_000, 1001),
    ("25 PAL", 25, 1),
    ("29.97", 30_000, 1001),
    ("30", 30, 1),
    ("48", 48, 1),
    ("50 PAL", 50, 1),
    ("59.94", 60_000, 1001),
    ("60", 60, 1),
    ("120", 120, 1),
    ("144", 144, 1),
    ("240", 240, 1),
    ("360", 360, 1),
];

/// All 9 OBS Studio Simple-mode recording container formats `(setting_value, display_label)`.
pub const RECORDING_FORMATS: &[(&str, &str)] = &[
    ("hybrid_mp4", "Hybrid MP4 (.mp4)"),
    ("fragmented_mp4", "Fragmented MP4 (.mp4)"),
    ("hybrid_mov", "Hybrid MOV (.mov)"),
    ("fragmented_mov", "Fragmented MOV (.mov)"),
    ("mkv", "Matroska Video (.mkv)"),
    ("mp4", "MPEG-4 (.mp4)"),
    ("mov", "QuickTime (.mov)"),
    ("flv", "Flash Video (.flv)"),
    ("mpegts", "MPEG-TS (.ts)"),
];

/// All 10 OBS Studio Advanced-mode recording container formats `(setting_value, display_label)`.
pub const ADVANCED_RECORDING_FORMATS: &[(&str, &str)] = &[
    ("hybrid_mp4", "Hybrid MP4 (.mp4)"),
    ("fragmented_mp4", "Fragmented MP4 (.mp4)"),
    ("hybrid_mov", "Hybrid MOV (.mov)"),
    ("fragmented_mov", "Fragmented MOV (.mov)"),
    ("mkv", "Matroska Video (.mkv)"),
    ("mp4", "MPEG-4 (.mp4)"),
    ("mov", "QuickTime (.mov)"),
    ("flv", "Flash Video (.flv)"),
    ("mpegts", "MPEG-TS (.ts)"),
    ("hls", "HLS (.m3u8)"),
];

/// All 10 OBS Studio Multiview layout presets `(index, display_label)`.
pub const MULTIVIEW_LAYOUTS: &[(u32, &str)] = &[
    (0, "Horizontal, Top (8 Scenes)"),
    (1, "Horizontal, Bottom (8 Scenes)"),
    (2, "Vertical, Left (8 Scenes)"),
    (3, "Vertical, Right (8 Scenes)"),
    (4, "Horizontal, Top (24 Scenes)"),
    (5, "Horizontal, Top (18 Scenes)"),
    (6, "Scenes Only (9 Scenes)"),
    (7, "Scenes Only (16 Scenes)"),
    (8, "Scenes Only (25 Scenes)"),
    (9, "Scenes Only (4 Scenes)"),
];

/// Supported UI language locales `(locale_tag, display_label)`.
const LANGUAGE_OPTIONS: &[(&str, &str)] = &[
    ("en-US", "English (en-US)"),
    ("it-IT", "Italiano (it-IT)"),
    ("de-DE", "Deutsch (de-DE)"),
    ("es-ES", "Espanol (es-ES)"),
    ("fr-FR", "Francais (fr-FR)"),
    ("ja-JP", "Japanese (ja-JP)"),
    ("ko-KR", "Korean (ko-KR)"),
    ("pt-BR", "Portugues - Brasil (pt-BR)"),
    ("zh-CN", "简体中文 (zh-CN)"),
];

/// Supported update release channels `(id, display_label)`.
const UPDATE_CHANNELS: &[(&str, &str)] = &[
    ("stable", "Stable (Default)"),
    ("beta", "Beta"),
    ("rc", "Release Candidate (RC)"),
];

/// Appearance theme families.
const THEME_OPTIONS: &[&str] = &["Yami", "Dark", "Grey", "Acri", "Light", "System"];

/// Appearance style / variant options.
const THEME_VARIANTS: &[&str] = &["Default", "Grey", "Light", "Classic", "Rachni"];

/// Twitch chat add-on choices `(value, display_label)`.
const TWITCH_ADDONS: &[(&str, &str)] = &[
    ("None", "None"),
    ("BTTV", "BetterTTV"),
    ("FFZ", "FrankerFaceZ"),
    ("BTTV + FFZ", "BetterTTV & FrankerFaceZ"),
];

/// Simple-mode video encoder choices `(id, display_label)`.
const SIMPLE_VIDEO_ENCODERS: &[(&str, &str)] = &[
    ("x264", "Software (x264)"),
    ("nvenc_h264", "Hardware (NVENC, H.264)"),
    ("nvenc_hevc", "Hardware (NVENC, HEVC)"),
    ("nvenc_av1", "Hardware (NVENC, AV1)"),
    ("qsv_h264", "Hardware (QSV, H.264)"),
    ("amf_h264", "Hardware (AMF, H.264)"),
];

/// Simple-mode audio encoder choices `(id, display_label)`.
const SIMPLE_AUDIO_ENCODERS: &[(&str, &str)] = &[
    ("aac", "FFmpeg AAC"),
    ("opus", "FFmpeg Opus"),
    ("pcm", "PCM (16-bit)"),
];

/// Simple-mode recording quality presets.
const SIMPLE_REC_QUALITIES: &[&str] = &[
    "Same as stream",
    "High Quality, Medium File Size",
    "Indistinguishable Quality, Large File Size",
    "Lossless Quality, Tremendously Large File Size",
];

/// Advanced-mode video encoder choices `(id, display_label)`.
const ADV_VIDEO_ENCODERS: &[(&str, &str)] = &[
    ("obs_x264", "x264"),
    ("jim_nvenc", "NVIDIA NVENC H.264"),
    ("jim_hevc_nvenc", "NVIDIA NVENC HEVC"),
    ("jim_av1_nvenc", "NVIDIA NVENC AV1"),
    ("obs_qsv11", "QuickSync H.264"),
    ("h264_texture_amf", "AMD HW H.264"),
];

/// Advanced-mode audio encoder choices `(id, display_label)`.
const ADV_AUDIO_ENCODERS: &[(&str, &str)] = &[
    ("ffmpeg_aac", "FFmpeg AAC"),
    ("ffmpeg_opus", "FFmpeg Opus"),
    ("ffmpeg_pcm_s16le", "FFmpeg PCM (16-bit)"),
];

/// Standard x264 / hardware encoder speed presets.
const ENCODER_PRESETS: &[&str] = &[
    "ultrafast",
    "superfast",
    "veryfast",
    "faster",
    "fast",
    "medium",
    "slow",
    "slower",
    "veryslow",
    "p1",
    "p2",
    "p3",
    "p4",
    "p5",
    "p6",
    "p7",
];

/// Video encoder rate control modes.
const RATE_CONTROL_MODES: &[&str] = &["CBR", "VBR", "CQP", "CRF", "Lossless"];

/// Hardware NVENC speed/quality preset choices `(value, OBS Studio 32 display_label)`.
const NVENC_PRESETS: &[(&str, &str)] = &[
    ("p1", "P1: Fastest (Lowest Quality)"),
    ("p2", "P2: Faster (Lower Quality)"),
    ("p3", "P3: Fast (Low Quality)"),
    ("p4", "P4: Medium (Medium Quality)"),
    ("p5", "P5: Slow (Good Quality)"),
    ("p6", "P6: Slower (Better Quality)"),
    ("p7", "P7: Slowest (Best Quality)"),
];

/// Hardware NVENC tuning choices `(value, OBS Studio 32 display_label)`.
const NVENC_TUNINGS: &[(&str, &str)] = &[
    ("hq", "High Quality"),
    ("ll", "Low Latency"),
    ("ull", "Ultra Low Latency"),
];

/// Hardware NVENC multipass mode choices `(value, OBS Studio 32 display_label)`.
const NVENC_MULTIPASS_MODES: &[(&str, &str)] = &[
    ("disabled", "Single Pass"),
    ("qres", "Two Passes (Quarter Resolution)"),
    ("fullres", "Two Passes (Full Resolution)"),
];

/// Video codec profile choices.
const VIDEO_PROFILES: &[&str] = &["(None)", "baseline", "main", "high", "main10"];

/// Returns `true` if `encoder_id` refers to an NVIDIA NVENC hardware video encoder.
fn is_nvenc_encoder_id(encoder_id: &str) -> bool {
    let lower = encoder_id.to_ascii_lowercase();
    lower.contains("nvenc")
}

/// Video encoder tune choices.
const VIDEO_TUNES: &[&str] = &[
    "(None)",
    "film",
    "animation",
    "grain",
    "stillimage",
    "fastdecode",
    "zerolatency",
    "hq",
    "ll",
    "ull",
];

/// Custom FFmpeg container format choices.
const FFMPEG_FORMATS: &[&str] = &["mp4", "mkv", "mov", "flv", "mpegts", "webm", "avi"];

/// Complete OBS Studio audio bitrate choices in Kbps.
const AUDIO_BITRATES_KBPS: &[u32] = &[32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];

/// Supported graphics renderer choices in Advanced -> Video.
const RENDERER_OPTIONS: &[&str] = &["wgpu (Auto)", "DX12", "Vulkan", "Metal"];

/// Sub-tabs shown inside the Output settings page when [`OutputMode::Advanced`] is active.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum AdvancedOutputTab {
    /// Streaming track, Twitch VOD track, rescale, and encoder settings.
    #[default]
    Streaming,
    /// Recording type (`Standard` / `Custom FFmpeg`), path, format, file splitting, and encoder settings.
    Recording,
    /// Per-track audio bitrates (`32..=320 Kbps`) and custom track names for tracks 1 through 6.
    Audio,
    /// Replay buffer toggle, duration, memory limit, and filename prefix/suffix.
    ReplayBuffer,
}

impl AdvancedOutputTab {
    /// All four OBS Advanced Output sub-tabs in canonical order.
    pub const ALL: [AdvancedOutputTab; 4] = [
        Self::Streaming,
        Self::Recording,
        Self::Audio,
        Self::ReplayBuffer,
    ];

    /// Returns the human-readable sub-tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Streaming => "Streaming",
            Self::Recording => "Recording",
            Self::Audio => "Audio",
            Self::ReplayBuffer => "Replay Buffer",
        }
    }
}

/// Lightweight snapshot of active scene collection entities used to populate the Hotkeys tab.
#[derive(Clone, Debug, Default)]
struct HotkeyCollectionSnapshot {
    scenes: Vec<(SceneId, String)>,
    sources: Vec<(SourceId, String)>,
    transitions: Vec<(TransitionId, String)>,
}

/// Logical grouping for bindings in the Hotkeys settings tab.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum HotkeyGroup {
    General,
    Scenes,
    Sources,
    Transitions,
}

/// Transient draft state held in egui memory while the Settings dialog is open.
#[derive(Clone, Debug)]
struct SettingsDialogState {
    initialized: bool,
    global: GlobalConfig,
    profile: ProfileConfig,
    saved_global: GlobalConfig,
    saved_profile: ProfileConfig,
    adv_output_tab: AdvancedOutputTab,
    show_stream_key: bool,
    show_auth_password: bool,
    show_ws_password: bool,
    ws_status_message: Option<String>,
    audio_output_devices: Vec<CaptureTarget>,
    audio_input_devices: Vec<CaptureTarget>,
    hotkey_snapshot: HotkeyCollectionSnapshot,
    /// Active key-recording target `(binding_id, combo_slot_index)`.
    /// `None` slot index appends a new combo; `Some(idx)` replaces that slot.
    recording_hotkey: Option<(String, Option<usize>)>,
    /// Whether the `"Filter by Hotkey"` button is currently listening for a key chord.
    capturing_filter_hotkey: bool,
    /// Optional key chord filter captured by `"Filter by Hotkey"`.
    hotkey_filter_combo: Option<KeyCombination>,
}

impl Default for SettingsDialogState {
    fn default() -> Self {
        Self {
            initialized: false,
            global: GlobalConfig::default(),
            profile: ProfileConfig::default(),
            saved_global: GlobalConfig::default(),
            saved_profile: ProfileConfig::default(),
            adv_output_tab: AdvancedOutputTab::Streaming,
            show_stream_key: false,
            show_auth_password: false,
            show_ws_password: false,
            ws_status_message: None,
            audio_output_devices: Vec::new(),
            audio_input_devices: Vec::new(),
            hotkey_snapshot: HotkeyCollectionSnapshot::default(),
            recording_hotkey: None,
            capturing_filter_hotkey: false,
            hotkey_filter_combo: None,
        }
    }
}

impl SettingsDialogState {
    /// Captures the engine configuration as both the editable draft and the clean baseline.
    fn load_from(&mut self, global: GlobalConfig, profile: ProfileConfig) {
        self.saved_global = global.clone();
        self.saved_profile = profile.clone();
        self.global = global;
        self.profile = profile;
    }

    /// Returns `true` when either the global or profile draft differs from the last applied state.
    #[must_use]
    fn has_unsaved_changes(&self) -> bool {
        self.global != self.saved_global || self.profile != self.saved_profile
    }

    /// Promotes the current draft to the clean baseline after applying settings.
    fn mark_saved(&mut self) {
        self.saved_global = self.global.clone();
        self.saved_profile = self.profile.clone();
    }
}

/// Action returned by [`render_settings_footer_buttons`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct SettingsFooterAction {
    ok_clicked: bool,
    cancel_clicked: bool,
    apply_clicked: bool,
}

/// Renders the OBS Studio Settings footer buttons in right-aligned `OK | Cancel | Apply` order.
///
/// The `Apply` button is disabled (grayed out) whenever `has_changes` is `false`.
fn render_settings_footer_buttons(
    ui: &mut egui::Ui,
    has_changes: bool,
) -> (SettingsFooterAction, egui::Response, egui::Response, egui::Response) {
    let lang = active_language(ui.ctx());
    let mut action = SettingsFooterAction::default();
    let (apply_resp, cancel_resp, ok_resp) = ui
        .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // In right-to-left layout, buttons added first appear rightmost,
            // producing visual left-to-right order: OK | Cancel | Apply.
            let apply_resp = ui.add_enabled(has_changes, egui::Button::new(tr(lang, "Apply")));
            if apply_resp.clicked() {
                action.apply_clicked = true;
            }
            let cancel_resp = ui.button(tr(lang, "Cancel"));
            if cancel_resp.clicked() {
                action.cancel_clicked = true;
            }
            let pal = active_palette(ui.ctx());
            let ok_btn = egui::Button::new(
                RichText::new(tr(lang, "OK"))
                    .color(pal.text_on_primary)
                    .strong(),
            )
            .fill(pal.primary);
            let ok_resp = ui.add(ok_btn);
            if ok_resp.clicked() {
                action.ok_clicked = true;
            }
            (apply_resp, cancel_resp, ok_resp)
        })
        .inner;
    (action, ok_resp, cancel_resp, apply_resp)
}

/// Returns the human-readable label for a recording format identifier across all 10 OBS formats.
#[must_use]
pub fn recording_format_label(format_id: &str) -> &'static str {
    ADVANCED_RECORDING_FORMATS
        .iter()
        .find(|(id, _)| *id == format_id)
        .map_or("Hybrid MP4 (.mp4)", |(_, label)| *label)
}

/// Formats a resolution `(width, height)` as its preset name or `"Custom (WxH)"`.
#[must_use]
pub fn resolution_label(width: u32, height: u32) -> String {
    if let Some((label, _, _)) = RESOLUTION_PRESETS
        .iter()
        .find(|(_, w, h)| *w == width && *h == height)
    {
        (*label).to_owned()
    } else {
        format!("Custom ({width}x{height})")
    }
}

/// Computes the greatest common divisor of two positive integers.
const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Formats the reduced integer aspect ratio (for example `"16:9"`, `"4:3"`, `"9:16"`)
/// for a resolution `(width, height)`, or `"N/A"` if either dimension is zero.
#[must_use]
pub fn aspect_ratio_label(width: u32, height: u32) -> String {
    if width == 0 || height == 0 {
        return "N/A".to_owned();
    }
    let g = gcd_u32(width, height);
    format!("{}:{}", width / g, height / g)
}

/// Formats a rational frame rate `(fps_num, fps_den)` matching [`FPS_PRESETS`] or decimals.
#[must_use]
pub fn fps_label(fps_num: u32, fps_den: u32) -> String {
    if let Some((label, _, _)) = FPS_PRESETS
        .iter()
        .find(|(_, n, d)| *n == fps_num && *d == fps_den)
    {
        format!("{label} FPS")
    } else if fps_den == 0 {
        "Invalid FPS".to_owned()
    } else {
        format!("{:.2} FPS", f64::from(fps_num) / f64::from(fps_den))
    }
}

/// Formats a rational frame rate `(fps_num, fps_den)` against [`COMMON_FPS_VALUES`] or decimals.
#[must_use]
pub fn common_fps_label(fps_num: u32, fps_den: u32) -> String {
    if let Some((label, _, _)) = COMMON_FPS_VALUES
        .iter()
        .find(|(_, n, d)| *n == fps_num && *d == fps_den)
    {
        (*label).to_owned()
    } else if fps_den == 0 {
        "Invalid FPS".to_owned()
    } else {
        format!("{:.2}", f64::from(fps_num) / f64::from(fps_den))
    }
}

/// Returns `true` if `query` matches a hotkey binding's label, identifier, or combos.
#[must_use]
pub fn hotkey_matches_query(
    id: &str,
    label: &str,
    combos: &[KeyCombination],
    query: &str,
) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let q_lower = q.to_ascii_lowercase();
    if label.to_ascii_lowercase().contains(&q_lower) || id.to_ascii_lowercase().contains(&q_lower) {
        return true;
    }
    combos
        .iter()
        .any(|c| c.to_string().to_ascii_lowercase().contains(&q_lower))
}

/// Toggles bit `track_index` (`0..6`) in a 6-bit audio track bitmask.
#[must_use]
pub const fn set_track_bit(mask: u8, track_index: usize, enabled: bool) -> u8 {
    if track_index >= 6 {
        return mask & 0b0011_1111;
    }
    let bit = 1u8 << track_index;
    if enabled {
        (mask | bit) & 0b0011_1111
    } else {
        (mask & !bit) & 0b0011_1111
    }
}

/// Applies an [`AccessibilityPreset`] to `cfg`, populating all 9 RGB fields for
/// [`AccessibilityPreset::Default`] or [`AccessibilityPreset::ColorBlind`] while preserving
/// `cfg.override_colors`.
pub fn apply_accessibility_preset(cfg: &mut AccessibilityConfig, preset: AccessibilityPreset) {
    let override_colors = cfg.override_colors;
    match preset {
        AccessibilityPreset::Default => {
            *cfg = AccessibilityConfig::default();
            cfg.override_colors = override_colors;
            cfg.preset = AccessibilityPreset::Default;
        }
        AccessibilityPreset::ColorBlind => {
            *cfg = AccessibilityConfig::color_blind_preset();
            cfg.override_colors = override_colors;
            cfg.preset = AccessibilityPreset::ColorBlind;
        }
        AccessibilityPreset::Custom => {
            cfg.preset = AccessibilityPreset::Custom;
        }
    }
}

/// Estimates the stream delay buffer RAM usage in megabytes from active stream bitrate and delay duration.
#[must_use]
pub fn estimate_stream_delay_mb(profile: &ProfileConfig) -> f64 {
    let (video_kbps, audio_kbps) = match profile.output_mode {
        OutputMode::Simple => (
            profile.simple_output.video_bitrate_kbps,
            profile.simple_output.audio_bitrate_kbps,
        ),
        OutputMode::Advanced => {
            let track_idx = profile
                .advanced_output
                .stream_track
                .saturating_sub(1)
                .min(5) as usize;
            (
                profile.advanced_output.bitrate_kbps,
                profile.advanced_output.track_bitrates[track_idx],
            )
        }
    };
    let total_kbps = f64::from(video_kbps.saturating_add(audio_kbps));
    let secs = f64::from(profile.network.stream_delay_secs);
    (total_kbps * secs) / (8.0 * 1024.0)
}

/// Converts an `egui::Key` and `egui::Modifiers` snapshot into a [`KeyCombination`].
#[must_use]
pub fn egui_key_to_combo(key: egui::Key, mods: egui::Modifiers) -> KeyCombination {
    let modifiers = KeyModifiers {
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        meta: mods.mac_cmd,
    };
    KeyCombination::new(key.name(), modifiers)
}

/// Maps each of the 9 OBS Studio 32.0.2 Settings sidebar tabs to its exact vector icon.
const fn settings_tab_icon(tab: SettingsTab) -> Icon {
    match tab {
        SettingsTab::General => Icon::Gear,
        SettingsTab::Appearance => Icon::Appearance,
        SettingsTab::Stream => Icon::Broadcast,
        SettingsTab::Output => Icon::Sliders,
        SettingsTab::Audio => Icon::SpeakerOn,
        SettingsTab::Video => Icon::DisplayCapture,
        SettingsTab::Hotkeys => Icon::Keyboard,
        SettingsTab::Accessibility => Icon::Accessibility,
        SettingsTab::Advanced => Icon::Wrench,
    }
}

/// Renders one OBS Studio 32.0.2 Settings sidebar item with its 16x16 icon and left-aligned label.
fn render_settings_sidebar_tab(
    ui: &mut egui::Ui,
    tab: SettingsTab,
    selected: bool,
) -> egui::Response {
    let pal = active_palette(ui.ctx());
    let width = ui.available_width().max(80.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            pal.primary
        } else if response.hovered() {
            pal.button_hover
        } else {
            egui::Color32::TRANSPARENT
        };
        if fill != egui::Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(4), fill);
        }
        let icon_color = if selected {
            pal.text_on_primary
        } else {
            pal.text_muted
        };
        let label_color = if selected {
            pal.text_on_primary
        } else {
            pal.text
        };
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.min.x + 17.0, rect.center().y),
            Vec2::splat(16.0),
        );
        let lang = active_language(ui.ctx());
        paint_icon(ui.painter(), icon_rect, settings_tab_icon(tab), icon_color);
        ui.painter().text(
            egui::pos2(rect.min.x + 32.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            tr(lang, tab.label()),
            egui::TextStyle::Body.resolve(ui.style()),
            label_color,
        );
    }
    response
}

/// Renders the 9-tab OBS Studio Settings dialog window when `ui_state.show_settings` is `true`.
pub fn render_settings_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let state_id = egui::Id::unique("robs_settings_dialog_state");
    let mut draft = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<SettingsDialogState>(state_id)
            .clone()
    });

    if !draft.initialized {
        {
            let engine = runtime.engine.read();
            draft.load_from(engine.global.clone(), engine.profile.clone());
            draft.hotkey_snapshot = HotkeyCollectionSnapshot {
                scenes: engine
                    .collection
                    .scenes
                    .iter()
                    .map(|s| (s.id, s.name.clone()))
                    .collect(),
                sources: engine
                    .collection
                    .sources
                    .iter()
                    .map(|s| (s.id, s.name.clone()))
                    .collect(),
                transitions: engine
                    .collection
                    .transitions
                    .iter()
                    .map(|t| (t.id, t.name.clone()))
                    .collect(),
            };
        }
        draft.audio_output_devices = runtime.list_capture_targets(CaptureKind::AudioOutput);
        draft.audio_input_devices = runtime.list_capture_targets(CaptureKind::AudioInput);
        draft.recording_hotkey = None;
        draft.capturing_filter_hotkey = false;
        draft.hotkey_filter_combo = None;
        draft.initialized = true;
    }

    let lang = active_language(ctx);
    let has_changes_before = draft.has_unsaved_changes();
    let mut open = ui_state.show_settings;
    let mut footer_action = SettingsFooterAction::default();

    egui::Window::new(tr(lang, "Settings"))
        .id(egui::Id::unique("robs_settings_window"))
        .open(&mut open)
        .resizable(true)
        .constrain(true)
        .collapsible(false)
        .default_size(Vec2::new(880.0, 620.0))
        .min_size(Vec2::new(680.0, 460.0))
        .show(ctx, |ui| {
            let footer_height = crate::dialogs::dialog_footer_height(ui);

            // Footer strictly pinned to bottom with OBS Studio order: OK | Cancel | Apply.
            egui::Panel::bottom("robs_settings_footer")
                .exact_size(footer_height)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    footer_action = render_settings_footer_buttons(ui, has_changes_before).0;
                });

            // Left 145px category sidebar.
            egui::Panel::left("robs_settings_sidebar")
                .exact_size(145.0)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 4)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_settings_sidebar_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for &tab in &SettingsTab::ALL {
                                let selected = ui_state.settings_tab == tab;
                                let resp = render_settings_sidebar_tab(ui, tab, selected);
                                if resp.clicked() {
                                    ui_state.settings_tab = tab;
                                    if tab != SettingsTab::Hotkeys {
                                        draft.recording_hotkey = None;
                                        draft.capturing_filter_hotkey = false;
                                    }
                                }
                            }
                        });
                });

            // Right scrollable active page filling 100% of remaining interior rect.
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_settings_page_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.heading(tr(lang, ui_state.settings_tab.label()));
                            ui.separator();
                            ui.add_space(6.0);

                            match ui_state.settings_tab {
                                SettingsTab::General => {
                                    render_general_tab(ui, &mut draft.global);
                                }
                                SettingsTab::Appearance => {
                                    render_appearance_tab(ui, &mut draft.global);
                                }
                                SettingsTab::Stream => {
                                    render_stream_tab(
                                        ui,
                                        &mut draft.profile,
                                        &mut draft.show_stream_key,
                                        &mut draft.show_auth_password,
                                    );
                                }
                                SettingsTab::Output => {
                                    render_output_tab(
                                        ui,
                                        &mut draft.profile,
                                        &mut draft.adv_output_tab,
                                    );
                                }
                                SettingsTab::Audio => {
                                    render_audio_tab(
                                        ui,
                                        &mut draft.profile,
                                        &mut draft.audio_output_devices,
                                        &mut draft.audio_input_devices,
                                        runtime,
                                    );
                                }
                                SettingsTab::Video => {
                                    render_video_tab(ui, &mut draft.profile);
                                }
                                SettingsTab::Hotkeys => {
                                    render_hotkeys_tab(
                                        ui,
                                        &mut draft.profile,
                                        &draft.hotkey_snapshot,
                                        &mut ui_state.hotkey_filter,
                                        &mut draft.recording_hotkey,
                                        &mut draft.capturing_filter_hotkey,
                                        &mut draft.hotkey_filter_combo,
                                    );
                                }
                                SettingsTab::Accessibility => {
                                    render_accessibility_tab(ui, &mut draft.global.accessibility);
                                }
                                SettingsTab::Advanced => {
                                    render_advanced_tab(
                                        ui,
                                        &mut draft.global,
                                        &mut draft.profile,
                                        &mut draft.show_ws_password,
                                        &mut draft.ws_status_message,
                                        runtime,
                                    );
                                }
                            }
                            ui.add_space(12.0);
                        });
                });
        });

    // Re-evaluate dirty state after tab widgets run so the Apply button reflects edits immediately.
    let has_changes_after = draft.has_unsaved_changes();
    if has_changes_after != has_changes_before {
        ctx.request_repaint();
    }

    let should_apply = (footer_action.apply_clicked || footer_action.ok_clicked) && has_changes_after;
    let should_cancel = footer_action.cancel_clicked;
    let should_close = footer_action.ok_clicked || footer_action.cancel_clicked;

    // Live-preview Appearance, Accessibility, and Language draft changes immediately while the
    // dialog stays open, and cleanly apply or revert on OK / Apply / Cancel / close.
    if should_apply {
        {
            let mut engine = runtime.engine.write();
            engine.global = draft.global.clone();
            engine.profile = draft.profile.clone();
            engine.collection.resolution = (
                engine.profile.video.base_width,
                engine.profile.video.base_height,
            );
            engine.telemetry.target_fps = engine.profile.video.fps();
        }
        draft.mark_saved();
        let applied_lang = UiLanguage::from_code(&draft.global.language);
        set_preview_theme_override(ctx, None);
        set_preview_accessibility_override(ctx, None);
        set_preview_language_override(ctx, None);
        set_active_language(ctx, applied_lang);
        apply_obs_theme(ctx, &draft.global.ui);
        ui_state.studio_swap_scenes = draft.global.studio_swap_scenes;
        runtime.apply_global_audio_devices_to_collection();
        if !should_close {
            let engine = runtime.engine.read();
            draft.hotkey_snapshot.sources = engine
                .collection
                .sources
                .iter()
                .map(|s| (s.id, s.name.clone()))
                .collect();
            ctx.request_repaint();
        }
        match runtime.save_all() {
            Ok(()) => ui_state.set_status(tr(applied_lang, "Settings saved")),
            Err(err) => ui_state.set_status(if applied_lang.is_zh() {
                format!("设置已应用（保存警告：{err}）")
            } else {
                format!("Settings applied (save warning: {err})")
            }),
        }
    }

    if !open || should_close || should_cancel {
        set_preview_theme_override(ctx, None);
        set_preview_accessibility_override(ctx, None);
        set_preview_language_override(ctx, None);
        if !should_apply {
            let (saved_ui, saved_lang) = {
                let eng = runtime.engine.read();
                (
                    eng.global.ui.clone(),
                    UiLanguage::from_code(&eng.global.language),
                )
            };
            apply_obs_theme(ctx, &saved_ui);
            set_active_language(ctx, saved_lang);
        }
        ui_state.show_settings = false;
        draft.initialized = false;
        draft.ws_status_message = None;
        draft.recording_hotkey = None;
        draft.capturing_filter_hotkey = false;
    } else {
        let (appearance_differs, accessibility_differs, language_differs) = {
            let engine = runtime.engine.read();
            let saved_ui = &engine.global.ui;
            let app_diff = draft.global.ui.theme != saved_ui.theme
                || draft.global.ui.theme_variant != saved_ui.theme_variant
                || draft.global.ui.density != saved_ui.density
                || (draft.global.ui.font_scale - saved_ui.font_scale).abs() > 0.005;
            let acc_diff = draft.global.accessibility != engine.global.accessibility;
            let lang_diff = draft.global.language != engine.global.language;
            (app_diff, acc_diff, lang_diff)
        };
        if appearance_differs {
            set_preview_theme_override(ctx, Some(draft.global.ui.clone()));
            apply_obs_theme(ctx, &draft.global.ui);
        } else {
            set_preview_theme_override(ctx, None);
        }
        if accessibility_differs {
            set_preview_accessibility_override(ctx, Some(draft.global.accessibility.clone()));
        } else {
            set_preview_accessibility_override(ctx, None);
        }
        let desired_lang = UiLanguage::from_code(&draft.global.language);
        if language_differs {
            set_preview_language_override(ctx, Some(desired_lang));
        } else {
            set_preview_language_override(ctx, None);
        }
        set_active_language(ctx, desired_lang);
        if desired_lang != lang {
            ctx.request_repaint();
        }
    }

    ctx.data_mut(|d| d.insert_temp(state_id, draft));
}

/// Tab 1: General settings (all 10 OBS Studio 32.0.2 sections).
fn render_general_tab(ui: &mut egui::Ui, global: &mut GlobalConfig) {
    let lang = active_language(ui.ctx());
    section_card(ui, "General", |ui| {
        egui::Grid::new("settings_gen_locale_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Language:"));
                let lang_label = LANGUAGE_OPTIONS
                    .iter()
                    .find(|(code, _)| *code == global.language)
                    .map_or(global.language.as_str(), |(_, lbl)| *lbl);
                egui::ComboBox::from_id_salt("settings_gen_language")
                    .selected_text(lang_label)
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for &(code, label) in LANGUAGE_OPTIONS {
                            ui.selectable_value(&mut global.language, code.to_owned(), label);
                        }
                    });
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut global.open_stats_on_startup,
            tr(lang, "Open Stats dialog on startup"),
        );
        ui.checkbox(
            &mut global.hide_obs_from_capture,
            tr(lang, "Hide OBS windows from screen capture"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Updates", |ui| {
        egui::Grid::new("settings_gen_updates_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Update Channel:"));
                let chan_label = UPDATE_CHANNELS
                    .iter()
                    .find(|(id, _)| *id == global.update_branch)
                    .map_or(global.update_branch.as_str(), |(_, lbl)| *lbl);
                egui::ComboBox::from_id_salt("settings_gen_update_channel")
                    .selected_text(tr(lang, chan_label))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in UPDATE_CHANNELS {
                            ui.selectable_value(
                                &mut global.update_branch,
                                id.to_owned(),
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut global.enable_auto_updates,
            tr(lang, "Automatically check for updates on startup"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Output", |ui| {
        ui.checkbox(
            &mut global.confirm_stream_start,
            tr(lang, "Show confirmation dialog when starting streams"),
        );
        ui.checkbox(
            &mut global.confirm_stream_stop,
            tr(lang, "Show confirmation dialog when stopping streams"),
        );
        ui.checkbox(
            &mut global.confirm_record_stop,
            tr(lang, "Show confirmation dialog when stopping recordings"),
        );
        ui.checkbox(
            &mut global.record_when_streaming,
            tr(lang, "Automatically record when streaming"),
        );
        ui.add_enabled_ui(global.record_when_streaming, |ui| {
            ui.checkbox(
                &mut global.keep_recording_when_stream_stops,
                tr(lang, "Keep recording when stream stops"),
            );
        });
        ui.checkbox(
            &mut global.replay_buffer_while_streaming,
            tr(lang, "Automatically start replay buffer when streaming"),
        );
        ui.add_enabled_ui(global.replay_buffer_while_streaming, |ui| {
            ui.checkbox(
                &mut global.keep_replay_buffer_stream_stops,
                tr(lang, "Keep replay buffer active when stream stops"),
            );
        });
    });

    ui.add_space(8.0);

    section_card(ui, "Source Alignment Snapping", |ui| {
        ui.checkbox(&mut global.ui.snap.enabled, tr(lang, "Enable Snapping"));
        ui.add_enabled_ui(global.ui.snap.enabled, |ui| {
            egui::Grid::new("settings_snap_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Snap Sensitivity:"));
                    ui.add(
                        egui::DragValue::new(&mut global.ui.snap.distance_px)
                            .speed(0.5)
                            .range(1.0..=50.0)
                            .suffix(" px"),
                    );
                    ui.end_row();

                    ui.label("Grid Divisions:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut global.ui.snap.grid_divisions)
                                .speed(0.25)
                                .range(2..=32)
                                .suffix(" per axis"),
                        );
                        for (divs, lbl) in [(3, "3x3"), (4, "4x4"), (8, "8x8")] {
                            if ui
                                .selectable_label(global.ui.snap.grid_divisions == divs, lbl)
                                .clicked()
                            {
                                global.ui.snap.grid_divisions = divs;
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Angle Snap Grid:");
                    let cur_angle = global.ui.snap.angle_snap_deg;
                    let angle_label = if cur_angle <= 0.0 {
                        "Off".to_owned()
                    } else {
                        format!("{cur_angle:.0} deg")
                    };
                    egui::ComboBox::from_id_salt("settings_angle_snap_combo")
                        .selected_text(angle_label)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for (deg, lbl) in [
                                (0.0_f32, "Off"),
                                (5.0, "5 deg"),
                                (15.0, "15 deg (Default)"),
                                (30.0, "30 deg"),
                                (45.0, "45 deg"),
                                (90.0, "90 deg"),
                            ] {
                                if ui
                                    .selectable_label((cur_angle - deg).abs() < 0.1, lbl)
                                    .clicked()
                                {
                                    global.ui.snap.angle_snap_deg = deg;
                                }
                            }
                        });
                    ui.end_row();
                });
            ui.checkbox(
                &mut global.ui.snap.snap_screen_edges,
                tr(lang, "Snap Sources to edge of screen"),
            );
            ui.checkbox(
                &mut global.ui.snap.snap_sources,
                tr(lang, "Snap Sources to other Sources"),
            );
            ui.checkbox(
                &mut global.ui.snap.snap_center,
                tr(lang, "Snap Sources to horizontal and vertical center"),
            );
            if ui
                .checkbox(&mut global.ui.snap.show_grid, "Show alignment grid overlay")
                .changed()
                && global.ui.snap.show_grid
            {
                global.ui.snap.snap_grid = true;
            }
            ui.checkbox(&mut global.ui.snap.snap_grid, "Snap Sources to alignment grid");
        });
    });

    ui.add_space(8.0);

    section_card(ui, "Projectors", |ui| {
        ui.checkbox(
            &mut global.hide_projector_cursor,
            tr(lang, "Hide cursor over projectors"),
        );
        ui.checkbox(
            &mut global.projector_always_on_top,
            tr(lang, "Make projectors always on top"),
        );
        ui.checkbox(
            &mut global.save_projectors,
            tr(lang, "Save projectors on exit"),
        );
        ui.checkbox(
            &mut global.close_existing_projectors,
            tr(lang, "Close existing projectors when opening new"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "System Tray", |ui| {
        ui.checkbox(&mut global.sys_tray_enabled, tr(lang, "Enable"));
        ui.add_enabled_ui(global.sys_tray_enabled, |ui| {
            ui.checkbox(
                &mut global.sys_tray_when_started,
                tr(lang, "Minimize to system tray when started"),
            );
            ui.checkbox(
                &mut global.sys_tray_minimize_to_tray,
                tr(lang, "Always minimize to system tray instead of task bar"),
            );
        });
    });

    ui.add_space(8.0);

    section_card(ui, "Preview", |ui| {
        ui.checkbox(&mut global.overflow_hidden, tr(lang, "Hide overflow"));
        ui.checkbox(
            &mut global.overflow_always_visible,
            tr(lang, "Always show overflow"),
        );
        ui.checkbox(
            &mut global.overflow_selection_hidden,
            tr(lang, "Show overflow even when source is invisible"),
        );
        ui.checkbox(&mut global.ui.show_safe_areas, tr(lang, "Draw safe areas"));
        ui.checkbox(
            &mut global.ui.show_spacing_helpers,
            tr(lang, "Draw spacing helpers"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Importers", |ui| {
        ui.checkbox(
            &mut global.automatic_collection_search,
            tr(
                lang,
                "Search known locations automatically when importing collections",
            ),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Studio Mode", |ui| {
        ui.checkbox(
            &mut global.transition_on_double_click,
            tr(lang, "Transition to scene when double-clicked"),
        );
        ui.checkbox(
            &mut global.ui.studio_portrait_layout,
            tr(lang, "Enable portrait/vertical layout"),
        );
        ui.checkbox(
            &mut global.studio_mode_labels,
            tr(lang, "Show preview/program labels"),
        );
        ui.checkbox(
            &mut global.studio_swap_scenes,
            tr(lang, "Swap preview/output scenes after transitioning"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Multiview", |ui| {
        ui.checkbox(
            &mut global.multiview_mouse_switch,
            tr(lang, "Click to switch between scenes"),
        );
        ui.checkbox(
            &mut global.multiview_draw_names,
            tr(lang, "Show scene names"),
        );
        ui.checkbox(&mut global.multiview_draw_areas, tr(lang, "Draw safe areas"));
        ui.add_space(4.0);
        egui::Grid::new("settings_gen_multiview_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Multiview Layout:"));
                let mv_label = MULTIVIEW_LAYOUTS
                    .iter()
                    .find(|(idx, _)| *idx == global.multiview_layout)
                    .map_or("Horizontal, Top (8 Scenes)", |(_, lbl)| *lbl);
                egui::ComboBox::from_id_salt("settings_gen_multiview_layout")
                    .selected_text(tr(lang, mv_label))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for &(idx, label) in MULTIVIEW_LAYOUTS {
                            ui.selectable_value(
                                &mut global.multiview_layout,
                                idx,
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();
            });
    });
}

/// Tab 2: Appearance settings (theme, variant, density, font scale, workspace chrome).
fn render_appearance_tab(ui: &mut egui::Ui, global: &mut GlobalConfig) {
    let lang = active_language(ui.ctx());
    section_card(ui, "General", |ui| {
        egui::Grid::new("settings_theme_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Theme:"));
                egui::ComboBox::from_id_salt("settings_appearance_theme")
                    .selected_text(tr(lang, &global.ui.theme))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for &theme in THEME_OPTIONS {
                            if ui
                                .selectable_value(
                                    &mut global.ui.theme,
                                    theme.to_owned(),
                                    tr(lang, theme),
                                )
                                .changed()
                            {
                                // Reset style variant to Default when switching theme families so
                                // the newly chosen theme (e.g. Acri/Light/Dark/System) takes
                                // immediate visual effect.
                                global.ui.theme_variant = "Default".to_owned();
                            }
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Style:"));
                egui::ComboBox::from_id_salt("settings_appearance_variant")
                    .selected_text(tr(lang, &global.ui.theme_variant))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for &variant in THEME_VARIANTS {
                            ui.selectable_value(
                                &mut global.ui.theme_variant,
                                variant.to_owned(),
                                tr(lang, variant),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Density:"));
                let densities = [
                    (UiDensity::Classic, "Classic"),
                    (UiDensity::Compact, "Compact"),
                    (UiDensity::Normal, "Normal"),
                    (UiDensity::Comfortable, "Comfortable"),
                ];
                let density_label = densities
                    .iter()
                    .find(|(d, _)| *d == global.ui.density)
                    .map_or("Normal", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_appearance_density")
                    .selected_text(tr(lang, density_label))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (density, label) in densities {
                            ui.selectable_value(&mut global.ui.density, density, tr(lang, label));
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Font Scale:"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Slider::new(&mut global.ui.font_scale, 0.75..=2.0).show_value(false),
                    );
                    ui.add(
                        egui::DragValue::new(&mut global.ui.font_scale)
                            .speed(0.01)
                            .range(0.75..=2.0)
                            .fixed_decimals(2)
                            .suffix("x"),
                    );
                    if ui.small_button(tr(lang, "Reset")).clicked() {
                        global.ui.font_scale = 1.0;
                    }
                });
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Workspace Chrome", |ui| {
        ui.checkbox(
            &mut global.ui.show_source_icons,
            tr(lang, "Show Source Icons"),
        );
        ui.checkbox(
            &mut global.ui.show_context_bar,
            tr(lang, "Show Source Context Bar"),
        );
        ui.checkbox(&mut global.ui.show_status_bar, tr(lang, "Show Status Bar"));
        ui.checkbox(
            &mut global.ui.show_dock_toolbars,
            tr(lang, "Show Dock Toolbars"),
        );
    });
}

/// Tab 3: Stream settings backed by [`ServiceRegistry`] plus Multitrack Video & WHIP Simulcast.
fn render_stream_tab(
    ui: &mut egui::Ui,
    profile: &mut ProfileConfig,
    show_stream_key: &mut bool,
    show_auth_password: &mut bool,
) {
    let lang = active_language(ui.ctx());
    let registry = ServiceRegistry::new();
    let services = registry.all();

    section_card(ui, "Streaming Destination", |ui| {
        egui::Grid::new("settings_stream_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Service:"));
                let mut selected_service_name = profile.stream.service.clone();
                egui::ComboBox::from_id_salt("settings_stream_service")
                    .selected_text(tr(lang, &selected_service_name))
                    .width(340.0)
                    .show_ui(ui, |ui| {
                        for svc in services {
                            if ui
                                .selectable_value(
                                    &mut selected_service_name,
                                    svc.name.clone(),
                                    tr(lang, &svc.name),
                                )
                                .changed()
                            {
                                profile.stream.service = svc.name.clone();
                                if let Some(first_srv) = svc.servers.first() {
                                    profile.stream.server = first_srv.url.clone();
                                } else {
                                    profile.stream.server = "Custom...".to_owned();
                                }
                                profile.stream.protocol = format!("{:?}", svc.protocol);
                            }
                        }
                    });
                ui.end_row();

                let is_custom_service = profile.stream.service.starts_with("Custom");
                let mut expose_custom_server =
                    is_custom_service || profile.stream.server == "Custom...";

                ui.label(tr(lang, "Server:"));
                if let Some(svc) = registry.find(&profile.stream.service) {
                    if is_custom_service {
                        ui.add(
                            egui::TextEdit::singleline(&mut profile.stream.custom_server)
                                .desired_width(340.0)
                                .hint_text("rtmp://localhost/live"),
                        );
                    } else {
                        let current_label = if profile.stream.server == "Custom..." {
                            tr(lang, "Custom...")
                        } else {
                            svc.servers
                                .iter()
                                .find(|s| s.url == profile.stream.server)
                                .map(|s| s.name.as_str())
                                .unwrap_or(if profile.stream.server.is_empty() {
                                    tr(lang, "Select server...")
                                } else {
                                    profile.stream.server.as_str()
                                })
                        };
                        egui::ComboBox::from_id_salt("settings_stream_server")
                            .selected_text(current_label)
                            .width(340.0)
                            .show_ui(ui, |ui| {
                                for srv in &svc.servers {
                                    ui.selectable_value(
                                        &mut profile.stream.server,
                                        srv.url.clone(),
                                        format!("{} ({})", srv.name, srv.url),
                                    );
                                }
                                ui.selectable_value(
                                    &mut profile.stream.server,
                                    "Custom...".to_owned(),
                                    tr(lang, "Custom..."),
                                );
                            });
                        expose_custom_server = profile.stream.server == "Custom...";
                    }
                } else {
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.stream.custom_server)
                            .desired_width(340.0)
                            .hint_text("rtmp://server/app"),
                    );
                    expose_custom_server = false;
                }
                ui.end_row();

                if expose_custom_server && !is_custom_service {
                    ui.label(tr(lang, "Custom Server URL:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.stream.custom_server)
                            .desired_width(340.0)
                            .hint_text("rtmp://custom-ingest/live"),
                    );
                    ui.end_row();
                }

                ui.label(tr(lang, "Stream Key:"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.stream.stream_key)
                            .password(!*show_stream_key)
                            .desired_width(270.0)
                            .hint_text(tr(lang, "Paste stream key...")),
                    );
                    let toggle_label = if *show_stream_key {
                        tr(lang, "Hide")
                    } else {
                        tr(lang, "Show")
                    };
                    if ui.button(toggle_label).clicked() {
                        *show_stream_key = !*show_stream_key;
                    }
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.checkbox(&mut profile.stream.use_auth, tr(lang, "Use authentication"));
        ui.add_enabled_ui(profile.stream.use_auth, |ui| {
            egui::Grid::new("settings_stream_auth_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Username:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.stream.auth_username)
                            .desired_width(270.0),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Password:"));
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut profile.stream.auth_password)
                                .password(!*show_auth_password)
                                .desired_width(270.0),
                        );
                        let lbl = if *show_auth_password {
                            tr(lang, "Hide")
                        } else {
                            tr(lang, "Show")
                        };
                        if ui.button(lbl).clicked() {
                            *show_auth_password = !*show_auth_password;
                        }
                    });
                    ui.end_row();
                });
        });

        ui.add_space(6.0);
        ui.checkbox(
            &mut profile.stream.ignore_service_recommendations,
            tr(lang, "Ignore streaming service setting recommendations"),
        );
        ui.checkbox(
            &mut profile.stream.bandwidth_test,
            tr(lang, "Enable Bandwidth Test Mode (Twitch)"),
        );

        ui.add_space(4.0);
        egui::Grid::new("settings_stream_twitch_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Twitch Chat Add-ons:"));
                let addon_label = TWITCH_ADDONS
                    .iter()
                    .find(|(val, _)| *val == profile.stream.twitch_addon)
                    .map_or(profile.stream.twitch_addon.as_str(), |(_, lbl)| *lbl);
                egui::ComboBox::from_id_salt("settings_stream_twitch_addon")
                    .selected_text(tr(lang, addon_label))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for &(val, label) in TWITCH_ADDONS {
                            ui.selectable_value(
                                &mut profile.stream.twitch_addon,
                                val.to_owned(),
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();
            });

        if let Some(svc) = registry.find(&profile.stream.service) {
            ui.add_space(4.0);
            let rec_text = if lang.is_zh() {
                format!(
                    "服务建议 — 协议：{:?} | 最大视频码率：{} Kbps | 最大音频码率：{} Kbps | 关键帧间隔：{} 秒",
                    svc.protocol,
                    svc.recommended.max_video_bitrate_kbps,
                    svc.recommended.max_audio_bitrate_kbps,
                    svc.recommended.keyint_secs
                )
            } else {
                format!(
                    "Service Recommendations - Protocol: {:?} | Max Video: {} Kbps | Max Audio: {} Kbps | Keyframe: {}s",
                    svc.protocol,
                    svc.recommended.max_video_bitrate_kbps,
                    svc.recommended.max_audio_bitrate_kbps,
                    svc.recommended.keyint_secs
                )
            };
            ui.label(RichText::new(rec_text).small().color(TEXT_MUTED));
        }
    });

    ui.add_space(8.0);

    section_card(ui, "Multitrack Video (Enhanced Broadcasting)", |ui| {
        ui.checkbox(
            &mut profile.stream.multitrack_video_enabled,
            tr(lang, "Enable Enhanced Broadcasting"),
        );
        ui.add_enabled_ui(profile.stream.multitrack_video_enabled, |ui| {
            egui::Grid::new("settings_stream_multitrack_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Maximum Streaming Bandwidth:"));
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut profile.stream.multitrack_max_bitrate_auto,
                            tr(lang, "Auto"),
                        );
                        ui.add_enabled(
                            !profile.stream.multitrack_max_bitrate_auto,
                            egui::DragValue::new(&mut profile.stream.multitrack_max_bitrate_kbps)
                                .speed(250)
                                .range(1_000..=100_000)
                                .suffix(" Kbps"),
                        );
                    });
                    ui.end_row();

                    ui.label(tr(lang, "Maximum Video Tracks:"));
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut profile.stream.multitrack_max_tracks_auto,
                            tr(lang, "Auto"),
                        );
                        ui.add_enabled(
                            !profile.stream.multitrack_max_tracks_auto,
                            egui::DragValue::new(&mut profile.stream.multitrack_max_tracks)
                                .speed(1)
                                .range(1..=10),
                        );
                    });
                    ui.end_row();
                });
        });
    });

    ui.add_space(8.0);

    section_card(ui, "WHIP Simulcast", |ui| {
        egui::Grid::new("settings_stream_whip_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Simulcast Layers:"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut profile.stream.whip_simulcast_layers)
                            .speed(1)
                            .range(1..=4),
                    );
                    ui.label(
                        RichText::new(tr(
                            lang,
                            "(1 = single layer, 2-4 = multi-layer WebRTC simulcast)",
                        ))
                        .small()
                        .color(TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });
}

/// Tab 4: Output settings (Simple mode and 4-sub-tab Advanced mode).
fn render_output_tab(
    ui: &mut egui::Ui,
    profile: &mut ProfileConfig,
    adv_tab: &mut AdvancedOutputTab,
) {
    let lang = active_language(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(tr(lang, "Output Mode:")).strong());
        egui::ComboBox::from_id_salt("settings_output_mode")
            .selected_text(match profile.output_mode {
                OutputMode::Simple => tr(lang, "Simple"),
                OutputMode::Advanced => tr(lang, "Advanced"),
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut profile.output_mode,
                    OutputMode::Simple,
                    tr(lang, "Simple"),
                );
                ui.selectable_value(
                    &mut profile.output_mode,
                    OutputMode::Advanced,
                    tr(lang, "Advanced"),
                );
            });
    });

    ui.add_space(8.0);

    match profile.output_mode {
        OutputMode::Simple => render_simple_output(ui, profile),
        OutputMode::Advanced => render_advanced_output(ui, profile, adv_tab),
    }
}

/// Renders Simple-mode Output settings (Streaming, Recording, Replay Buffer).
fn render_simple_output(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    section_card(ui, "Streaming", |ui| {
        egui::Grid::new("settings_simple_stream_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Video Bitrate:"));
                ui.add(
                    egui::DragValue::new(&mut profile.simple_output.video_bitrate_kbps)
                        .speed(50)
                        .range(500..=100_000)
                        .suffix(" Kbps"),
                );
                ui.end_row();

                ui.label(tr(lang, "Video Encoder:"));
                let venc_label = SIMPLE_VIDEO_ENCODERS
                    .iter()
                    .find(|(id, _)| *id == profile.simple_output.video_encoder)
                    .map_or(profile.simple_output.video_encoder.as_str(), |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_simple_video_encoder")
                    .selected_text(tr(lang, venc_label))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in SIMPLE_VIDEO_ENCODERS {
                            ui.selectable_value(
                                &mut profile.simple_output.video_encoder,
                                id.to_owned(),
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Audio Bitrate:"));
                egui::ComboBox::from_id_salt("settings_simple_audio_bitrate")
                    .selected_text(format!("{} Kbps", profile.simple_output.audio_bitrate_kbps))
                    .show_ui(ui, |ui| {
                        for &br in AUDIO_BITRATES_KBPS {
                            ui.selectable_value(
                                &mut profile.simple_output.audio_bitrate_kbps,
                                br,
                                format!("{br} Kbps"),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Audio Encoder:"));
                let aenc_label = SIMPLE_AUDIO_ENCODERS
                    .iter()
                    .find(|(id, _)| *id == profile.simple_output.audio_encoder)
                    .map_or(profile.simple_output.audio_encoder.as_str(), |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_simple_audio_encoder")
                    .selected_text(aenc_label)
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in SIMPLE_AUDIO_ENCODERS {
                            ui.selectable_value(
                                &mut profile.simple_output.audio_encoder,
                                id.to_owned(),
                                label,
                            );
                        }
                    });
                ui.end_row();
            });

        ui.add_space(4.0);
        ui.checkbox(
            &mut profile.simple_output.use_advanced_encoder,
            tr(lang, "Enable Advanced Encoder Settings"),
        );

        ui.add_enabled_ui(profile.simple_output.use_advanced_encoder, |ui| {
            egui::Grid::new("settings_simple_adv_enc_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Encoder Preset:"));
                    egui::ComboBox::from_id_salt("settings_simple_encoder_preset")
                        .selected_text(&profile.simple_output.encoder_preset)
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for &preset in ENCODER_PRESETS {
                                ui.selectable_value(
                                    &mut profile.simple_output.encoder_preset,
                                    preset.to_owned(),
                                    preset,
                                );
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Custom Encoder Settings:"));
                    ui.add(
                        egui::TextEdit::singleline(
                            &mut profile.simple_output.custom_encoder_settings,
                        )
                        .desired_width(260.0)
                        .hint_text("e.g. bframes=2 keyint=120"),
                    );
                    ui.end_row();
                });
        });

        ui.add_space(4.0);
        ui.checkbox(
            &mut profile.simple_output.vod_track_enabled,
            tr(lang, "Enable Twitch VOD Track (Track 2)"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Recording", |ui| {
        egui::Grid::new("settings_simple_rec_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Recording Path:"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.simple_output.recording_path)
                            .desired_width(260.0)
                            .hint_text(tr(lang, "Default recordings directory")),
                    );
                    if ui.button(tr(lang, "Browse...")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            profile.simple_output.recording_path = dir.display().to_string();
                        }
                    }
                });
                ui.end_row();

                ui.label("");
                ui.checkbox(
                    &mut profile.simple_output.filename_without_space,
                    tr(lang, "Generate File Name without Space"),
                );
                ui.end_row();

                ui.label(tr(lang, "Recording Quality:"));
                egui::ComboBox::from_id_salt("settings_simple_rec_quality")
                    .selected_text(tr(lang, &profile.simple_output.recording_quality))
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for &q in SIMPLE_REC_QUALITIES {
                            ui.selectable_value(
                                &mut profile.simple_output.recording_quality,
                                q.to_owned(),
                                tr(lang, q),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Recording Format:"));
                egui::ComboBox::from_id_salt("settings_simple_rec_format")
                    .selected_text(tr(
                        lang,
                        recording_format_label(&profile.simple_output.recording_format),
                    ))
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in RECORDING_FORMATS {
                            ui.selectable_value(
                                &mut profile.simple_output.recording_format,
                                id.to_owned(),
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Video Encoder:"));
                let rec_venc_label = if profile.simple_output.rec_encoder == "Same as stream" {
                    "Same as stream"
                } else {
                    SIMPLE_VIDEO_ENCODERS
                        .iter()
                        .find(|(id, _)| *id == profile.simple_output.rec_encoder)
                        .map_or(profile.simple_output.rec_encoder.as_str(), |(_, l)| *l)
                };
                egui::ComboBox::from_id_salt("settings_simple_rec_encoder")
                    .selected_text(tr(lang, rec_venc_label))
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut profile.simple_output.rec_encoder,
                            "Same as stream".to_owned(),
                            tr(lang, "Same as stream"),
                        );
                        for &(id, label) in SIMPLE_VIDEO_ENCODERS {
                            ui.selectable_value(
                                &mut profile.simple_output.rec_encoder,
                                id.to_owned(),
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Audio Encoder:"));
                let rec_aenc_label = SIMPLE_AUDIO_ENCODERS
                    .iter()
                    .find(|(id, _)| *id == profile.simple_output.rec_audio_encoder)
                    .map_or(
                        profile.simple_output.rec_audio_encoder.as_str(),
                        |(_, l)| *l,
                    );
                egui::ComboBox::from_id_salt("settings_simple_rec_audio_encoder")
                    .selected_text(rec_aenc_label)
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in SIMPLE_AUDIO_ENCODERS {
                            ui.selectable_value(
                                &mut profile.simple_output.rec_audio_encoder,
                                id.to_owned(),
                                label,
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Audio Tracks:"));
                render_track_bitmask_checkboxes(ui, &mut profile.simple_output.rec_tracks_mask);
                ui.end_row();

                ui.label(tr(lang, "Custom Muxer Settings:"));
                ui.add(
                    egui::TextEdit::singleline(&mut profile.simple_output.custom_muxer_settings)
                        .desired_width(280.0)
                        .hint_text("e.g. movflags=faststart"),
                );
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Replay Buffer", |ui| {
        ui.checkbox(
            &mut profile.simple_output.replay_buffer_enabled,
            tr(lang, "Enable Replay Buffer"),
        );
        ui.add_enabled_ui(profile.simple_output.replay_buffer_enabled, |ui| {
            egui::Grid::new("settings_simple_replay_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Maximum Replay Time:"));
                    ui.add(
                        egui::DragValue::new(&mut profile.simple_output.replay_buffer_secs)
                            .speed(1)
                            .range(5..=3600)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Maximum Memory:"));
                    ui.add(
                        egui::DragValue::new(&mut profile.simple_output.replay_buffer_max_mb)
                            .speed(16)
                            .range(64..=8192)
                            .suffix(" MB"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Filename Prefix:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.simple_output.replay_buffer_prefix)
                            .desired_width(200.0),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Filename Suffix:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.simple_output.replay_buffer_suffix)
                            .desired_width(200.0),
                    );
                    ui.end_row();
                });
        });
    });
}

/// Renders Advanced-mode Output settings with the 4-sub-tab bar (`Streaming` | `Recording` | `Audio` | `Replay Buffer`).
fn render_advanced_output(
    ui: &mut egui::Ui,
    profile: &mut ProfileConfig,
    adv_tab: &mut AdvancedOutputTab,
) {
    let lang = active_language(ui.ctx());
    ui.horizontal(|ui| {
        for &tab in &AdvancedOutputTab::ALL {
            let selected = *adv_tab == tab;
            let mut btn =
                egui::Button::selectable(selected, RichText::new(tr(lang, tab.label())).strong());
            if selected {
                btn = btn.fill(PRIMARY);
            }
            if ui.add(btn).clicked() {
                *adv_tab = tab;
            }
        }
    });
    ui.separator();
    ui.add_space(6.0);

    match *adv_tab {
        AdvancedOutputTab::Streaming => render_advanced_streaming_subtab(ui, profile),
        AdvancedOutputTab::Recording => render_advanced_recording_subtab(ui, profile),
        AdvancedOutputTab::Audio => render_advanced_audio_subtab(ui, profile),
        AdvancedOutputTab::ReplayBuffer => render_advanced_replay_subtab(ui, profile),
    }
}

/// Advanced Output Sub-tab 1: Streaming.
fn render_advanced_streaming_subtab(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    let adv = &mut profile.advanced_output;

    section_card(ui, "Streaming Settings", |ui| {
        egui::Grid::new("settings_adv_stream_top_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Audio Track:"));
                ui.horizontal(|ui| {
                    for track in 1u8..=6 {
                        ui.radio_value(&mut adv.stream_track, track, format!("{track}"));
                    }
                });
                ui.end_row();

                ui.checkbox(&mut adv.vod_track_enabled, tr(lang, "Twitch VOD Track:"));
                ui.add_enabled_ui(adv.vod_track_enabled, |ui| {
                    ui.horizontal(|ui| {
                        for track in 1u8..=6 {
                            ui.radio_value(&mut adv.vod_track, track, format!("{track}"));
                        }
                    });
                });
                ui.end_row();

                ui.label(tr(lang, "Video Encoder:"));
                let venc_label = ADV_VIDEO_ENCODERS
                    .iter()
                    .find(|(id, _)| *id == adv.video_encoder)
                    .map_or(adv.video_encoder.as_str(), |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_stream_venc")
                    .selected_text(venc_label)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in ADV_VIDEO_ENCODERS {
                            ui.selectable_value(&mut adv.video_encoder, id.to_owned(), label);
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Audio Encoder:"));
                let aenc_label = ADV_AUDIO_ENCODERS
                    .iter()
                    .find(|(id, _)| *id == adv.audio_encoder)
                    .map_or(adv.audio_encoder.as_str(), |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_stream_aenc")
                    .selected_text(aenc_label)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for &(id, label) in ADV_AUDIO_ENCODERS {
                            ui.selectable_value(&mut adv.audio_encoder, id.to_owned(), label);
                        }
                    });
                ui.end_row();

                ui.checkbox(&mut adv.rescale_enabled, tr(lang, "Rescale Output:"));
                ui.add_enabled_ui(adv.rescale_enabled, |ui| {
                    ui.horizontal(|ui| {
                        let filters = [
                            (ScaleType::Bilinear, "Bilinear"),
                            (ScaleType::Bicubic, "Bicubic"),
                            (ScaleType::Lanczos, "Lanczos"),
                            (ScaleType::Area, "Area"),
                        ];
                        let flt_lbl = filters
                            .iter()
                            .find(|(st, _)| *st == adv.rescale_filter)
                            .map_or("Bicubic", |(_, l)| *l);
                        egui::ComboBox::from_id_salt("settings_adv_stream_rescale_filter")
                            .selected_text(tr(lang, flt_lbl))
                            .width(100.0)
                            .show_ui(ui, |ui| {
                                for (st, lbl) in filters {
                                    ui.selectable_value(
                                        &mut adv.rescale_filter,
                                        st,
                                        tr(lang, lbl),
                                    );
                                }
                            });
                        ui.label("W:");
                        ui.add(
                            egui::DragValue::new(&mut adv.rescale_width)
                                .speed(8)
                                .range(64..=7680),
                        );
                        ui.label("H:");
                        ui.add(
                            egui::DragValue::new(&mut adv.rescale_height)
                                .speed(8)
                                .range(64..=4320),
                        );
                    });
                });
                ui.end_row();
                ui.checkbox(
                    &mut adv.apply_service_settings,
                    tr(lang, "Enforce streaming service encoder settings"),
                );
                ui.label("");
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    let is_nvenc = is_nvenc_encoder_id(&adv.video_encoder);
    section_card(ui, "Encoder Settings", |ui| {
        egui::Grid::new("settings_adv_stream_enc_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Rate Control:"));
                egui::ComboBox::from_id_salt("settings_adv_stream_rc")
                    .selected_text(tr(lang, &adv.rate_control))
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        for &rc in RATE_CONTROL_MODES {
                            ui.selectable_value(
                                &mut adv.rate_control,
                                rc.to_owned(),
                                tr(lang, rc),
                            );
                        }
                    });
                ui.end_row();

                if adv.rate_control == "CQP" || adv.rate_control == "CRF" {
                    ui.label(tr(lang, "CQ / CRF Level:"));
                    ui.add(
                        egui::DragValue::new(&mut adv.cq_level)
                            .speed(1)
                            .range(0..=51),
                    );
                    ui.end_row();
                } else if adv.rate_control != "Lossless" {
                    ui.label(tr(lang, "Bitrate:"));
                    ui.add(
                        egui::DragValue::new(&mut adv.bitrate_kbps)
                            .speed(50)
                            .range(500..=200_000)
                            .suffix(" Kbps"),
                    );
                    ui.end_row();

                    if adv.rate_control == "VBR" {
                        ui.label(tr(lang, "Max Bitrate:"));
                        ui.add(
                            egui::DragValue::new(&mut adv.max_bitrate_kbps)
                                .speed(50)
                                .range(500..=300_000)
                                .suffix(" Kbps"),
                        );
                        ui.end_row();
                    }
                }

                if !is_nvenc {
                    ui.checkbox(
                        &mut adv.use_custom_bufsize,
                        tr(lang, "Use Custom Buffer Size:"),
                    );
                    ui.add_enabled(
                        adv.use_custom_bufsize,
                        egui::DragValue::new(&mut adv.bufsize_kbps)
                            .speed(50)
                            .range(500..=100_000)
                            .suffix(" Kbps"),
                    );
                    ui.end_row();
                }

                ui.label(tr(lang, "Keyframe Interval (0=auto):"));
                ui.add(
                    egui::DragValue::new(&mut adv.keyint_sec)
                        .speed(1)
                        .range(0..=60)
                        .suffix(" s"),
                );
                ui.end_row();

                if is_nvenc {
                    ui.label(tr(lang, "Preset:"));
                    let preset_lbl = NVENC_PRESETS
                        .iter()
                        .find(|(id, _)| id.eq_ignore_ascii_case(&adv.preset))
                        .map_or(adv.preset.as_str(), |(_, l)| *l);
                    egui::ComboBox::from_id_salt("settings_adv_stream_nvenc_preset")
                        .selected_text(tr(lang, preset_lbl))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for &(id, label) in NVENC_PRESETS {
                                ui.selectable_value(
                                    &mut adv.preset,
                                    id.to_owned(),
                                    tr(lang, label),
                                );
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Tuning:"));
                    let tune_lbl = NVENC_TUNINGS
                        .iter()
                        .find(|(id, _)| id.eq_ignore_ascii_case(&adv.tune))
                        .map_or("High Quality", |(_, l)| *l);
                    egui::ComboBox::from_id_salt("settings_adv_stream_nvenc_tune")
                        .selected_text(tr(lang, tune_lbl))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for &(id, label) in NVENC_TUNINGS {
                                ui.selectable_value(&mut adv.tune, id.to_owned(), tr(lang, label));
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Multipass Mode:"));
                    let mp_lbl = NVENC_MULTIPASS_MODES
                        .iter()
                        .find(|(id, _)| id.eq_ignore_ascii_case(&adv.multipass))
                        .map_or("Two Passes (Quarter Resolution)", |(_, l)| *l);
                    egui::ComboBox::from_id_salt("settings_adv_stream_nvenc_multipass")
                        .selected_text(tr(lang, mp_lbl))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for &(id, label) in NVENC_MULTIPASS_MODES {
                                ui.selectable_value(
                                    &mut adv.multipass,
                                    id.to_owned(),
                                    tr(lang, label),
                                );
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Profile:"));
                    egui::ComboBox::from_id_salt("settings_adv_stream_profile")
                        .selected_text(tr(lang, &adv.profile))
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for &prof in VIDEO_PROFILES {
                                ui.selectable_value(
                                    &mut adv.profile,
                                    prof.to_owned(),
                                    tr(lang, prof),
                                );
                            }
                        });
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut adv.lookahead, tr(lang, "Look-ahead"));
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut adv.psycho_aq, tr(lang, "Adaptive Quantization"));
                    ui.end_row();

                    ui.label("GPU:");
                    ui.add(egui::DragValue::new(&mut adv.gpu_index).speed(1).range(0..=7));
                    ui.end_row();

                    ui.label(tr(lang, "Max B-frames:"));
                    ui.add(egui::DragValue::new(&mut adv.max_b_frames).speed(1).range(0..=4));
                    ui.end_row();
                } else {
                    ui.label(tr(lang, "CPU Usage Preset:"));
                    egui::ComboBox::from_id_salt("settings_adv_stream_preset")
                        .selected_text(&adv.preset)
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for &preset in ENCODER_PRESETS {
                                ui.selectable_value(&mut adv.preset, preset.to_owned(), preset);
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Profile:"));
                    egui::ComboBox::from_id_salt("settings_adv_stream_profile")
                        .selected_text(tr(lang, &adv.profile))
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for &prof in VIDEO_PROFILES {
                                ui.selectable_value(
                                    &mut adv.profile,
                                    prof.to_owned(),
                                    tr(lang, prof),
                                );
                            }
                        });
                    ui.end_row();

                    ui.label(tr(lang, "Tune:"));
                    egui::ComboBox::from_id_salt("settings_adv_stream_tune")
                        .selected_text(tr(lang, &adv.tune))
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for &tune in VIDEO_TUNES {
                                ui.selectable_value(
                                    &mut adv.tune,
                                    tune.to_owned(),
                                    tr(lang, tune),
                                );
                            }
                        });
                    ui.end_row();
                }

                ui.label(tr(lang, "Custom Encoder Options:"));
                ui.add(
                    egui::TextEdit::singleline(&mut adv.custom_x264_opts)
                        .desired_width(280.0)
                        .hint_text("e.g. rc-lookahead=20"),
                );
                ui.end_row();
            });
    });
}

/// Advanced Output Sub-tab 2: Recording (Standard and Custom Output FFmpeg).
fn render_advanced_recording_subtab(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    let adv = &mut profile.advanced_output;

    ui.horizontal(|ui| {
        ui.label(tr(lang, "Type:"));
        egui::ComboBox::from_id_salt("settings_adv_rec_type")
            .selected_text(match adv.rec_type {
                AdvancedRecType::Standard => tr(lang, "Standard"),
                AdvancedRecType::CustomFfmpeg => tr(lang, "Custom Output (FFmpeg)"),
            })
            .width(220.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut adv.rec_type,
                    AdvancedRecType::Standard,
                    tr(lang, "Standard"),
                );
                ui.selectable_value(
                    &mut adv.rec_type,
                    AdvancedRecType::CustomFfmpeg,
                    tr(lang, "Custom Output (FFmpeg)"),
                );
            });
    });

    ui.add_space(6.0);

    match adv.rec_type {
        AdvancedRecType::Standard => {
            section_card(ui, "Recording Settings", |ui| {
                egui::Grid::new("settings_adv_rec_std_grid")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(tr(lang, "Recording Path:"));
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut adv.record_path)
                                    .desired_width(250.0)
                                    .hint_text(tr(lang, "Default recordings directory")),
                            );
                            if ui.button(tr(lang, "Browse...")).clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    adv.record_path = dir.display().to_string();
                                }
                            }
                        });
                        ui.end_row();

                        ui.label("");
                        ui.checkbox(
                            &mut adv.filename_without_space,
                            tr(lang, "Generate File Name without Space"),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Recording Format:"));
                        egui::ComboBox::from_id_salt("settings_adv_rec_format")
                            .selected_text(tr(lang, recording_format_label(&adv.record_format)))
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for &(id, label) in ADVANCED_RECORDING_FORMATS {
                                    ui.selectable_value(
                                        &mut adv.record_format,
                                        id.to_owned(),
                                        tr(lang, label),
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label(tr(lang, "Audio Track:"));
                        render_track_bitmask_checkboxes(ui, &mut adv.record_tracks_mask);
                        ui.end_row();

                        ui.label(tr(lang, "Video Encoder:"));
                        let rec_venc_label = if adv.rec_video_encoder == "Use stream encoder" {
                            "Use stream encoder"
                        } else {
                            ADV_VIDEO_ENCODERS
                                .iter()
                                .find(|(id, _)| *id == adv.rec_video_encoder)
                                .map_or(adv.rec_video_encoder.as_str(), |(_, l)| *l)
                        };
                        egui::ComboBox::from_id_salt("settings_adv_rec_venc")
                            .selected_text(tr(lang, rec_venc_label))
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut adv.rec_video_encoder,
                                    "Use stream encoder".to_owned(),
                                    tr(lang, "Use stream encoder"),
                                );
                                for &(id, label) in ADV_VIDEO_ENCODERS {
                                    ui.selectable_value(
                                        &mut adv.rec_video_encoder,
                                        id.to_owned(),
                                        label,
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label(tr(lang, "Audio Encoder:"));
                        let rec_aenc_label = ADV_AUDIO_ENCODERS
                            .iter()
                            .find(|(id, _)| *id == adv.rec_audio_encoder)
                            .map_or(adv.rec_audio_encoder.as_str(), |(_, l)| *l);
                        egui::ComboBox::from_id_salt("settings_adv_rec_aenc")
                            .selected_text(rec_aenc_label)
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for &(id, label) in ADV_AUDIO_ENCODERS {
                                    ui.selectable_value(
                                        &mut adv.rec_audio_encoder,
                                        id.to_owned(),
                                        label,
                                    );
                                }
                            });
                        ui.end_row();

                        ui.checkbox(&mut adv.rec_rescale_enabled, tr(lang, "Rescale Output:"));
                        ui.add_enabled_ui(adv.rec_rescale_enabled, |ui| {
                            ui.horizontal(|ui| {
                                let filters = [
                                    (ScaleType::Bilinear, "Bilinear"),
                                    (ScaleType::Bicubic, "Bicubic"),
                                    (ScaleType::Lanczos, "Lanczos"),
                                    (ScaleType::Area, "Area"),
                                ];
                                let flt_lbl = filters
                                    .iter()
                                    .find(|(st, _)| *st == adv.rec_rescale_filter)
                                    .map_or("Bicubic", |(_, l)| *l);
                                egui::ComboBox::from_id_salt("settings_adv_rec_rescale_filter")
                                    .selected_text(tr(lang, flt_lbl))
                                    .width(100.0)
                                    .show_ui(ui, |ui| {
                                        for (st, lbl) in filters {
                                            ui.selectable_value(
                                                &mut adv.rec_rescale_filter,
                                                st,
                                                tr(lang, lbl),
                                            );
                                        }
                                    });
                                ui.label("W:");
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_rescale_width)
                                        .speed(8)
                                        .range(64..=7680),
                                );
                                ui.label("H:");
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_rescale_height)
                                        .speed(8)
                                        .range(64..=4320),
                                );
                            });
                        });
                        ui.end_row();

                        ui.label(tr(lang, "Custom Muxer Settings:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.custom_muxer_settings)
                                .desired_width(260.0)
                                .hint_text("e.g. movflags=faststart"),
                        );
                        ui.end_row();
                    });
            });

            ui.add_space(8.0);

            section_card(ui, "Automatic File Splitting", |ui| {
                ui.checkbox(
                    &mut adv.split_enabled,
                    tr(lang, "Enable Automatic File Splitting"),
                );
                ui.add_enabled_ui(adv.split_enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.radio_value(
                            &mut adv.split_mode,
                            SplitFileMode::Time,
                            tr(lang, "Split by time"),
                        );
                        ui.radio_value(
                            &mut adv.split_mode,
                            SplitFileMode::Size,
                            tr(lang, "Split by size"),
                        );
                        ui.radio_value(
                            &mut adv.split_mode,
                            SplitFileMode::Manual,
                            tr(lang, "Split manually only"),
                        );
                    });

                    ui.add_space(4.0);
                    match adv.split_mode {
                        SplitFileMode::Time => {
                            let secs = adv.split_time_secs.get_or_insert(900);
                            ui.horizontal(|ui| {
                                ui.label(tr(lang, "Split Time:"));
                                ui.add(
                                    egui::DragValue::new(secs)
                                        .speed(10)
                                        .range(10..=86_400)
                                        .suffix(" s"),
                                );
                            });
                        }
                        SplitFileMode::Size => {
                            let mb = adv.split_size_mb.get_or_insert(2048);
                            ui.horizontal(|ui| {
                                ui.label(tr(lang, "Split Size:"));
                                ui.add(
                                    egui::DragValue::new(mb)
                                        .speed(64)
                                        .range(16..=1_048_576)
                                        .suffix(" MB"),
                                );
                            });
                        }
                        SplitFileMode::Manual => {
                            ui.label(
                                RichText::new(tr(
                                    lang,
                                    "Recording splits only when triggered manually via hotkey or Controls.",
                                ))
                                .small()
                                .color(TEXT_MUTED),
                            );
                        }
                    }
                });
            });

            ui.add_space(8.0);

            let uses_own_encoder = adv.rec_video_encoder != "Use stream encoder";
            let rec_is_nvenc = is_nvenc_encoder_id(&adv.rec_video_encoder);
            section_card(ui, "Encoder Settings", |ui| {
                if !uses_own_encoder {
                    ui.label(
                        RichText::new(tr(
                            lang,
                            "Using the Streaming tab video encoder configuration.",
                        ))
                        .small()
                        .color(TEXT_MUTED),
                    );
                }
                ui.add_enabled_ui(uses_own_encoder, |ui| {
                    egui::Grid::new("settings_adv_rec_enc_grid")
                        .num_columns(2)
                        .spacing([14.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(tr(lang, "Rate Control:"));
                            egui::ComboBox::from_id_salt("settings_adv_rec_rc")
                                .selected_text(tr(lang, &adv.rec_rate_control))
                                .width(200.0)
                                .show_ui(ui, |ui| {
                                    for &rc in RATE_CONTROL_MODES {
                                        ui.selectable_value(
                                            &mut adv.rec_rate_control,
                                            rc.to_owned(),
                                            tr(lang, rc),
                                        );
                                    }
                                });
                            ui.end_row();

                            if adv.rec_rate_control == "CQP" || adv.rec_rate_control == "CRF" {
                                ui.label(tr(lang, "CQ / CRF Level:"));
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_cq_level)
                                        .speed(1)
                                        .range(0..=51),
                                );
                                ui.end_row();
                            } else if adv.rec_rate_control != "Lossless" {
                                ui.label(tr(lang, "Bitrate:"));
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_bitrate_kbps)
                                        .speed(100)
                                        .range(500..=200_000)
                                        .suffix(" Kbps"),
                                );
                                ui.end_row();

                                if adv.rec_rate_control == "VBR" {
                                    ui.label(tr(lang, "Max Bitrate:"));
                                    ui.add(
                                        egui::DragValue::new(&mut adv.rec_max_bitrate_kbps)
                                            .speed(100)
                                            .range(500..=300_000)
                                            .suffix(" Kbps"),
                                    );
                                    ui.end_row();
                                }
                            }

                            ui.label(tr(lang, "Keyframe Interval (0=auto):"));
                            ui.add(
                                egui::DragValue::new(&mut adv.rec_keyint_sec)
                                    .speed(1)
                                    .range(0..=60)
                                    .suffix(" s"),
                            );
                            ui.end_row();

                            if rec_is_nvenc {
                                ui.label(tr(lang, "Preset:"));
                                let preset_lbl = NVENC_PRESETS
                                    .iter()
                                    .find(|(id, _)| id.eq_ignore_ascii_case(&adv.rec_preset))
                                    .map_or(adv.rec_preset.as_str(), |(_, l)| *l);
                                egui::ComboBox::from_id_salt("settings_adv_rec_nvenc_preset")
                                    .selected_text(tr(lang, preset_lbl))
                                    .width(240.0)
                                    .show_ui(ui, |ui| {
                                        for &(id, label) in NVENC_PRESETS {
                                            ui.selectable_value(
                                                &mut adv.rec_preset,
                                                id.to_owned(),
                                                tr(lang, label),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr(lang, "Tuning:"));
                                let tune_lbl = NVENC_TUNINGS
                                    .iter()
                                    .find(|(id, _)| id.eq_ignore_ascii_case(&adv.rec_tune))
                                    .map_or("High Quality", |(_, l)| *l);
                                egui::ComboBox::from_id_salt("settings_adv_rec_nvenc_tune")
                                    .selected_text(tr(lang, tune_lbl))
                                    .width(240.0)
                                    .show_ui(ui, |ui| {
                                        for &(id, label) in NVENC_TUNINGS {
                                            ui.selectable_value(
                                                &mut adv.rec_tune,
                                                id.to_owned(),
                                                tr(lang, label),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr(lang, "Multipass Mode:"));
                                let mp_lbl = NVENC_MULTIPASS_MODES
                                    .iter()
                                    .find(|(id, _)| id.eq_ignore_ascii_case(&adv.rec_multipass))
                                    .map_or("Two Passes (Quarter Resolution)", |(_, l)| *l);
                                egui::ComboBox::from_id_salt("settings_adv_rec_nvenc_multipass")
                                    .selected_text(tr(lang, mp_lbl))
                                    .width(240.0)
                                    .show_ui(ui, |ui| {
                                        for &(id, label) in NVENC_MULTIPASS_MODES {
                                            ui.selectable_value(
                                                &mut adv.rec_multipass,
                                                id.to_owned(),
                                                tr(lang, label),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr(lang, "Profile:"));
                                egui::ComboBox::from_id_salt("settings_adv_rec_profile")
                                    .selected_text(tr(lang, &adv.rec_profile))
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        for &prof in VIDEO_PROFILES {
                                            ui.selectable_value(
                                                &mut adv.rec_profile,
                                                prof.to_owned(),
                                                tr(lang, prof),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label("");
                                ui.checkbox(&mut adv.rec_lookahead, tr(lang, "Look-ahead"));
                                ui.end_row();

                                ui.label("");
                                ui.checkbox(
                                    &mut adv.rec_psycho_aq,
                                    tr(lang, "Adaptive Quantization"),
                                );
                                ui.end_row();

                                ui.label("GPU:");
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_gpu_index)
                                        .speed(1)
                                        .range(0..=7),
                                );
                                ui.end_row();

                                ui.label(tr(lang, "Max B-frames:"));
                                ui.add(
                                    egui::DragValue::new(&mut adv.rec_max_b_frames)
                                        .speed(1)
                                        .range(0..=4),
                                );
                                ui.end_row();
                            } else {
                                ui.label(tr(lang, "Preset:"));
                                egui::ComboBox::from_id_salt("settings_adv_rec_preset")
                                    .selected_text(&adv.rec_preset)
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        for &preset in ENCODER_PRESETS {
                                            ui.selectable_value(
                                                &mut adv.rec_preset,
                                                preset.to_owned(),
                                                preset,
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr(lang, "Profile:"));
                                egui::ComboBox::from_id_salt("settings_adv_rec_profile")
                                    .selected_text(tr(lang, &adv.rec_profile))
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        for &prof in VIDEO_PROFILES {
                                            ui.selectable_value(
                                                &mut adv.rec_profile,
                                                prof.to_owned(),
                                                tr(lang, prof),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(tr(lang, "Tune:"));
                                egui::ComboBox::from_id_salt("settings_adv_rec_tune")
                                    .selected_text(tr(lang, &adv.rec_tune))
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        for &tune in VIDEO_TUNES {
                                            ui.selectable_value(
                                                &mut adv.rec_tune,
                                                tune.to_owned(),
                                                tr(lang, tune),
                                            );
                                        }
                                    });
                                ui.end_row();
                            }

                            ui.label(tr(lang, "Custom Encoder Options:"));
                            ui.add(
                                egui::TextEdit::singleline(&mut adv.rec_custom_opts)
                                    .desired_width(260.0),
                            );
                            ui.end_row();
                        });
                });
            });
        }
        AdvancedRecType::CustomFfmpeg => {
            section_card(ui, "Custom Output (FFmpeg)", |ui| {
                egui::Grid::new("settings_adv_ffmpeg_grid")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(tr(lang, "FFmpeg Output Type:"));
                        egui::ComboBox::from_id_salt("settings_adv_ffmpeg_type")
                            .selected_text(if adv.ffmpeg_output_to_file {
                                tr(lang, "Output to File")
                            } else {
                                tr(lang, "Output to URL")
                            })
                            .width(200.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut adv.ffmpeg_output_to_file,
                                    true,
                                    tr(lang, "Output to File"),
                                );
                                ui.selectable_value(
                                    &mut adv.ffmpeg_output_to_file,
                                    false,
                                    tr(lang, "Output to URL"),
                                );
                            });
                        ui.end_row();

                        ui.label(if adv.ffmpeg_output_to_file {
                            tr(lang, "File Path:")
                        } else {
                            tr(lang, "File Path or URL:")
                        });
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut adv.ffmpeg_url)
                                    .desired_width(260.0)
                                    .hint_text(tr(lang, "Output folder or udp:// / rtmp:// URL")),
                            );
                            if ui.button(tr(lang, "Browse...")).clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    adv.ffmpeg_url = dir.display().to_string();
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(tr(lang, "Container Format:"));
                        egui::ComboBox::from_id_salt("settings_adv_ffmpeg_format")
                            .selected_text(&adv.ffmpeg_format)
                            .width(180.0)
                            .show_ui(ui, |ui| {
                                for &fmt in FFMPEG_FORMATS {
                                    ui.selectable_value(
                                        &mut adv.ffmpeg_format,
                                        fmt.to_owned(),
                                        fmt,
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label(tr(lang, "Muxer Settings (if any):"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.custom_muxer_settings)
                                .desired_width(260.0),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Video Bitrate:"));
                        ui.add(
                            egui::DragValue::new(&mut adv.ffmpeg_video_bitrate_kbps)
                                .speed(100)
                                .range(500..=300_000)
                                .suffix(" Kbps"),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Keyframe interval (frames):"));
                        ui.add(
                            egui::DragValue::new(&mut adv.ffmpeg_gop_size)
                                .speed(10)
                                .range(0..=10_000),
                        );
                        ui.end_row();

                        ui.checkbox(&mut adv.ffmpeg_rescale_enabled, tr(lang, "Rescale Output:"));
                        ui.add_enabled_ui(adv.ffmpeg_rescale_enabled, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("W:");
                                ui.add(
                                    egui::DragValue::new(&mut adv.ffmpeg_rescale_width)
                                        .speed(8)
                                        .range(64..=7680),
                                );
                                ui.label("H:");
                                ui.add(
                                    egui::DragValue::new(&mut adv.ffmpeg_rescale_height)
                                        .speed(8)
                                        .range(64..=4320),
                                );
                            });
                        });
                        ui.end_row();

                        ui.label(tr(lang, "Video Encoder:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.ffmpeg_video_encoder)
                                .desired_width(260.0)
                                .hint_text(tr(
                                    lang,
                                    "Default (e.g. hevc_nvenc, h264_nvenc, libx264)",
                                )),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Video Encoder Settings:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.ffmpeg_video_encoder_settings)
                                .desired_width(260.0),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Audio Bitrate:"));
                        ui.add(
                            egui::DragValue::new(&mut adv.ffmpeg_audio_bitrate_kbps)
                                .speed(16)
                                .range(32..=512)
                                .suffix(" Kbps"),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Audio Tracks:"));
                        render_track_bitmask_checkboxes(ui, &mut adv.record_tracks_mask);
                        ui.end_row();

                        ui.label(tr(lang, "Audio Encoder:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.ffmpeg_audio_encoder)
                                .desired_width(260.0)
                                .hint_text(tr(lang, "Default (e.g. aac, libopus, pcm_s16le)")),
                        );
                        ui.end_row();

                        ui.label(tr(lang, "Audio Encoder Settings:"));
                        ui.add(
                            egui::TextEdit::singleline(&mut adv.ffmpeg_audio_encoder_settings)
                                .desired_width(260.0),
                        );
                        ui.end_row();
                    });
            });
        }
    }
}

/// Advanced Output Sub-tab 3: Audio (6 tracks with bitrate and custom track name).
fn render_advanced_audio_subtab(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    section_card(ui, "Per-Track Audio Bitrates & Names", |ui| {
        egui::Grid::new("settings_adv_per_track_grid")
            .num_columns(3)
            .striped(true)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.strong(tr(lang, "Track"));
                ui.strong(tr(lang, "Audio Bitrate"));
                ui.strong(tr(lang, "Track Name"));
                ui.end_row();

                for idx in 0..6usize {
                    ui.label(if lang.is_zh() {
                        format!("音轨 {}", idx + 1)
                    } else {
                        format!("Track {}", idx + 1)
                    });
                    egui::ComboBox::from_id_salt(format!("adv_track_bitrate_{idx}"))
                        .selected_text(format!(
                            "{} Kbps",
                            profile.advanced_output.track_bitrates[idx]
                        ))
                        .show_ui(ui, |ui| {
                            for &br in AUDIO_BITRATES_KBPS {
                                ui.selectable_value(
                                    &mut profile.advanced_output.track_bitrates[idx],
                                    br,
                                    format!("{br} Kbps"),
                                );
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.advanced_output.track_names[idx])
                            .desired_width(220.0),
                    );
                    ui.end_row();
                }
            });
    });
}

/// Advanced Output Sub-tab 4: Replay Buffer.
fn render_advanced_replay_subtab(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    let adv = &mut profile.advanced_output;
    section_card(ui, "Replay Buffer", |ui| {
        ui.checkbox(&mut adv.replay_buffer_enabled, tr(lang, "Enable Replay Buffer"));
        ui.add_enabled_ui(adv.replay_buffer_enabled, |ui| {
            egui::Grid::new("settings_adv_replay_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Maximum Replay Time:"));
                    ui.add(
                        egui::DragValue::new(&mut adv.replay_buffer_secs)
                            .speed(1)
                            .range(5..=3600)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Maximum Memory:"));
                    ui.add(
                        egui::DragValue::new(&mut adv.replay_buffer_max_mb)
                            .speed(16)
                            .range(64..=8192)
                            .suffix(" MB"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Filename Prefix:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut adv.replay_buffer_prefix)
                            .desired_width(220.0),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Filename Suffix:"));
                    ui.add(
                        egui::TextEdit::singleline(&mut adv.replay_buffer_suffix)
                            .desired_width(220.0),
                    );
                    ui.end_row();
                });
        });
    });
}

/// Renders six inline track checkboxes (`1..=6`) manipulating `mask`.
fn render_track_bitmask_checkboxes(ui: &mut egui::Ui, mask: &mut u8) {
    ui.horizontal(|ui| {
        for idx in 0..6usize {
            let mut enabled = (*mask & (1 << idx)) != 0;
            if ui.checkbox(&mut enabled, format!("{}", idx + 1)).changed() {
                *mask = set_track_bit(*mask, idx, enabled);
            }
        }
    });
}

/// Helper rendering a global audio device selector preserving any saved/offline custom device ID.
fn render_audio_device_combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    selected_id: &mut String,
    devices: &[CaptureTarget],
    allow_disabled: bool,
) -> Option<String> {
    let lang = active_language(ui.ctx());
    let mut selected_display_name: Option<String> = None;

    let current_label: String = if selected_id.eq_ignore_ascii_case("disabled") {
        tr(lang, "Disabled").to_owned()
    } else if selected_id.is_empty() || selected_id.eq_ignore_ascii_case("default") {
        tr(lang, "Default").to_owned()
    } else if let Some(dev) = devices.iter().find(|d| d.id.as_str() == selected_id) {
        tr_target_label(lang, &dev.display_name)
    } else if lang.is_zh() {
        format!("{selected_id}（已保存 / 离线）")
    } else {
        format!("{selected_id} (Saved / Offline)")
    };

    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(&current_label)
        .width(300.0)
        .show_ui(ui, |ui| {
            if allow_disabled
                && ui
                    .selectable_value(selected_id, "disabled".to_owned(), tr(lang, "Disabled"))
                    .changed()
            {
                selected_display_name = Some("Disabled".to_owned());
            }
            if ui
                .selectable_value(selected_id, "default".to_owned(), tr(lang, "Default"))
                .changed()
            {
                selected_display_name = Some("Default".to_owned());
            }
            for dev in devices {
                if ui
                    .selectable_value(
                        selected_id,
                        dev.id.as_str().to_owned(),
                        tr_target_label(lang, &dev.display_name),
                    )
                    .changed()
                {
                    selected_display_name = Some(dev.display_name.clone());
                }
            }
            let is_known = selected_id.is_empty()
                || selected_id.eq_ignore_ascii_case("default")
                || selected_id.eq_ignore_ascii_case("disabled")
                || devices.iter().any(|d| d.id.as_str() == selected_id);
            if !is_known {
                let preserved = selected_id.clone();
                let label = if lang.is_zh() {
                    format!("{preserved}（已保存 / 离线）")
                } else {
                    format!("{preserved} (Saved / Offline)")
                };
                ui.selectable_value(selected_id, preserved, label);
            }
        });

    selected_display_name
}

/// Tab 5: Global Audio settings (General, Global Audio Devices, Meters, Advanced).
fn render_audio_tab(
    ui: &mut egui::Ui,
    profile: &mut ProfileConfig,
    output_devices: &mut Vec<CaptureTarget>,
    input_devices: &mut Vec<CaptureTarget>,
    runtime: &StudioRuntime,
) {
    let lang = active_language(ui.ctx());
    section_card(ui, "General", |ui| {
        egui::Grid::new("settings_audio_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Sample Rate:"));
                let sr_label = match profile.audio.sample_rate {
                    44_100 => "44.1 kHz".to_owned(),
                    48_000 => "48 kHz".to_owned(),
                    hz => format!("{hz} Hz"),
                };
                egui::ComboBox::from_id_salt("settings_audio_sample_rate")
                    .selected_text(sr_label)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut profile.audio.sample_rate, 44_100, "44.1 kHz");
                        ui.selectable_value(&mut profile.audio.sample_rate, 48_000, "48 kHz");
                    });
                ui.end_row();

                ui.label(tr(lang, "Channels:"));
                let layouts = [
                    SpeakerLayout::Mono,
                    SpeakerLayout::Stereo,
                    SpeakerLayout::Surround2_1,
                    SpeakerLayout::Surround4_0,
                    SpeakerLayout::Surround4_1,
                    SpeakerLayout::Surround5_1,
                    SpeakerLayout::Surround7_1,
                ];
                egui::ComboBox::from_id_salt("settings_audio_speakers")
                    .selected_text(tr(lang, profile.audio.speakers.label()))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for layout in layouts {
                            let disp = if lang.is_zh() {
                                format!("{}（{} 声道）", tr(lang, layout.label()), layout.channels())
                            } else {
                                format!("{} ({} ch)", layout.label(), layout.channels())
                            };
                            ui.selectable_value(&mut profile.audio.speakers, layout, disp);
                        }
                    });
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Global Audio Devices", |ui| {
        ui.horizontal(|ui| {
            if ui.small_button(tr(lang, "Refresh Devices")).clicked() {
                *output_devices = runtime.list_capture_targets(CaptureKind::AudioOutput);
                *input_devices = runtime.list_capture_targets(CaptureKind::AudioInput);
            }
            ui.label(
                RichText::new(if lang.is_zh() {
                    format!(
                        "已检测到 {} 个播放设备，{} 个采集设备",
                        output_devices.len(),
                        input_devices.len()
                    )
                } else {
                    format!(
                        "{} playback, {} capture devices detected",
                        output_devices.len(),
                        input_devices.len()
                    )
                })
                .small()
                .color(TEXT_MUTED),
            );
        });
        ui.add_space(4.0);

        let dev_cfg = &mut profile.audio_devices;
        egui::Grid::new("settings_audio_devices_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Desktop Audio:"));
                render_audio_device_combo(
                    ui,
                    "audio_desktop_1",
                    &mut dev_cfg.desktop_audio_1,
                    output_devices,
                    true,
                );
                ui.end_row();

                ui.label(tr(lang, "Desktop Audio 2:"));
                render_audio_device_combo(
                    ui,
                    "audio_desktop_2",
                    &mut dev_cfg.desktop_audio_2,
                    output_devices,
                    true,
                );
                ui.end_row();

                ui.label(tr(lang, "Mic/Auxiliary Audio:"));
                render_audio_device_combo(
                    ui,
                    "audio_mic_1",
                    &mut dev_cfg.mic_aux_1,
                    input_devices,
                    true,
                );
                ui.end_row();

                ui.label(tr(lang, "Mic/Auxiliary Audio 2:"));
                render_audio_device_combo(
                    ui,
                    "audio_mic_2",
                    &mut dev_cfg.mic_aux_2,
                    input_devices,
                    true,
                );
                ui.end_row();

                ui.label(tr(lang, "Mic/Auxiliary Audio 3:"));
                render_audio_device_combo(
                    ui,
                    "audio_mic_3",
                    &mut dev_cfg.mic_aux_3,
                    input_devices,
                    true,
                );
                ui.end_row();

                ui.label(tr(lang, "Mic/Auxiliary Audio 4:"));
                render_audio_device_combo(
                    ui,
                    "audio_mic_4",
                    &mut dev_cfg.mic_aux_4,
                    input_devices,
                    true,
                );
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Meters", |ui| {
        let dev_cfg = &mut profile.audio_devices;
        egui::Grid::new("settings_audio_meters_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Decay Rate:"));
                let decay_opts = [
                    (MeterDecayRate::Fast, "Fast (23.53 dB/s)"),
                    (MeterDecayRate::Medium, "Medium (11.76 dB/s)"),
                    (MeterDecayRate::Slow, "Slow (8.57 dB/s)"),
                ];
                let decay_lbl = decay_opts
                    .iter()
                    .find(|(r, _)| *r == dev_cfg.meter_decay_rate)
                    .map_or("Fast (23.53 dB/s)", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_audio_decay_rate")
                    .selected_text(tr(lang, decay_lbl))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for (rate, label) in decay_opts {
                            ui.selectable_value(
                                &mut dev_cfg.meter_decay_rate,
                                rate,
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Peak Meter Type:"));
                let peak_opts = [
                    (PeakMeterType::SamplePeak, "Sample Peak"),
                    (PeakMeterType::TruePeak, "True Peak (Higher CPU)"),
                ];
                let peak_lbl = peak_opts
                    .iter()
                    .find(|(p, _)| *p == dev_cfg.peak_meter_type)
                    .map_or("Sample Peak", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_audio_peak_type")
                    .selected_text(tr(lang, peak_lbl))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for (pt, label) in peak_opts {
                            ui.selectable_value(&mut dev_cfg.peak_meter_type, pt, tr(lang, label));
                        }
                    });
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Advanced", |ui| {
        let dev_cfg = &mut profile.audio_devices;
        egui::Grid::new("settings_audio_adv_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Monitoring Device:"));
                if let Some(new_name) = render_audio_device_combo(
                    ui,
                    "audio_monitoring_device",
                    &mut dev_cfg.monitoring_device_id,
                    output_devices,
                    false,
                ) {
                    dev_cfg.monitoring_device_name = new_name;
                }
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut dev_cfg.disable_audio_ducking,
            tr(lang, "Disable Windows audio ducking"),
        );
        ui.checkbox(
            &mut dev_cfg.low_latency_buffering,
            tr(lang, "Low Latency Audio Buffering Mode"),
        );
    });
}

/// Tab 6: Video canvas, output scaling, aspect ratio, downscale filter, and Common/Integer/Fractional FPS.
fn render_video_tab(ui: &mut egui::Ui, profile: &mut ProfileConfig) {
    let lang = active_language(ui.ctx());
    let format_res_display = |w: u32, h: u32| -> String {
        let raw = resolution_label(w, h);
        if lang.is_zh() {
            if let Some(rest) = raw.strip_prefix("Custom ") {
                format!("自定义 {rest}")
            } else {
                tr(lang, &raw).to_owned()
            }
        } else {
            raw
        }
    };

    section_card(ui, "Video Resolution & Frame Rate", |ui| {
        egui::Grid::new("settings_video_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Base (Canvas) Resolution:"));
                ui.vertical(|ui| {
                    let current =
                        format_res_display(profile.video.base_width, profile.video.base_height);
                    egui::ComboBox::from_id_salt("settings_video_base_res")
                        .selected_text(current)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for &(label, w, h) in RESOLUTION_PRESETS {
                                let selected =
                                    profile.video.base_width == w && profile.video.base_height == h;
                                if ui.selectable_label(selected, tr(lang, label)).clicked() {
                                    profile.video.base_width = w;
                                    profile.video.base_height = h;
                                }
                            }
                        });
                    ui.horizontal(|ui| {
                        ui.label("W:");
                        ui.add(
                            egui::DragValue::new(&mut profile.video.base_width)
                                .speed(8)
                                .range(64..=7680),
                        );
                        ui.label("H:");
                        ui.add(
                            egui::DragValue::new(&mut profile.video.base_height)
                                .speed(8)
                                .range(64..=4320),
                        );
                        let ratio =
                            aspect_ratio_label(profile.video.base_width, profile.video.base_height);
                        ui.label(
                            RichText::new(if lang.is_zh() {
                                format!("宽高比：{ratio}")
                            } else {
                                format!("Aspect Ratio: {ratio}")
                            })
                            .small()
                            .color(TEXT_MUTED),
                        );
                    });
                });
                ui.end_row();

                ui.label(tr(lang, "Output (Scaled) Resolution:"));
                ui.vertical(|ui| {
                    let current =
                        format_res_display(profile.video.output_width, profile.video.output_height);
                    egui::ComboBox::from_id_salt("settings_video_output_res")
                        .selected_text(current)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for &(label, w, h) in RESOLUTION_PRESETS {
                                let selected = profile.video.output_width == w
                                    && profile.video.output_height == h;
                                if ui.selectable_label(selected, tr(lang, label)).clicked() {
                                    profile.video.output_width = w;
                                    profile.video.output_height = h;
                                }
                            }
                        });
                    ui.horizontal(|ui| {
                        ui.label("W:");
                        ui.add(
                            egui::DragValue::new(&mut profile.video.output_width)
                                .speed(8)
                                .range(64..=7680),
                        );
                        ui.label("H:");
                        ui.add(
                            egui::DragValue::new(&mut profile.video.output_height)
                                .speed(8)
                                .range(64..=4320),
                        );
                        let ratio = aspect_ratio_label(
                            profile.video.output_width,
                            profile.video.output_height,
                        );
                        ui.label(
                            RichText::new(if lang.is_zh() {
                                format!("宽高比：{ratio}")
                            } else {
                                format!("Aspect Ratio: {ratio}")
                            })
                            .small()
                            .color(TEXT_MUTED),
                        );
                    });
                });
                ui.end_row();

                ui.label(tr(lang, "Downscale Filter:"));
                let filters = [
                    (ScaleType::Bilinear, "Bilinear (Fastest, blurry if scaling)"),
                    (ScaleType::Area, "Area (Weighted sum, 4/6/9 samples)"),
                    (ScaleType::Bicubic, "Bicubic (Sharpened scaling, 16 samples)"),
                    (ScaleType::Lanczos, "Lanczos (Sharpened scaling, 36 samples)"),
                ];
                let scale_label = filters
                    .iter()
                    .find(|(st, _)| *st == profile.video.scale_type)
                    .map_or("Bicubic", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_video_scale_type")
                    .selected_text(tr(lang, scale_label))
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        for (st, label) in filters {
                            ui.selectable_value(&mut profile.video.scale_type, st, tr(lang, label));
                        }
                    });
                ui.end_row();

                let fps_types = [
                    (FpsType::Common, "Common FPS Values"),
                    (FpsType::Integer, "Integer FPS Value"),
                    (FpsType::Fractional, "Fractional FPS Value"),
                ];
                let fps_type_label = fps_types
                    .iter()
                    .find(|(t, _)| *t == profile.video.fps_type)
                    .map_or("Common FPS Values", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_video_fps_type")
                    .selected_text(tr(lang, fps_type_label))
                    .width(175.0)
                    .show_ui(ui, |ui| {
                        for (ft, label) in fps_types {
                            if ui
                                .selectable_value(&mut profile.video.fps_type, ft, tr(lang, label))
                                .changed()
                                && ft == FpsType::Integer
                            {
                                let rounded = profile.video.fps().round().clamp(1.0, 1000.0) as u32;
                                profile.video.fps_num = rounded;
                                profile.video.fps_den = 1;
                            }
                        }
                    });

                match profile.video.fps_type {
                    FpsType::Common => {
                        let cur_fps =
                            common_fps_label(profile.video.fps_num, profile.video.fps_den);
                        egui::ComboBox::from_id_salt("settings_video_fps_common")
                            .selected_text(tr(lang, &cur_fps))
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for &(label, num, den) in COMMON_FPS_VALUES {
                                    let selected =
                                        profile.video.fps_num == num && profile.video.fps_den == den;
                                    if ui.selectable_label(selected, label).clicked() {
                                        profile.video.fps_num = num;
                                        profile.video.fps_den = den;
                                    }
                                }
                            });
                    }
                    FpsType::Integer => {
                        let mut int_fps = if profile.video.fps_den == 0 {
                            60
                        } else {
                            (profile.video.fps_num / profile.video.fps_den).clamp(1, 1000)
                        };
                        if ui
                            .add(
                                egui::DragValue::new(&mut int_fps)
                                    .speed(1)
                                    .range(1..=1000)
                                    .suffix(" FPS"),
                            )
                            .changed()
                        {
                            profile.video.fps_num = int_fps;
                            profile.video.fps_den = 1;
                        }
                    }
                    FpsType::Fractional => {
                        ui.horizontal(|ui| {
                            ui.label(tr(lang, "Num:"));
                            ui.add(
                                egui::DragValue::new(&mut profile.video.fps_num)
                                    .speed(1)
                                    .range(1..=1_000_000),
                            );
                            ui.label(tr(lang, "Den:"));
                            ui.add(
                                egui::DragValue::new(&mut profile.video.fps_den)
                                    .speed(1)
                                    .range(1..=1_000_000),
                            );
                            ui.label(
                                RichText::new(format!("({:.2} FPS)", profile.video.fps()))
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                        });
                    }
                }
                ui.end_row();
            });
    });
}

/// Classifies a [`HotkeyAction`] into one of the four OBS Hotkeys tab groups.
fn classify_hotkey_group(action: &HotkeyAction) -> HotkeyGroup {
    match action {
        HotkeyAction::SwitchScene(_)
        | HotkeyAction::ToggleItemVisible(_, _)
        | HotkeyAction::ShowSceneItem { .. }
        | HotkeyAction::HideSceneItem { .. } => HotkeyGroup::Scenes,
        HotkeyAction::ToggleMute(_)
        | HotkeyAction::MuteSource(_)
        | HotkeyAction::UnmuteSource(_)
        | HotkeyAction::PushToMute(_)
        | HotkeyAction::PushToTalk(_) => HotkeyGroup::Sources,
        HotkeyAction::TriggerTransition | HotkeyAction::TriggerSpecificTransition(_) => {
            HotkeyGroup::Transitions
        }
        HotkeyAction::StartStreaming
        | HotkeyAction::StopStreaming
        | HotkeyAction::StartRecording
        | HotkeyAction::StopRecording
        | HotkeyAction::PauseRecording
        | HotkeyAction::UnpauseRecording
        | HotkeyAction::TogglePauseRecording
        | HotkeyAction::SaveReplayBuffer
        | HotkeyAction::ToggleStudioMode
        | HotkeyAction::TogglePreview
        | HotkeyAction::ScreenshotPreview
        | HotkeyAction::ScreenshotSource
        | HotkeyAction::Custom(_) => HotkeyGroup::General,
    }
}

/// Builds the complete merged list of hotkey rows from `profile.hotkeys` plus canonical Studio,
/// scene, source, and transition actions from `snapshot`.
fn collect_hotkey_rows(
    profile: &ProfileConfig,
    snapshot: &HotkeyCollectionSnapshot,
) -> Vec<HotkeyBinding> {
    let mut rows: Vec<HotkeyBinding> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    let mut push_or_existing = |id: String, label: String, action: HotkeyAction| {
        if !seen_ids.insert(id.clone()) {
            return;
        }
        if let Some(existing) = profile.hotkeys.get(&id) {
            rows.push(existing.clone());
        } else {
            rows.push(HotkeyBinding::new(id, label, action));
        }
    };

    // 1. Canonical General / Outputs actions.
    let canonical_general: &[(&str, &str, HotkeyAction)] = &[
        (
            "studio.start_streaming",
            "Start Streaming",
            HotkeyAction::StartStreaming,
        ),
        (
            "studio.stop_streaming",
            "Stop Streaming",
            HotkeyAction::StopStreaming,
        ),
        (
            "studio.start_recording",
            "Start Recording",
            HotkeyAction::StartRecording,
        ),
        (
            "studio.stop_recording",
            "Stop Recording",
            HotkeyAction::StopRecording,
        ),
        (
            "studio.pause_recording",
            "Pause Recording",
            HotkeyAction::PauseRecording,
        ),
        (
            "studio.unpause_recording",
            "Unpause Recording",
            HotkeyAction::UnpauseRecording,
        ),
        (
            "studio.toggle_pause_recording",
            "Toggle Pause Recording",
            HotkeyAction::TogglePauseRecording,
        ),
        (
            "studio.save_replay_buffer",
            "Save Replay Buffer",
            HotkeyAction::SaveReplayBuffer,
        ),
        (
            "studio.toggle_studio_mode",
            "Toggle Studio Mode",
            HotkeyAction::ToggleStudioMode,
        ),
        (
            "studio.toggle_preview",
            "Toggle Preview",
            HotkeyAction::TogglePreview,
        ),
        (
            "studio.screenshot_preview",
            "Screenshot Output",
            HotkeyAction::ScreenshotPreview,
        ),
        (
            "studio.screenshot_source",
            "Screenshot Selected Source",
            HotkeyAction::ScreenshotSource,
        ),
    ];
    for (id, label, action) in canonical_general {
        push_or_existing((*id).to_owned(), (*label).to_owned(), action.clone());
    }

    // 2. Canonical Transitions actions.
    push_or_existing(
        "studio.trigger_transition".to_owned(),
        "Transition (Studio Mode)".to_owned(),
        HotkeyAction::TriggerTransition,
    );
    for (tr_id, name) in &snapshot.transitions {
        push_or_existing(
            format!("transition.{tr_id}"),
            format!("Transition: {name}"),
            HotkeyAction::TriggerSpecificTransition(*tr_id),
        );
    }

    // 3. Active collection Scenes.
    for (scene_id, name) in &snapshot.scenes {
        push_or_existing(
            format!("scene.switch.{scene_id}"),
            format!("Switch to scene: {name}"),
            HotkeyAction::SwitchScene(*scene_id),
        );
    }

    // 4. Active collection Sources (Mute / Unmute / Push-to-Mute / Push-to-Talk).
    for (src_id, name) in &snapshot.sources {
        push_or_existing(
            format!("source.mute.{src_id}"),
            format!("{name}: Mute"),
            HotkeyAction::MuteSource(*src_id),
        );
        push_or_existing(
            format!("source.unmute.{src_id}"),
            format!("{name}: Unmute"),
            HotkeyAction::UnmuteSource(*src_id),
        );
        push_or_existing(
            format!("source.toggle_mute.{src_id}"),
            format!("{name}: Toggle Mute"),
            HotkeyAction::ToggleMute(*src_id),
        );
        push_or_existing(
            format!("source.push_to_mute.{src_id}"),
            format!("{name}: Push-to-Mute"),
            HotkeyAction::PushToMute(*src_id),
        );
        push_or_existing(
            format!("source.push_to_talk.{src_id}"),
            format!("{name}: Push-to-Talk"),
            HotkeyAction::PushToTalk(*src_id),
        );
    }

    // 5. Any additional bindings already stored in the profile registry.
    for binding in profile.hotkeys.bindings() {
        if seen_ids.insert(binding.id.clone()) {
            rows.push(binding.clone());
        }
    }

    rows
}

/// Captures the first freshly pressed non-repeat keyboard event from `ui.input`.
fn poll_captured_key_event(ui: &egui::Ui) -> Option<(egui::Key, egui::Modifiers)> {
    ui.input(|input| {
        for ev in &input.events {
            if let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = ev
            {
                return Some((*key, *modifiers));
            }
        }
        None
    })
}

/// Tab 7: Grouped interactive Hotkeys recorder with name filter, Filter-by-Hotkey, and conflict badges.
fn render_hotkeys_tab(
    ui: &mut egui::Ui,
    profile: &mut ProfileConfig,
    snapshot: &HotkeyCollectionSnapshot,
    search_query: &mut String,
    recording_hotkey: &mut Option<(String, Option<usize>)>,
    capturing_filter_hotkey: &mut bool,
    hotkey_filter_combo: &mut Option<KeyCombination>,
) {
    let all_rows = collect_hotkey_rows(profile, snapshot);

    // Handle active key capture for either "Filter by Hotkey" or a binding slot.
    if *capturing_filter_hotkey {
        if let Some((key, mods)) = poll_captured_key_event(ui) {
            match key {
                egui::Key::Escape => {
                    *capturing_filter_hotkey = false;
                }
                egui::Key::Backspace => {
                    *hotkey_filter_combo = None;
                    *capturing_filter_hotkey = false;
                }
                _ => {
                    *hotkey_filter_combo = Some(egui_key_to_combo(key, mods));
                    *capturing_filter_hotkey = false;
                }
            }
        }
    } else if let Some((target_id, slot_idx)) = recording_hotkey.clone() {
        if let Some((key, mods)) = poll_captured_key_event(ui) {
            match key {
                egui::Key::Escape => {
                    *recording_hotkey = None;
                }
                egui::Key::Backspace => {
                    if let Some(idx) = slot_idx {
                        if let Some(mut updated) = profile.hotkeys.get(&target_id).cloned() {
                            if idx < updated.combos.len() {
                                updated.combos.remove(idx);
                                profile.hotkeys.register(updated);
                            }
                        }
                    }
                    *recording_hotkey = None;
                }
                _ => {
                    let combo = egui_key_to_combo(key, mods);
                    let mut updated = profile
                        .hotkeys
                        .get(&target_id)
                        .cloned()
                        .or_else(|| all_rows.iter().find(|r| r.id == target_id).cloned());
                    if let Some(ref mut binding) = updated {
                        match slot_idx {
                            Some(idx) if idx < binding.combos.len() => {
                                if !binding
                                    .combos
                                    .iter()
                                    .enumerate()
                                    .any(|(i, c)| i != idx && c.matches(&combo))
                                {
                                    binding.combos[idx] = combo;
                                }
                            }
                            _ => {
                                if !binding.combos.iter().any(|c| c.matches(&combo)) {
                                    binding.combos.push(combo);
                                }
                            }
                        }
                        profile.hotkeys.register(binding.clone());
                    }
                    *recording_hotkey = None;
                }
            }
        }
    }

    let lang = active_language(ui.ctx());
    // Recompute rows after any capture mutation.
    let rows = collect_hotkey_rows(profile, snapshot);

    // Top Filter bar: Filter by Name + Clear Filter + Filter by Hotkey capture toggle.
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(lang, "Filter:"));
        let search_resp = ui.add(
            egui::TextEdit::singleline(search_query)
                .desired_width(220.0)
                .hint_text(tr(lang, "Search action name or key...")),
        );
        if search_resp.gained_focus() {
            *recording_hotkey = None;
            *capturing_filter_hotkey = false;
        }
        if !search_query.is_empty() && ui.button(tr(lang, "Clear Filter")).clicked() {
            search_query.clear();
        }

        ui.separator();

        let filter_btn_text = if *capturing_filter_hotkey {
            tr(lang, "Press key... (Esc)")
        } else {
            tr(lang, "Filter by Hotkey")
        };
        let mut filter_btn = egui::Button::new(filter_btn_text);
        if *capturing_filter_hotkey {
            filter_btn = filter_btn.fill(PRIMARY);
        }
        if ui.add(filter_btn).clicked() {
            *capturing_filter_hotkey = !*capturing_filter_hotkey;
            *recording_hotkey = None;
        }

        if let Some(ref combo) = *hotkey_filter_combo {
            ui.label(
                RichText::new(if lang.is_zh() {
                    format!("按键：{combo}")
                } else {
                    format!("Key: {combo}")
                })
                .monospace()
                .strong()
                .color(YELLOW),
            );
            if ui
                .small_button("x")
                .on_hover_text(tr(lang, "Clear key filter"))
                .clicked()
            {
                *hotkey_filter_combo = None;
            }
        }
    });

    ui.label(
        RichText::new(tr(
            lang,
            "Click any hotkey slot to record a key chord (Esc cancels, Backspace clears slot).",
        ))
        .small()
        .color(TEXT_MUTED),
    );
    ui.add_space(6.0);

    let filtered: Vec<&HotkeyBinding> = rows
        .iter()
        .filter(|b| {
            hotkey_matches_query(&b.id, &b.label, &b.combos, search_query)
                || hotkey_matches_query(
                    &b.id,
                    &tr_hotkey_label(lang, &b.label),
                    &b.combos,
                    search_query,
                )
        })
        .filter(|b| match hotkey_filter_combo {
            Some(fc) => b.combos.iter().any(|c| c.matches(fc)),
            None => true,
        })
        .collect();

    if filtered.is_empty() {
        section_card(ui, "Hotkeys", |ui| {
            ui.label(
                RichText::new(tr(lang, "No hotkey bindings match the current filter."))
                    .color(TEXT_MUTED),
            );
        });
        return;
    }

    let groups = [
        (HotkeyGroup::General, "general", "General / Outputs"),
        (HotkeyGroup::Scenes, "scenes", "Scenes"),
        (HotkeyGroup::Sources, "sources", "Sources"),
        (HotkeyGroup::Transitions, "transitions", "Transitions"),
    ];

    let mut removals: Vec<(String, usize)> = Vec::new();
    let mut clears: Vec<String> = Vec::new();

    for (group_kind, group_key, group_title) in groups {
        let group_rows: Vec<&HotkeyBinding> = filtered
            .iter()
            .copied()
            .filter(|b| classify_hotkey_group(&b.action) == group_kind)
            .collect();

        if group_rows.is_empty() {
            continue;
        }

        section_card(ui, group_title, |ui| {
            egui::Grid::new(format!("settings_hotkeys_group_{group_key}"))
                .num_columns(3)
                .striped(true)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.strong(tr(lang, "Action"));
                    ui.strong(tr(lang, "Key Binding(s)"));
                    ui.strong(tr(lang, "Controls"));
                    ui.end_row();

                    for binding in group_rows {
                        // Column 1: Action label + conflict badge if any combo collides.
                        let mut conflict_targets: Vec<String> = Vec::new();
                        for combo in &binding.combos {
                            let hits = profile.hotkeys.find_conflicts(combo);
                            if hits.len() > 1 {
                                for h in hits {
                                    let disp_target = tr_hotkey_label(lang, &h.label);
                                    if h.id != binding.id && !conflict_targets.contains(&disp_target)
                                    {
                                        conflict_targets.push(disp_target);
                                    }
                                }
                            }
                        }

                        ui.horizontal(|ui| {
                            ui.label(tr_hotkey_label(lang, &binding.label));
                            if !conflict_targets.is_empty() {
                                let conflict_tip = if lang.is_zh() {
                                    format!("与以下项共享热键：{}", conflict_targets.join("、"))
                                } else {
                                    format!(
                                        "Shares a hotkey with: {}",
                                        conflict_targets.join(", ")
                                    )
                                };
                                ui.label(
                                    RichText::new(tr(lang, "[Conflict]"))
                                        .small()
                                        .strong()
                                        .color(YELLOW),
                                )
                                .on_hover_text(conflict_tip);
                            }
                        });

                        // Column 2: Interactive OBSHotkeyEdit recorder slots.
                        ui.vertical(|ui| {
                            if binding.combos.is_empty() {
                                let is_recording = matches!(
                                    recording_hotkey,
                                    Some((id, None)) if id == &binding.id
                                );
                                let slot_text = if is_recording {
                                    RichText::new(tr(lang, "Press keys...")).strong()
                                } else {
                                    RichText::new(tr(lang, "Unbound"))
                                        .monospace()
                                        .color(TEXT_MUTED)
                                };
                                let mut btn =
                                    egui::Button::new(slot_text).min_size(Vec2::new(160.0, 22.0));
                                if is_recording {
                                    btn = btn.fill(PRIMARY);
                                }
                                if ui.add(btn).clicked() {
                                    *capturing_filter_hotkey = false;
                                    *recording_hotkey = Some((binding.id.clone(), None));
                                }
                            } else {
                                for (idx, combo) in binding.combos.iter().enumerate() {
                                    let is_recording = matches!(
                                        recording_hotkey,
                                        Some((id, Some(slot))) if id == &binding.id && *slot == idx
                                    );
                                    let combo_conflict =
                                        profile.hotkeys.find_conflicts(combo).len() > 1;
                                    ui.horizontal(|ui| {
                                        let slot_text = if is_recording {
                                            RichText::new(tr(lang, "Press keys...")).strong()
                                        } else if combo_conflict {
                                            RichText::new(combo.to_string())
                                                .monospace()
                                                .color(YELLOW)
                                        } else {
                                            RichText::new(combo.to_string()).monospace()
                                        };
                                        let mut btn = egui::Button::new(slot_text)
                                            .min_size(Vec2::new(160.0, 22.0));
                                        if is_recording {
                                            btn = btn.fill(PRIMARY);
                                        }
                                        if ui.add(btn).clicked() {
                                            *capturing_filter_hotkey = false;
                                            *recording_hotkey =
                                                Some((binding.id.clone(), Some(idx)));
                                        }
                                        if ui
                                            .small_button("-")
                                            .on_hover_text(tr(lang, "Remove this binding"))
                                            .clicked()
                                        {
                                            removals.push((binding.id.clone(), idx));
                                        }
                                    });
                                }

                                // If user clicked '+' to append a new slot on an already-bound action.
                                if matches!(
                                    recording_hotkey,
                                    Some((id, None)) if id == &binding.id
                                ) {
                                    let btn = egui::Button::new(
                                        RichText::new(tr(lang, "Press keys...")).strong(),
                                    )
                                    .fill(PRIMARY)
                                    .min_size(Vec2::new(160.0, 22.0));
                                    if ui.add(btn).clicked() {
                                        *recording_hotkey = None;
                                    }
                                }
                            }
                        });

                        // Column 3: '+' Add Binding and Clear buttons.
                        ui.horizontal(|ui| {
                            if ui
                                .small_button("+")
                                .on_hover_text(tr(lang, "Add additional key binding"))
                                .clicked()
                            {
                                *capturing_filter_hotkey = false;
                                *recording_hotkey = Some((binding.id.clone(), None));
                            }
                            if ui
                                .add_enabled(
                                    !binding.combos.is_empty(),
                                    egui::Button::new(tr(lang, "Clear")),
                                )
                                .clicked()
                            {
                                clears.push(binding.id.clone());
                            }
                        });
                        ui.end_row();
                    }
                });
        });
        ui.add_space(8.0);
    }

    for (id, idx) in removals.into_iter().rev() {
        if let Some(mut updated) = profile.hotkeys.get(&id).cloned() {
            if idx < updated.combos.len() {
                updated.combos.remove(idx);
                profile.hotkeys.register(updated);
            }
        }
    }
    for id in clears {
        profile.hotkeys.clear_combos(&id);
    }
}

/// Renders a single labeled sRGB color picker row with hex readout, marking `preset` as `Custom` on edit.
fn render_accessibility_color_row(
    ui: &mut egui::Ui,
    label: &str,
    rgb: &mut [u8; 3],
    preset: &mut AccessibilityPreset,
) {
    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    ui.label(tr(lang, label));
    ui.horizontal(|ui| {
        if ui.color_edit_button_srgb(rgb).changed() {
            *preset = AccessibilityPreset::Custom;
        }
        ui.label(
            RichText::new(format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]))
                .monospace()
                .small()
                .color(pal.text_muted),
        );
    });
    ui.end_row();
}

/// Tab 8: Full 9-color editable OBS Accessibility settings page.
fn render_accessibility_tab(ui: &mut egui::Ui, acc: &mut AccessibilityConfig) {
    let lang = active_language(ui.ctx());
    section_card(ui, "Colors", |ui| {
        if ui
            .checkbox(&mut acc.override_colors, tr(lang, "Use different colors"))
            .changed()
            && !acc.override_colors
        {
            acc.preset = AccessibilityPreset::Default;
        }
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label(tr(lang, "Color Preset:"));
            let presets = [
                (AccessibilityPreset::Default, "Default"),
                (AccessibilityPreset::ColorBlind, "Color Blind"),
                (AccessibilityPreset::Custom, "Custom"),
            ];
            let cur_lbl = presets
                .iter()
                .find(|(p, _)| *p == acc.preset)
                .map_or("Default", |(_, l)| *l);
            let mut chosen = acc.preset;
            egui::ComboBox::from_id_salt("settings_accessibility_preset")
                .selected_text(tr(lang, cur_lbl))
                .width(180.0)
                .show_ui(ui, |ui| {
                    for (preset, label) in presets {
                        ui.selectable_value(&mut chosen, preset, tr(lang, label));
                    }
                });
            if chosen != acc.preset {
                apply_accessibility_preset(acc, chosen);
                acc.override_colors = chosen != AccessibilityPreset::Default;
            }

            if ui.button(tr(lang, "Reset to Default")).clicked() {
                apply_accessibility_preset(acc, AccessibilityPreset::Default);
                acc.override_colors = false;
            }
        });
    });

    ui.add_space(8.0);

    ui.add_enabled_ui(acc.override_colors, |ui| {
        section_card(ui, "Source Borders", |ui| {
            egui::Grid::new("settings_acc_borders_grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    render_accessibility_color_row(
                        ui,
                        "Select:",
                        &mut acc.select_red,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Crop:",
                        &mut acc.select_green,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Hover:",
                        &mut acc.select_blue,
                        &mut acc.preset,
                    );
                });
        });

        ui.add_space(8.0);

        section_card(ui, "Audio Mixer (Inactive)", |ui| {
            egui::Grid::new("settings_acc_mixer_inactive_grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    render_accessibility_color_row(
                        ui,
                        "Volume Meter Nominal:",
                        &mut acc.mixer_green,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Volume Meter Warning:",
                        &mut acc.mixer_yellow,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Volume Meter Peak:",
                        &mut acc.mixer_red,
                        &mut acc.preset,
                    );
                });
        });

        ui.add_space(8.0);

        section_card(ui, "Audio Mixer (Active)", |ui| {
            egui::Grid::new("settings_acc_mixer_active_grid")
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    render_accessibility_color_row(
                        ui,
                        "Active Volume Meter Nominal:",
                        &mut acc.mixer_green_active,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Active Volume Meter Warning:",
                        &mut acc.mixer_yellow_active,
                        &mut acc.preset,
                    );
                    render_accessibility_color_row(
                        ui,
                        "Active Volume Meter Peak:",
                        &mut acc.mixer_red_active,
                        &mut acc.preset,
                    );
                });
        });
    });
}

/// Tab 9: Advanced settings (General, Video, Recording, Stream Delay, Reconnect, Network, Sources, Hotkeys, WebSocket v5).
fn render_advanced_tab(
    ui: &mut egui::Ui,
    global: &mut GlobalConfig,
    profile: &mut ProfileConfig,
    show_ws_password: &mut bool,
    ws_status_message: &mut Option<String>,
    runtime: &mut StudioRuntime,
) {
    let lang = active_language(ui.ctx());
    section_card(ui, "General", |ui| {
        egui::Grid::new("settings_adv_general_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Process Priority:"));
                let priorities = [
                    (ProcessPriority::High, "High"),
                    (ProcessPriority::AboveNormal, "Above Normal"),
                    (ProcessPriority::Normal, "Normal"),
                    (ProcessPriority::BelowNormal, "Below Normal"),
                    (ProcessPriority::Idle, "Idle"),
                ];
                let prio_lbl = priorities
                    .iter()
                    .find(|(p, _)| *p == global.process_priority)
                    .map_or("Normal", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_process_priority")
                    .selected_text(tr(lang, prio_lbl))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (prio, label) in priorities {
                            ui.selectable_value(&mut global.process_priority, prio, tr(lang, label));
                        }
                    });
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut global.confirm_on_exit,
            tr(lang, "Confirm when exiting while outputs are active"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Video", |ui| {
        egui::Grid::new("settings_adv_color_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Renderer:"));
                egui::ComboBox::from_id_salt("settings_adv_renderer")
                    .selected_text(tr(lang, &profile.video.renderer))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for &r in RENDERER_OPTIONS {
                            ui.selectable_value(
                                &mut profile.video.renderer,
                                r.to_owned(),
                                tr(lang, r),
                            );
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Color Format:"));
                let formats = [
                    (ColorFormat::Nv12, "NV12 (8-bit, 4:2:0, 2 planes)"),
                    (ColorFormat::I420, "I420 (8-bit, 4:2:0, 3 planes)"),
                    (ColorFormat::I444, "I444 (8-bit, 4:4:4, 3 planes)"),
                    (ColorFormat::Rgba, "RGBA (8-bit, packed)"),
                    (ColorFormat::Bgra, "BGRA (8-bit, packed)"),
                    (ColorFormat::P010, "P010 (10-bit, 4:2:0, 2 planes)"),
                    (ColorFormat::I010, "I010 (10-bit, 4:2:0, 3 planes)"),
                    (ColorFormat::P216, "P216 (16-bit, 4:2:2, 2 planes)"),
                    (ColorFormat::P416, "P416 (16-bit, 4:4:4, 2 planes)"),
                ];
                let fmt_label = formats
                    .iter()
                    .find(|(f, _)| *f == profile.video.color_format)
                    .map_or("NV12", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_color_format")
                    .selected_text(tr(lang, fmt_label))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (fmt, label) in formats {
                            ui.selectable_value(&mut profile.video.color_format, fmt, tr(lang, label));
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Color Space:"));
                let spaces = [
                    (ColorSpace::Srgb, "sRGB"),
                    (ColorSpace::Bt601, "Rec. 601"),
                    (ColorSpace::Bt709, "Rec. 709"),
                    (ColorSpace::Bt709Extended, "Rec. 709 (Extended)"),
                    (ColorSpace::ScRgb, "scRGB (Linear)"),
                    (ColorSpace::Bt2100Pq, "Rec. 2100 (PQ)"),
                    (ColorSpace::Bt2100Hlg, "Rec. 2100 (HLG)"),
                ];
                let space_label = spaces
                    .iter()
                    .find(|(s, _)| *s == profile.video.color_space)
                    .map_or("Rec. 709", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_color_space")
                    .selected_text(tr(lang, space_label))
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (sp, label) in spaces {
                            ui.selectable_value(&mut profile.video.color_space, sp, tr(lang, label));
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Color Range:"));
                egui::ComboBox::from_id_salt("settings_adv_color_range")
                    .selected_text(match profile.video.color_range {
                        ColorRange::Partial => tr(lang, "Limited (Partial)"),
                        ColorRange::Full => tr(lang, "Full"),
                    })
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut profile.video.color_range,
                            ColorRange::Partial,
                            tr(lang, "Limited (Partial)"),
                        );
                        ui.selectable_value(
                            &mut profile.video.color_range,
                            ColorRange::Full,
                            tr(lang, "Full"),
                        );
                    });
                ui.end_row();

                ui.label(tr(lang, "SDR White Level:"));
                ui.add(
                    egui::DragValue::new(&mut profile.video.sdr_white_level)
                        .speed(5.0)
                        .range(80.0..=1000.0)
                        .fixed_decimals(0)
                        .suffix(" nits"),
                );
                ui.end_row();

                ui.label(tr(lang, "HDR Nominal Peak Level:"));
                ui.add(
                    egui::DragValue::new(&mut profile.video.hdr_nominal_peak_level)
                        .speed(25.0)
                        .range(80.0..=10_000.0)
                        .fixed_decimals(0)
                        .suffix(" nits"),
                );
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "Recording", |ui| {
        egui::Grid::new("settings_adv_recording_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Filename Formatting:"));
                ui.add(
                    egui::TextEdit::singleline(&mut profile.advanced_output.filename_formatting)
                        .desired_width(260.0)
                        .hint_text("%CCYY-%MM-%DD %hh-%mm-%ss"),
                );
                ui.end_row();

                ui.label(tr(lang, "Replay Buffer Filename Prefix:"));
                ui.add(
                    egui::TextEdit::singleline(&mut profile.advanced_output.replay_buffer_prefix)
                        .desired_width(220.0),
                );
                ui.end_row();

                ui.label(tr(lang, "Replay Buffer Filename Suffix:"));
                ui.add(
                    egui::TextEdit::singleline(&mut profile.advanced_output.replay_buffer_suffix)
                        .desired_width(220.0),
                );
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut profile.advanced_output.overwrite_if_exists,
            tr(lang, "Overwrite if file exists"),
        );
        ui.checkbox(
            &mut profile.advanced_output.auto_remux_mp4,
            tr(lang, "Automatically remux to mp4"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Stream Delay", |ui| {
        let est_mb = estimate_stream_delay_mb(profile);
        ui.checkbox(&mut profile.network.stream_delay_enabled, tr(lang, "Enable"));
        ui.add_enabled_ui(profile.network.stream_delay_enabled, |ui| {
            egui::Grid::new("settings_adv_delay_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Duration:"));
                    ui.add(
                        egui::DragValue::new(&mut profile.network.stream_delay_secs)
                            .speed(1)
                            .range(0..=1800)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Estimated Memory Usage:"));
                    ui.label(
                        RichText::new(format!("{est_mb:.1} MB"))
                            .monospace()
                            .color(TEXT_MUTED),
                    );
                    ui.end_row();
                });
            ui.checkbox(
                &mut profile.network.stream_delay_preserve,
                tr(
                    lang,
                    "Preserve cutoff point (increase delay) when reconnecting",
                ),
            );
        });
    });

    ui.add_space(8.0);

    section_card(ui, "Automatically Reconnect", |ui| {
        ui.checkbox(&mut profile.network.auto_reconnect, tr(lang, "Enable"));
        ui.add_enabled_ui(profile.network.auto_reconnect, |ui| {
            egui::Grid::new("settings_adv_reconnect_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "Retry Delay:"));
                    ui.add(
                        egui::DragValue::new(&mut profile.network.reconnect_retry_delay_secs)
                            .speed(1)
                            .range(1..=60)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Maximum Retries:"));
                    ui.add(
                        egui::DragValue::new(&mut profile.network.reconnect_max_retries)
                            .speed(1)
                            .range(1..=100),
                    );
                    ui.end_row();
                });
        });
    });

    ui.add_space(8.0);

    section_card(ui, "Network", |ui| {
        egui::Grid::new("settings_adv_network_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Bind to IP:"));
                ui.horizontal(|ui| {
                    let is_default = profile.network.bind_ip == "default";
                    let combo_lbl = if is_default {
                        tr(lang, "Default")
                    } else {
                        profile.network.bind_ip.as_str()
                    };
                    egui::ComboBox::from_id_salt("settings_adv_bind_ip")
                        .selected_text(combo_lbl)
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut profile.network.bind_ip,
                                "default".to_owned(),
                                tr(lang, "Default"),
                            );
                            ui.selectable_value(
                                &mut profile.network.bind_ip,
                                "0.0.0.0".to_owned(),
                                tr(lang, "0.0.0.0 (Any IPv4)"),
                            );
                            ui.selectable_value(
                                &mut profile.network.bind_ip,
                                "127.0.0.1".to_owned(),
                                tr(lang, "127.0.0.1 (Loopback)"),
                            );
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.network.bind_ip)
                            .desired_width(140.0)
                            .hint_text(tr(lang, "default or IP")),
                    );
                });
                ui.end_row();

                ui.label(tr(lang, "IP Family:"));
                let ip_families = [
                    (IpFamily::Both, "IPv4 and IPv6"),
                    (IpFamily::Ipv4Only, "IPv4 only"),
                    (IpFamily::Ipv6Only, "IPv6 only"),
                ];
                let ip_lbl = ip_families
                    .iter()
                    .find(|(f, _)| *f == profile.network.ip_family)
                    .map_or("IPv4 and IPv6", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_ip_family")
                    .selected_text(tr(lang, ip_lbl))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (fam, label) in ip_families {
                            ui.selectable_value(
                                &mut profile.network.ip_family,
                                fam,
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.checkbox(
            &mut profile.network.dynamic_bitrate,
            tr(lang, "Dynamically change bitrate to manage congestion"),
        );
        ui.checkbox(
            &mut profile.network.new_socket_loop_enabled,
            tr(lang, "Enable network optimizations"),
        );
        ui.checkbox(
            &mut profile.network.low_latency_mode,
            tr(lang, "Enable TCP pacing"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Sources", |ui| {
        ui.checkbox(
            &mut global.browser_hw_accel,
            tr(lang, "Enable Browser Source Hardware Acceleration"),
        );
    });

    ui.add_space(8.0);

    section_card(ui, "Hotkeys", |ui| {
        egui::Grid::new("settings_adv_hotkeys_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Hotkey Focus Behavior:"));
                let focus_opts = [
                    (HotkeyFocusType::NeverDisable, "Never disable hotkeys"),
                    (
                        HotkeyFocusType::DisableInFocus,
                        "Disable hotkeys when main window is in focus",
                    ),
                    (
                        HotkeyFocusType::DisableOutOfFocus,
                        "Disable hotkeys when main window is not in focus",
                    ),
                ];
                let focus_lbl = focus_opts
                    .iter()
                    .find(|(f, _)| *f == global.hotkey_focus_type)
                    .map_or("Never disable hotkeys", |(_, l)| *l);
                egui::ComboBox::from_id_salt("settings_adv_hotkey_focus")
                    .selected_text(tr(lang, focus_lbl))
                    .width(300.0)
                    .show_ui(ui, |ui| {
                        for (ft, label) in focus_opts {
                            ui.selectable_value(
                                &mut global.hotkey_focus_type,
                                ft,
                                tr(lang, label),
                            );
                        }
                    });
                ui.end_row();
            });
    });

    ui.add_space(8.0);

    section_card(ui, "OBS WebSocket v5 Server", |ui| {
        let running = runtime.websocket_running;
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut profile.websocket.enabled,
                tr(lang, "Enable WebSocket server"),
            );
            ui.add_space(12.0);
            let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
            if running {
                let addr_str = runtime
                    .websocket_addr
                    .as_deref()
                    .unwrap_or(tr(lang, "listening"));
                ui.painter().circle_filled(dot_rect.center(), 4.0, GREEN);
                ui.label(
                    RichText::new(if lang.is_zh() {
                        format!("运行中（{addr_str}）")
                    } else {
                        format!("Running ({addr_str})")
                    })
                    .strong()
                    .color(GREEN),
                );
            } else {
                ui.painter().circle_stroke(
                    dot_rect.center(),
                    4.0,
                    egui::Stroke::new(1.5, TEXT_MUTED),
                );
                ui.label(
                    RichText::new(tr(lang, "Stopped"))
                        .strong()
                        .color(TEXT_MUTED),
                );
            }
        });

        egui::Grid::new("settings_adv_ws_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Bind Address:"));
                ui.add(
                    egui::TextEdit::singleline(&mut profile.websocket.bind_address)
                        .desired_width(220.0),
                );
                ui.end_row();

                ui.label(tr(lang, "Server Port:"));
                ui.add(
                    egui::DragValue::new(&mut profile.websocket.port)
                        .speed(1)
                        .range(1024..=65535),
                );
                ui.end_row();

                ui.label(tr(lang, "Authentication:"));
                ui.checkbox(
                    &mut profile.websocket.auth_enabled,
                    tr(lang, "Enable SHA-256 Challenge Authentication"),
                );
                ui.end_row();

                ui.label(tr(lang, "Server Password:"));
                ui.add_enabled_ui(profile.websocket.auth_enabled, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut profile.websocket.password)
                                .password(!*show_ws_password)
                                .desired_width(200.0),
                        );
                        let lbl = if *show_ws_password {
                            tr(lang, "Hide")
                        } else {
                            tr(lang, "Show")
                        };
                        if ui.button(lbl).clicked() {
                            *show_ws_password = !*show_ws_password;
                        }
                    });
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if running {
                if ui.button(tr(lang, "Stop Server")).clicked() {
                    match runtime.toggle_websocket_server() {
                        Ok(_) => {
                            profile.websocket.enabled = false;
                            *ws_status_message =
                                Some(tr(lang, "WebSocket server stopped.").to_owned());
                        }
                        Err(err) => {
                            *ws_status_message = Some(if lang.is_zh() {
                                format!("停止服务器出错：{err}")
                            } else {
                                format!("Error stopping server: {err}")
                            });
                        }
                    }
                }
            } else {
                let start_btn =
                    egui::Button::new(RichText::new(tr(lang, "Start Server")).strong())
                        .fill(PRIMARY);
                if ui.add(start_btn).clicked() {
                    // Sync draft websocket config into engine before starting live server.
                    {
                        let mut engine = runtime.engine.write();
                        engine.profile.websocket = profile.websocket.clone();
                        engine.profile.websocket.enabled = true;
                    }
                    match runtime.toggle_websocket_server() {
                        Ok(true) => {
                            profile.websocket.enabled = true;
                            let addr = runtime
                                .websocket_addr
                                .clone()
                                .unwrap_or_else(|| {
                                    format!(
                                        "{}:{}",
                                        profile.websocket.bind_address, profile.websocket.port
                                    )
                                });
                            *ws_status_message = Some(if lang.is_zh() {
                                format!("正在监听 ws://{addr}")
                            } else {
                                format!("Listening on ws://{addr}")
                            });
                        }
                        Ok(false) => {
                            profile.websocket.enabled = false;
                            *ws_status_message =
                                Some(tr(lang, "WebSocket server stopped.").to_owned());
                        }
                        Err(err) => {
                            *ws_status_message = Some(if lang.is_zh() {
                                format!("启动失败：{err}")
                            } else {
                                format!("Failed to start: {err}")
                            });
                        }
                    }
                }
            }

            if let Some(msg) = ws_status_message {
                ui.label(RichText::new(msg.as_str()).small().color(TEXT_MUTED));
            }
        });
    });
}

/// Helper rendering a clean framed settings card with a bold title header.
fn section_card(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    let lang = active_language(ui.ctx());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width((ui.available_width() - 2.0).max(0.0));
        ui.label(RichText::new(tr(lang, title)).strong());
        ui.add_space(4.0);
        body(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_and_fps_labels_handle_presets_and_custom_values() {
        assert_eq!(resolution_label(1920, 1080), "1920x1080 (1080p)");
        assert_eq!(resolution_label(3840, 2160), "3840x2160 (4K UHD)");
        assert_eq!(resolution_label(1600, 900), "Custom (1600x900)");

        assert_eq!(fps_label(60, 1), "60 FPS");
        assert_eq!(fps_label(60_000, 1001), "59.94 FPS");
        assert_eq!(fps_label(30_000, 1001), "29.97 FPS");
        assert_eq!(fps_label(48, 1), "48.00 FPS");
        assert_eq!(fps_label(60, 0), "Invalid FPS");

        assert_eq!(common_fps_label(24_000, 1001), "24 NTSC");
        assert_eq!(common_fps_label(25, 1), "25 PAL");
        assert_eq!(common_fps_label(50, 1), "50 PAL");
        assert_eq!(common_fps_label(48, 1), "48");
        assert_eq!(common_fps_label(240, 1), "240");
    }

    #[test]
    fn aspect_ratio_label_computes_reduced_ratios_and_handles_zero() {
        assert_eq!(aspect_ratio_label(1920, 1080), "16:9");
        assert_eq!(aspect_ratio_label(2560, 1440), "16:9");
        assert_eq!(aspect_ratio_label(3840, 2160), "16:9");
        assert_eq!(aspect_ratio_label(1080, 1920), "9:16");
        assert_eq!(aspect_ratio_label(640, 480), "4:3");
        assert_eq!(aspect_ratio_label(1080, 1080), "1:1");
        assert_eq!(aspect_ratio_label(2560, 1080), "64:27");
        assert_eq!(aspect_ratio_label(0, 1080), "N/A");
        assert_eq!(aspect_ratio_label(1920, 0), "N/A");
    }

    #[test]
    fn recording_format_and_track_bit_helpers_work() {
        assert_eq!(RECORDING_FORMATS.len(), 9);
        assert_eq!(ADVANCED_RECORDING_FORMATS.len(), 10);
        assert_eq!(recording_format_label("hybrid_mp4"), "Hybrid MP4 (.mp4)");
        assert_eq!(recording_format_label("flv"), "Flash Video (.flv)");
        assert_eq!(recording_format_label("hls"), "HLS (.m3u8)");
        assert_eq!(recording_format_label("mpegts"), "MPEG-TS (.ts)");
        assert_eq!(recording_format_label("unknown"), "Hybrid MP4 (.mp4)");

        let mut mask = 0u8;
        for i in 0..6 {
            mask = set_track_bit(mask, i, true);
        }
        assert_eq!(mask, 0b0011_1111);
        mask = set_track_bit(mask, 2, false);
        assert_eq!(mask, 0b0011_1011);
        assert_eq!(set_track_bit(mask, 7, true), 0b0011_1011);
    }

    #[test]
    fn accessibility_preset_switching_updates_all_nine_colors_and_preserves_override_flag() {
        let mut cfg = AccessibilityConfig::default();
        cfg.override_colors = true;

        apply_accessibility_preset(&mut cfg, AccessibilityPreset::ColorBlind);
        let cb = AccessibilityConfig::color_blind_preset();
        assert!(cfg.override_colors);
        assert_eq!(cfg.preset, AccessibilityPreset::ColorBlind);
        assert_eq!(cfg.select_red, cb.select_red);
        assert_eq!(cfg.select_green, cb.select_green);
        assert_eq!(cfg.select_blue, cb.select_blue);
        assert_eq!(cfg.mixer_green, cb.mixer_green);
        assert_eq!(cfg.mixer_yellow, cb.mixer_yellow);
        assert_eq!(cfg.mixer_red, cb.mixer_red);
        assert_eq!(cfg.mixer_green_active, cb.mixer_green_active);
        assert_eq!(cfg.mixer_yellow_active, cb.mixer_yellow_active);
        assert_eq!(cfg.mixer_red_active, cb.mixer_red_active);

        // Switching to Custom preserves current RGB values.
        cfg.select_red = [10, 20, 30];
        apply_accessibility_preset(&mut cfg, AccessibilityPreset::Custom);
        assert_eq!(cfg.preset, AccessibilityPreset::Custom);
        assert_eq!(cfg.select_red, [10, 20, 30]);

        // Switching back to Default restores all 9 defaults while keeping override_colors=true.
        apply_accessibility_preset(&mut cfg, AccessibilityPreset::Default);
        let def = AccessibilityConfig::default();
        assert!(cfg.override_colors);
        assert_eq!(cfg.preset, AccessibilityPreset::Default);
        assert_eq!(cfg.select_red, def.select_red);
        assert_eq!(cfg.mixer_red_active, def.mixer_red_active);
    }

    #[test]
    fn advanced_output_tab_switching_covers_all_four_subtabs() {
        assert_eq!(AdvancedOutputTab::default(), AdvancedOutputTab::Streaming);
        assert_eq!(AdvancedOutputTab::ALL.len(), 4);
        let labels: Vec<&str> = AdvancedOutputTab::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(labels, vec!["Streaming", "Recording", "Audio", "Replay Buffer"]);

        let mut profile = ProfileConfig::default();
        profile.output_mode = OutputMode::Advanced;
        let ctx = egui::Context::default();

        for &tab in &AdvancedOutputTab::ALL {
            let mut active = tab;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                render_output_tab(ui, &mut profile, &mut active);
            });
            out.textures_delta.clear();
            assert_eq!(active, tab);
        }
    }

    #[test]
    fn stream_delay_memory_estimate_scales_with_bitrate_and_duration() {
        let mut profile = ProfileConfig::default();
        profile.output_mode = OutputMode::Simple;
        profile.simple_output.video_bitrate_kbps = 6_000;
        profile.simple_output.audio_bitrate_kbps = 160;
        profile.network.stream_delay_secs = 20;

        let expected = (6160.0 * 20.0) / (8.0 * 1024.0);
        assert!((estimate_stream_delay_mb(&profile) - expected).abs() < 1e-6);

        profile.output_mode = OutputMode::Advanced;
        profile.advanced_output.bitrate_kbps = 8_000;
        profile.advanced_output.stream_track = 2;
        profile.advanced_output.track_bitrates[1] = 320;
        profile.network.stream_delay_secs = 30;
        let expected_adv = (8320.0 * 30.0) / (8.0 * 1024.0);
        assert!((estimate_stream_delay_mb(&profile) - expected_adv).abs() < 1e-6);
    }

    #[test]
    fn hotkey_search_matches_id_label_and_combo_case_insensitively() {
        let combos = vec![KeyCombination::new(
            "F9",
            KeyModifiers {
                ctrl: true,
                shift: true,
                ..KeyModifiers::NONE
            },
        )];
        assert!(hotkey_matches_query("stream.start", "Start Streaming", &combos, ""));
        assert!(hotkey_matches_query(
            "stream.start",
            "Start Streaming",
            &combos,
            "streaming"
        ));
        assert!(hotkey_matches_query(
            "stream.start",
            "Start Streaming",
            &combos,
            "ctrl+shift+f9"
        ));
        assert!(!hotkey_matches_query(
            "stream.start",
            "Start Streaming",
            &combos,
            "replay"
        ));
    }

    #[test]
    fn settings_window_panel_layout_has_zero_runaway_growth() {
        let ctx = egui::Context::default();
        let mut sizes: Vec<Vec2> = Vec::new();
        let mut global = GlobalConfig::default();

        for _ in 0..8 {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            ));
            let mut out = ctx.run_ui(raw, |root_ui| {
                let win_resp = egui::Window::new("Settings")
                    .id(egui::Id::unique("test_settings_stability_window"))
                    .resizable(true)
                    .constrain(true)
                    .collapsible(false)
                    .default_size(Vec2::new(880.0, 620.0))
                    .min_size(Vec2::new(680.0, 460.0))
                    .show(root_ui.ctx(), |ui| {
                        let footer_h = crate::dialogs::dialog_footer_height(ui);
                        egui::Panel::bottom("test_settings_footer")
                            .exact_size(footer_h)
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                            .show(ui, |ui| {
                                let _ = render_settings_footer_buttons(ui, false);
                            });
                        egui::Panel::left("test_settings_sidebar")
                            .exact_size(145.0)
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 4)))
                            .show(ui, |ui| {
                                for &tab in &SettingsTab::ALL {
                                    let _ = ui.add_sized(
                                        Vec2::new(ui.available_width(), 28.0),
                                        egui::Button::selectable(
                                            tab == SettingsTab::General,
                                            tab.label(),
                                        ),
                                    );
                                }
                            });
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(8)))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("test_settings_scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        render_general_tab(ui, &mut global);
                                    });
                            });
                    });
                if let Some(ir) = win_resp {
                    sizes.push(ir.response.rect.size());
                }
            });
            out.textures_delta.clear();
        }

        assert_eq!(sizes.len(), 8);
        let settled = sizes[2];
        for &sz in &sizes[3..] {
            assert!(
                (sz.x - settled.x).abs() < 0.5 && (sz.y - settled.y).abs() < 0.5,
                "Settings window drifted from {settled:?} to {sz:?}: all={sizes:?}"
            );
        }
    }

    #[test]
    fn settings_apply_dirty_tracking_transitions() {
        let mut state = SettingsDialogState::default();
        let global = GlobalConfig::default();
        let profile = ProfileConfig::default();
        state.load_from(global.clone(), profile.clone());
        assert!(!state.has_unsaved_changes());

        // Editing global settings marks dirty; reverting clears dirty.
        state.global.hide_obs_from_capture = !state.global.hide_obs_from_capture;
        assert!(state.has_unsaved_changes());
        state.global.hide_obs_from_capture = global.hide_obs_from_capture;
        assert!(!state.has_unsaved_changes());

        // Editing profile settings marks dirty; mark_saved clears dirty.
        state.profile.video.fps_num = 120;
        assert!(state.has_unsaved_changes());
        state.mark_saved();
        assert!(!state.has_unsaved_changes());
    }

    #[test]
    fn settings_footer_order_is_ok_cancel_apply_and_apply_disabled_when_clean() {
        let ctx = egui::Context::default();
        for has_changes in [false, true] {
            let mut rects = None;
            let mut apply_enabled = None;
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(600.0, 100.0),
            ));
            let mut out = ctx.run_ui(raw, |ui| {
                let (_, ok_resp, cancel_resp, apply_resp) =
                    render_settings_footer_buttons(ui, has_changes);
                rects = Some((ok_resp.rect, cancel_resp.rect, apply_resp.rect));
                apply_enabled = Some(apply_resp.enabled());
            });
            out.textures_delta.clear();

            let (ok_rect, cancel_rect, apply_rect) = rects.expect("footer buttons rendered");
            assert!(
                ok_rect.right() <= cancel_rect.left(),
                "expected OK to the left of Cancel: ok={ok_rect:?}, cancel={cancel_rect:?}"
            );
            assert!(
                cancel_rect.right() <= apply_rect.left(),
                "expected Cancel to the left of Apply: cancel={cancel_rect:?}, apply={apply_rect:?}"
            );
            assert_eq!(apply_enabled, Some(has_changes));
        }
    }

    #[test]
    fn rendering_settings_tabs_without_input_leaves_draft_clean() {
        let ctx = egui::Context::default();
        let mut state = SettingsDialogState::default();
        state.load_from(GlobalConfig::default(), ProfileConfig::default());
        let mut hotkey_filter = String::new();

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            render_general_tab(ui, &mut state.global);
            render_appearance_tab(ui, &mut state.global);
            render_stream_tab(
                ui,
                &mut state.profile,
                &mut state.show_stream_key,
                &mut state.show_auth_password,
            );
            render_output_tab(ui, &mut state.profile, &mut state.adv_output_tab);
            render_video_tab(ui, &mut state.profile);
            render_hotkeys_tab(
                ui,
                &mut state.profile,
                &state.hotkey_snapshot,
                &mut hotkey_filter,
                &mut state.recording_hotkey,
                &mut state.capturing_filter_hotkey,
                &mut state.hotkey_filter_combo,
            );
            render_accessibility_tab(ui, &mut state.global.accessibility);
        });
        out.textures_delta.clear();

        assert!(
            !state.has_unsaved_changes(),
            "rendering settings tabs without user input unexpectedly mutated draft state"
        );
    }
}
