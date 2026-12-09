//! Dynamic Source Properties dialog driven by [`robs_core::PropertySchema`].
//!
//! Automatically renders widgets for every [`PropertyKind`] variant (`Bool`, `Int`,
//! `Float`, `Text`, `Path`, `List`, `Color`, `ColorAlpha`, `Font`, `Button`,
//! `EditableList`, `FrameRate`, and `Group`), builds complete OBS Studio 32.0.2
//! 1:1 native property schemas for every source type (including live capture-target
//! pickers populated via [`StudioRuntime::list_capture_targets`] while preserving
//! offline/migrated selections), and live-applies edits to
//! [`robs_core::SourceRecord::settings`] and [`StudioRuntime::sync_source_settings`].

use egui::{Color32, RichText, Vec2};
use robs_capture::{CaptureKind, CaptureTarget};
use robs_core::{
    EditableListStyle, FontDesc, GroupStyle, ListOption, ListStyle, NumberStyle, PathStyle,
    Property, PropertyKind, PropertySchema, Settings, SourceId, TextStyle,
};
use robs_sources::SourceRegistry;
use serde_json::{Value, json};

use crate::i18n::{active_language, tr, tr_target_label};
use crate::icons::{Icon, icon_for_source_type, inline_icon_button, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{HOVER_BLUE, PRIMARY, RED, TEXT, TEXT_MUTED, YELLOW};

/// Color byte-packing order used by a source's `u32` color settings.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ColorByteOrder {
    /// OBS standard `0xAABBGGRR` packing (used by `color_source` and GPU filters).
    Abgr,
    /// `0xRRGGBBAA` packing (used by `text_source`).
    Rgba,
}

/// Determines the packed `u32` color byte order for a given `source_type_id`.
#[must_use]
pub fn color_byte_order_for_source(source_type_id: &str) -> ColorByteOrder {
    if source_type_id == "text_source" {
        ColorByteOrder::Rgba
    } else {
        ColorByteOrder::Abgr
    }
}

/// Unpacks a packed `u32` color into straight `[r, g, b, a]` bytes according to `order`.
#[must_use]
pub const fn unpack_color(packed: u32, order: ColorByteOrder) -> [u8; 4] {
    match order {
        ColorByteOrder::Abgr => [
            (packed & 0xFF) as u8,
            ((packed >> 8) & 0xFF) as u8,
            ((packed >> 16) & 0xFF) as u8,
            ((packed >> 24) & 0xFF) as u8,
        ],
        ColorByteOrder::Rgba => [
            ((packed >> 24) & 0xFF) as u8,
            ((packed >> 16) & 0xFF) as u8,
            ((packed >> 8) & 0xFF) as u8,
            (packed & 0xFF) as u8,
        ],
    }
}

/// Packs straight `[r, g, b, a]` bytes into a `u32` according to `order`.
#[must_use]
pub const fn pack_color(rgba: [u8; 4], order: ColorByteOrder) -> u32 {
    match order {
        ColorByteOrder::Abgr => {
            (rgba[0] as u32)
                | ((rgba[1] as u32) << 8)
                | ((rgba[2] as u32) << 16)
                | ((rgba[3] as u32) << 24)
        }
        ColorByteOrder::Rgba => {
            ((rgba[0] as u32) << 24)
                | ((rgba[1] as u32) << 16)
                | ((rgba[2] as u32) << 8)
                | (rgba[3] as u32)
        }
    }
}

/// Extracts lowercase file extensions from an OBS-style filter string such as
/// `"Image Files (*.png *.jpg *.gif);;All Files (*.*)"`.
#[must_use]
pub fn parse_filter_extensions(filter: &str) -> Vec<String> {
    let mut exts = Vec::new();
    for part in filter.split(";;") {
        let Some(open) = part.find('(') else {
            continue;
        };
        let Some(close) = part[open..].find(')') else {
            continue;
        };
        let inside = &part[open + 1..open + close];
        for token in inside.split_whitespace() {
            if let Some(ext) = token.strip_prefix("*.") {
                if ext != "*" && !ext.is_empty() {
                    let clean = ext.to_ascii_lowercase();
                    if !exts.contains(&clean) {
                        exts.push(clean);
                    }
                }
            }
        }
    }
    exts
}

/// Returns the canonical built-in [`SourceRegistry`] type ID for a ROBS or legacy OBS source ID.
#[must_use]
fn canonical_builtin_type_id(type_id: &str) -> Option<&'static str> {
    match type_id {
        "color_source" | "color_source_v3" => Some("color_source"),
        "image_source" => Some("image_source"),
        "slideshow" | "slideshow_v2" => Some("slideshow"),
        "text_source" | "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3"
        | "text_ft2_source" | "text_ft2_source_v2" | "text_pango_source" => Some("text_source"),
        "test_pattern" => Some("test_pattern"),
        "media_source" | "ffmpeg_source" => Some("media_source"),
        _ => None,
    }
}

/// Returns the trimmed non-empty string stored under `key`, if any.
#[must_use]
fn non_empty_setting(settings: &Settings, key: &str) -> Option<String> {
    let val = settings.get_str(key);
    if val.is_empty() {
        None
    } else {
        Some(val.to_owned())
    }
}

/// Compares two JSON values with integer-widening tolerance (`i64`/`u64`).
#[must_use]
fn json_values_equal(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    matches!((a.as_i64(), b.as_i64()), (Some(x), Some(y)) if x == y)
}

/// Standard OBS Studio 32.0.2 window-match priority dropdown options (`0`, `1`, `2`).
#[must_use]
fn window_match_priority_options() -> Vec<ListOption> {
    vec![
        ListOption::new("Window title must match", json!(0)),
        ListOption::new(
            "Match title, otherwise find window of same type",
            json!(1),
        ),
        ListOption::new(
            "Match title, otherwise find window of same executable",
            json!(2),
        ),
    ]
}

/// Builds a dropdown option list from live `targets`, preserving an existing `saved_value`
/// even when the target is not currently running/connected.
#[must_use]
fn build_target_options(
    targets: &[CaptureTarget],
    saved_value: Option<&str>,
    saved_label: impl FnOnce(&str) -> String,
    empty_fallback: Option<(&str, &str)>,
) -> Vec<ListOption> {
    let mut options: Vec<ListOption> = targets
        .iter()
        .map(|t| ListOption::new(t.display_name.clone(), json!(t.id.as_str())))
        .collect();

    if let Some(saved) = saved_value
        && !saved.is_empty()
        && !options
            .iter()
            .any(|opt| opt.value.as_str() == Some(saved))
    {
        options.insert(0, ListOption::new(saved_label(saved), json!(saved)));
    }

    if options.is_empty()
        && let Some((label, val)) = empty_fallback
    {
        options.push(ListOption::new(label, json!(val)));
    }

    options
}

/// Builds a dynamic [`PropertySchema`] for capture sources using live enumerated targets.
///
/// For schemas that preserve existing offline/migrated selections from [`Settings`], prefer
/// [`build_capture_schema_with_settings`] or [`schema_for_source_type`].
#[must_use]
pub fn build_capture_schema(type_id: &str, targets: &[CaptureTarget]) -> Option<PropertySchema> {
    build_capture_schema_with_settings(type_id, targets, &Settings::new())
}

/// Builds a complete OBS Studio 32.0.2 [`PropertySchema`] for capture sources using live
/// enumerated `targets` while preserving any saved/migrated target selection in `settings`.
#[must_use]
pub fn build_capture_schema_with_settings(
    type_id: &str,
    targets: &[CaptureTarget],
    settings: &Settings,
) -> Option<PropertySchema> {
    match type_id {
        "game_capture" => {
            let saved_window = non_empty_setting(settings, "window")
                .or_else(|| non_empty_setting(settings, "target_id"));
            let capture_modes = vec![
                ListOption::new(
                    "Capture any fullscreen application",
                    json!("any_fullscreen"),
                ),
                ListOption::new("Capture specific window", json!("window")),
                ListOption::new("Capture foreground window with hotkey", json!("hotkey")),
            ];
            let window_options = build_target_options(
                targets,
                saved_window.as_deref(),
                |saved| format!("[Saved] {saved}"),
                Some(("(No capturable windows)", "")),
            );
            let hook_rates = vec![
                ListOption::new("Slow", json!(0)),
                ListOption::new("Normal", json!(1)),
                ListOption::new("Fast", json!(2)),
                ListOption::new("Fastest", json!(3)),
            ];
            Some(
                PropertySchema::builder()
                    .list("capture_mode", "Mode", ListStyle::Dropdown, capture_modes)
                    .list("window", "Window", ListStyle::Dropdown, window_options)
                    .list(
                        "priority",
                        "Window Match Priority",
                        ListStyle::Dropdown,
                        window_match_priority_options(),
                    )
                    .bool("sli_compatibility", "SLI/Crossfire Capture Mode (Slow)")
                    .bool("capture_cursor", "Capture Cursor")
                    .bool("allow_transparency", "Allow Transparency")
                    .bool("limit_framerate", "Limit capture framerate")
                    .bool("anti_cheat_hook", "Use anti-cheat compatibility hook")
                    .bool(
                        "capture_overlays",
                        "Capture third-party overlays (such as steam)",
                    )
                    .list("hook_rate", "Hook Rate", ListStyle::Dropdown, hook_rates)
                    .bool("force_sdr", "Force SDR")
                    .bool("capture_audio", "Capture Audio (BETA)")
                    .build(),
            )
        }
        "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
            let saved_window = non_empty_setting(settings, "window")
                .or_else(|| non_empty_setting(settings, "target_id"));
            let window_options = build_target_options(
                targets,
                saved_window.as_deref(),
                |saved| format!("[Saved] {saved}"),
                Some(("(No capturable windows)", "")),
            );
            let methods = vec![
                ListOption::new("Automatic", json!(0)),
                ListOption::new("BitBlt (Windows 7 and up)", json!(1)),
                ListOption::new("Windows 10 (1903 and up)", json!(2)),
            ];
            Some(
                PropertySchema::builder()
                    .list("window", "Window", ListStyle::Dropdown, window_options)
                    .list("method", "Capture Method", ListStyle::Dropdown, methods)
                    .list(
                        "priority",
                        "Window Match Priority",
                        ListStyle::Dropdown,
                        window_match_priority_options(),
                    )
                    .bool("cursor", "Capture Cursor")
                    .bool("client_area", "Client Area")
                    .bool("force_sdr", "Force SDR")
                    .build(),
            )
        }
        "display_capture"
        | "monitor_capture"
        | "xshm_input"
        | "screen_capture"
        | "pipewire-desktop-capture-source" => {
            let saved_monitor = non_empty_setting(settings, "monitor_id")
                .or_else(|| non_empty_setting(settings, "target_id"));
            let methods = vec![
                ListOption::new("Automatic", json!(0)),
                ListOption::new("DXGI Desktop Duplication", json!(1)),
                ListOption::new("Windows 10 (1903 and up)", json!(2)),
            ];
            let monitor_options = build_target_options(
                targets,
                saved_monitor.as_deref(),
                |saved| format!("[Saved] {saved}"),
                Some(("Primary Display", "display:0")),
            );
            Some(
                PropertySchema::builder()
                    .list("method", "Capture Method", ListStyle::Dropdown, methods)
                    .list("monitor_id", "Display", ListStyle::Dropdown, monitor_options)
                    .bool("cursor", "Capture Cursor")
                    .bool("force_sdr", "Force SDR")
                    .build(),
            )
        }
        "process_audio_capture" | "wasapi_process_output_capture" => {
            let saved_window = non_empty_setting(settings, "window")
                .or_else(|| non_empty_setting(settings, "target_id"));
            let window_options = build_target_options(
                targets,
                saved_window.as_deref(),
                |saved| format!("[Saved] {saved}"),
                Some(("(No active audio processes)", "")),
            );
            Some(
                PropertySchema::builder()
                    .list("window", "Window", ListStyle::Dropdown, window_options)
                    .list(
                        "priority",
                        "Window Match Priority",
                        ListStyle::Dropdown,
                        window_match_priority_options(),
                    )
                    .build(),
            )
        }
        "audio_input_capture"
        | "audio_output_capture"
        | "wasapi_input_capture"
        | "wasapi_output_capture"
        | "pulse_input_capture"
        | "pulse_output_capture"
        | "coreaudio_input_capture"
        | "coreaudio_output_capture"
        | "alsa_input_capture" => {
            let mut options = vec![ListOption::new("Default", json!("default"))];
            for t in targets {
                options.push(ListOption::new(
                    t.display_name.clone(),
                    json!(t.id.as_str()),
                ));
            }
            if let Some(saved) = non_empty_setting(settings, "device_id")
                && saved != "default"
                && !options
                    .iter()
                    .any(|opt| opt.value.as_str() == Some(saved.as_str()))
            {
                options.push(ListOption::new(
                    format!("[Saved Device] {saved}"),
                    json!(saved),
                ));
            }
            Some(
                PropertySchema::builder()
                    .list("device_id", "Device", ListStyle::Dropdown, options)
                    .bool("use_device_timing", "Use Device Timestamps")
                    .build(),
            )
        }
        "camera_capture"
        | "dshow_input"
        | "v4l2_input"
        | "av_capture_input"
        | "av_capture_input_v2"
        | "video_capture" => {
            let saved_device = non_empty_setting(settings, "video_device_id")
                .or_else(|| non_empty_setting(settings, "target_id"));
            let device_options = build_target_options(
                targets,
                saved_device.as_deref(),
                |saved| format!("[Saved] {saved}"),
                Some(("Default Camera", "camera:0")),
            );
            let res_types = vec![
                ListOption::new("Device Default", json!(0)),
                ListOption::new("Custom", json!(1)),
            ];
            let mut resolutions = vec![
                ListOption::new("1920x1080", json!("1920x1080")),
                ListOption::new("1280x720", json!("1280x720")),
                ListOption::new("640x480", json!("640x480")),
            ];
            if let Some(saved_res) = non_empty_setting(settings, "resolution")
                && !resolutions
                    .iter()
                    .any(|opt| opt.value.as_str() == Some(saved_res.as_str()))
            {
                resolutions.insert(0, ListOption::new(saved_res.clone(), json!(saved_res)));
            }
            let frame_intervals = vec![
                ListOption::new("Match Output FPS", json!(0)),
                ListOption::new("60", json!(166_666)),
                ListOption::new("30", json!(333_333)),
            ];
            let video_formats = vec![
                ListOption::new("Any", json!(0)),
                ListOption::new("MJPEG", json!(1)),
                ListOption::new("NV12", json!(2)),
                ListOption::new("YUY2", json!(3)),
                ListOption::new("XRGB", json!(4)),
            ];
            let color_spaces = vec![
                ListOption::new("Default", json!("default")),
                ListOption::new("Rec. 709", json!("709")),
                ListOption::new("Rec. 601", json!("601")),
            ];
            let color_ranges = vec![
                ListOption::new("Default", json!("default")),
                ListOption::new("Partial", json!("partial")),
                ListOption::new("Full", json!("full")),
            ];
            let buffering_opts = vec![
                ListOption::new("Auto-Detect", json!(0)),
                ListOption::new("Enable", json!(1)),
                ListOption::new("Disable", json!(2)),
            ];
            let audio_output_modes = vec![
                ListOption::new("Capture audio only", json!(0)),
                ListOption::new("Output desktop audio (DirectSound)", json!(1)),
                ListOption::new("Output desktop audio (WaveOut)", json!(2)),
            ];
            Some(
                PropertySchema::builder()
                    .list(
                        "video_device_id",
                        "Device",
                        ListStyle::Dropdown,
                        device_options,
                    )
                    .list(
                        "res_type",
                        "Resolution/FPS Type",
                        ListStyle::Dropdown,
                        res_types,
                    )
                    .list(
                        "resolution",
                        "Resolution",
                        ListStyle::Dropdown,
                        resolutions,
                    )
                    .list("frame_interval", "FPS", ListStyle::Dropdown, frame_intervals)
                    .list(
                        "video_format",
                        "Video Format",
                        ListStyle::Dropdown,
                        video_formats,
                    )
                    .list(
                        "color_space",
                        "Color Space",
                        ListStyle::Dropdown,
                        color_spaces,
                    )
                    .list(
                        "color_range",
                        "Color Range",
                        ListStyle::Dropdown,
                        color_ranges,
                    )
                    .list("buffering", "Buffering", ListStyle::Dropdown, buffering_opts)
                    .bool("flip_vertically", "Flip Vertically")
                    .list(
                        "audio_output_mode",
                        "Audio Output Mode",
                        ListStyle::Dropdown,
                        audio_output_modes,
                    )
                    .build(),
            )
        }
        _ => None,
    }
}

/// Builds the complete OBS Studio 32.0.2 [`PropertySchema`] for `browser_source`.
#[must_use]
fn build_browser_source_schema() -> PropertySchema {
    let control_levels = vec![
        ListOption::new("No access to OBS", json!(0)),
        ListOption::new("Read access to OBS status information", json!(1)),
        ListOption::new("Read access to user information", json!(2)),
        ListOption::new("Basic access to OBS", json!(3)),
        ListOption::new("Advanced access to OBS", json!(4)),
        ListOption::new("Full access to OBS", json!(5)),
    ];
    PropertySchema::builder()
        .bool("is_local_file", "Local file")
        .path(
            "local_file",
            "Local file",
            PathStyle::FileOpen,
            "HTML Files (*.html *.htm);;All Files (*.*)",
            "",
        )
        .text("url", "URL", TextStyle::Default)
        .int("width", "Width", 1, 8192, 1)
        .suffix("px")
        .int("height", "Height", 1, 8192, 1)
        .suffix("px")
        .bool("fps_custom", "Use custom frame rate")
        .int("fps", "FPS", 1, 240, 1)
        .bool("reroute_audio", "Control audio via OBS")
        .text("css", "Custom CSS", TextStyle::Multiline)
        .monospace(true)
        .bool("shutdown", "Shutdown source when not visible")
        .bool(
            "restart_when_active",
            "Refresh browser when scene becomes active",
        )
        .list(
            "webpage_control_level",
            "Page permissions",
            ListStyle::Dropdown,
            control_levels,
        )
        .build()
}

/// Supplements the built-in `media_source` schema with all OBS Studio 32.0.2 FFmpeg source fields.
#[must_use]
fn supplement_media_source_schema(mut base: PropertySchema) -> PropertySchema {
    if base.find("is_local_file").is_none() {
        base.properties.insert(
            0,
            Property::new("is_local_file", "Local File", PropertyKind::Bool),
        );
    }

    let color_ranges = vec![
        ListOption::new("Auto", json!(0)),
        ListOption::new("Limited", json!(1)),
        ListOption::new("Full", json!(2)),
    ];

    let extras = PropertySchema::builder()
        .text("input", "Input", TextStyle::Default)
        .text("input_format", "Input Format", TextStyle::Default)
        .int("buffering_mb", "Network Buffering", 0, 16, 1)
        .suffix("MB")
        .int("reconnect_delay_sec", "Reconnect Delay", 1, 60, 1)
        .suffix("s")
        .bool("hw_decode", "Use hardware decoding when available")
        .bool("clear_on_media_end", "Show nothing when playback ends")
        .bool("linear_alpha", "Apply alpha in linear space")
        .list("color_range", "YUV Color Range", ListStyle::Dropdown, color_ranges)
        .build();

    for prop in extras.properties {
        if base.find(&prop.name).is_none() {
            base.properties.push(prop);
        }
    }

    base
}

/// Returns OBS Studio 32.0.2 default [`Settings`] for any built-in, capture, or browser source.
#[must_use]
pub fn default_settings_for_source_type(type_id: &str) -> Option<Settings> {
    if let Some(canonical) = canonical_builtin_type_id(type_id) {
        let mut defaults = SourceRegistry::default_settings_for(canonical)?;
        if canonical == "media_source" {
            defaults.set_default_bool("is_local_file", true);
            defaults.set_default_str("input", "");
            defaults.set_default_str("input_format", "");
            defaults.set_default_i64("buffering_mb", 2);
            defaults.set_default_i64("reconnect_delay_sec", 10);
            defaults.set_default_bool("hw_decode", false);
            defaults.set_default_bool("clear_on_media_end", true);
            defaults.set_default_bool("linear_alpha", false);
            defaults.set_default_i64("color_range", 0);
        }
        return Some(defaults);
    }

    let mut s = Settings::new();
    match type_id {
        "game_capture" => {
            s.set_default_str("capture_mode", "any_fullscreen");
            s.set_default_str("window", "");
            s.set_default_i64("priority", 2);
            s.set_default_bool("sli_compatibility", false);
            s.set_default_bool("capture_cursor", true);
            s.set_default_bool("allow_transparency", false);
            s.set_default_bool("limit_framerate", false);
            s.set_default_bool("anti_cheat_hook", true);
            s.set_default_bool("capture_overlays", false);
            s.set_default_i64("hook_rate", 1);
            s.set_default_bool("force_sdr", false);
            s.set_default_bool("capture_audio", false);
            Some(s)
        }
        "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
            s.set_default_str("window", "");
            s.set_default_i64("method", 0);
            s.set_default_i64("priority", 0);
            s.set_default_bool("cursor", true);
            s.set_default_bool("client_area", false);
            s.set_default_bool("force_sdr", false);
            Some(s)
        }
        "display_capture"
        | "monitor_capture"
        | "xshm_input"
        | "screen_capture"
        | "pipewire-desktop-capture-source" => {
            s.set_default_i64("method", 0);
            s.set_default_str("monitor_id", "display:0");
            s.set_default_bool("cursor", true);
            s.set_default_bool("force_sdr", false);
            Some(s)
        }
        "process_audio_capture" | "wasapi_process_output_capture" => {
            s.set_default_str("window", "");
            s.set_default_i64("priority", 2);
            Some(s)
        }
        "audio_input_capture"
        | "audio_output_capture"
        | "wasapi_input_capture"
        | "wasapi_output_capture"
        | "pulse_input_capture"
        | "pulse_output_capture"
        | "coreaudio_input_capture"
        | "coreaudio_output_capture"
        | "alsa_input_capture" => {
            s.set_default_str("device_id", "default");
            s.set_default_bool("use_device_timing", false);
            Some(s)
        }
        "camera_capture"
        | "dshow_input"
        | "v4l2_input"
        | "av_capture_input"
        | "av_capture_input_v2"
        | "video_capture" => {
            s.set_default_str("video_device_id", "camera:0");
            s.set_default_i64("res_type", 0);
            s.set_default_str("resolution", "1920x1080");
            s.set_default_i64("frame_interval", 0);
            s.set_default_i64("video_format", 0);
            s.set_default_str("color_space", "default");
            s.set_default_str("color_range", "default");
            s.set_default_i64("buffering", 0);
            s.set_default_bool("flip_vertically", false);
            s.set_default_i64("audio_output_mode", 0);
            Some(s)
        }
        "browser_source" => {
            s.set_default_bool("is_local_file", false);
            s.set_default_str("local_file", "");
            s.set_default_str("url", "https://obsproject.com/browser-source");
            s.set_default_i64("width", 800);
            s.set_default_i64("height", 600);
            s.set_default_bool("fps_custom", false);
            s.set_default_i64("fps", 30);
            s.set_default_bool("reroute_audio", false);
            s.set_default_str(
                "css",
                "body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }",
            );
            s.set_default_bool("shutdown", false);
            s.set_default_bool("restart_when_active", false);
            s.set_default_i64("webpage_control_level", 1);
            Some(s)
        }
        _ => None,
    }
}

/// Resolves the complete OBS Studio 32.0.2 [`PropertySchema`] for any source `type_id`.
///
/// Combines built-in [`SourceRegistry`] schemas (supplementing `media_source` with OBS native
/// FFmpeg fields), `browser_source`, all live capture source schemas (preserving saved
/// offline/migrated values from `settings`), and a dynamic JSON fallback for unknown plugins.
#[must_use]
pub fn schema_for_source_type(
    type_id: &str,
    targets: &[CaptureTarget],
    settings: &Settings,
) -> PropertySchema {
    if type_id == "browser_source" {
        return build_browser_source_schema();
    }

    if let Some(canonical) = canonical_builtin_type_id(type_id)
        && let Some(builtin) = SourceRegistry::schema_for(canonical)
    {
        return if canonical == "media_source" {
            supplement_media_source_schema(builtin)
        } else {
            builtin
        };
    }

    if let Some(capture) = build_capture_schema_with_settings(type_id, targets, settings) {
        return capture;
    }

    build_fallback_schema(type_id, settings)
}

/// Resolves the [`CaptureKind`] associated with a capture source `type_id`, if any.
#[must_use]
pub fn capture_kind_for_source(type_id: &str) -> Option<CaptureKind> {
    match type_id {
        "display_capture"
        | "monitor_capture"
        | "xshm_input"
        | "screen_capture"
        | "pipewire-desktop-capture-source" => {
            Some(CaptureKind::Display)
        }
        "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" | "game_capture" => {
            Some(CaptureKind::Window)
        }
        "camera_capture"
        | "dshow_input"
        | "v4l2_input"
        | "av_capture_input"
        | "av_capture_input_v2"
        | "video_capture" => Some(CaptureKind::Camera),
        "audio_input_capture"
        | "wasapi_input_capture"
        | "pulse_input_capture"
        | "coreaudio_input_capture"
        | "alsa_input_capture" => Some(CaptureKind::AudioInput),
        "audio_output_capture"
        | "wasapi_output_capture"
        | "pulse_output_capture"
        | "coreaudio_output_capture" => Some(CaptureKind::AudioOutput),
        "process_audio_capture" | "wasapi_process_output_capture" => {
            Some(CaptureKind::ProcessAudio)
        }
        _ => None,
    }
}

/// Populates OBS native capture keys from legacy ROBS keys (`target_id`, `capture_cursor`,
/// `cursor`) as effective defaults when the native key is unset or empty.
fn normalize_legacy_capture_settings(type_id: &str, settings: &mut Settings) {
    match type_id {
        "game_capture" => {
            if (!settings.has_user_value("window") || settings.get_str("window").is_empty())
                && let Some(legacy) = non_empty_setting(settings, "target_id")
            {
                settings.set_default_str("window", legacy);
            }
            if !settings.has_user_value("capture_cursor") && settings.has_user_value("cursor") {
                settings.set_default_bool("capture_cursor", settings.get_bool("cursor"));
            }
        }
        "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
            if (!settings.has_user_value("window") || settings.get_str("window").is_empty())
                && let Some(legacy) = non_empty_setting(settings, "target_id")
            {
                settings.set_default_str("window", legacy);
            }
            if !settings.has_user_value("cursor") && settings.has_user_value("capture_cursor") {
                settings.set_default_bool("cursor", settings.get_bool("capture_cursor"));
            }
        }
        "display_capture"
        | "monitor_capture"
        | "xshm_input"
        | "screen_capture"
        | "pipewire-desktop-capture-source" => {
            if (!settings.has_user_value("monitor_id")
                || settings.get_str("monitor_id").is_empty())
                && let Some(legacy) = non_empty_setting(settings, "target_id")
            {
                settings.set_default_str("monitor_id", legacy);
            }
            if !settings.has_user_value("cursor") && settings.has_user_value("capture_cursor") {
                settings.set_default_bool("cursor", settings.get_bool("capture_cursor"));
            }
        }
        "process_audio_capture" | "wasapi_process_output_capture" => {
            if (!settings.has_user_value("window") || settings.get_str("window").is_empty())
                && let Some(legacy) = non_empty_setting(settings, "target_id")
            {
                settings.set_default_str("window", legacy);
            }
        }
        "camera_capture"
        | "dshow_input"
        | "v4l2_input"
        | "av_capture_input"
        | "av_capture_input_v2"
        | "video_capture" => {
            if (!settings.has_user_value("video_device_id")
                || settings.get_str("video_device_id").is_empty())
                && let Some(legacy) = non_empty_setting(settings, "target_id")
            {
                settings.set_default_str("video_device_id", legacy);
            }
        }
        _ => {}
    }
}

/// Mirrors edited OBS native capture keys back to legacy runtime keys so active capture sessions
/// update immediately alongside OBS-native persistence.
fn sync_compat_capture_settings(type_id: &str, settings: &mut Settings) {
    match type_id {
        "game_capture" => {
            if let Some(win) = non_empty_setting(settings, "window") {
                settings.set_str("target_id", win);
            }
            if settings.has_user_value("capture_cursor") {
                settings.set_bool("cursor", settings.get_bool("capture_cursor"));
            }
        }
        "window_capture" | "xcomposite_input" | "pipewire-window-capture-source" => {
            if let Some(win) = non_empty_setting(settings, "window") {
                settings.set_str("target_id", win);
            }
            if settings.has_user_value("cursor") {
                settings.set_bool("capture_cursor", settings.get_bool("cursor"));
            }
        }
        "display_capture"
        | "monitor_capture"
        | "xshm_input"
        | "screen_capture"
        | "pipewire-desktop-capture-source" => {
            if let Some(mon) = non_empty_setting(settings, "monitor_id") {
                settings.set_str("target_id", mon);
            }
            if settings.has_user_value("cursor") {
                settings.set_bool("capture_cursor", settings.get_bool("cursor"));
            }
        }
        _ => {}
    }
}

/// Builds a fallback [`PropertySchema`] for unknown/third-party plugin sources so their
/// existing JSON settings remain inspectable and editable.
#[must_use]
fn build_fallback_schema(type_id: &str, settings: &Settings) -> PropertySchema {
    let mut builder = PropertySchema::builder().text(
        "__plugin_info",
        format!("Third-party / plugin source (`{type_id}`)"),
        TextStyle::InfoNormal,
    );
    if let Value::Object(map) = settings.to_json_with_defaults() {
        for (key, val) in map {
            builder = match val {
                Value::Bool(_) => builder.bool(key.clone(), key),
                Value::Number(n) if n.is_i64() => {
                    builder.int(key.clone(), key, i64::MIN / 2, i64::MAX / 2, 1)
                }
                Value::Number(_) => builder.float(key.clone(), key, -1e6, 1e6, 0.1),
                Value::String(_) => builder.text(key.clone(), key, TextStyle::Default),
                _ => builder,
            };
        }
    }
    builder.build()
}

/// Renders the dynamic Source Properties dialog for `ui_state.properties_source`.
pub fn render_properties_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let Some(source_id) = ui_state.properties_source else {
        return;
    };

    let snapshot = {
        let engine = runtime.engine.read();
        engine
            .get_source(source_id)
            .map(|s| (s.name.clone(), s.type_id.clone(), s.settings.clone()))
    };

    let Some((source_name, type_id, mut settings)) = snapshot else {
        ui_state.properties_source = None;
        return;
    };

    // Merge OBS 32.0.2 defaults so unset keys display sensible initial values.
    if let Some(defaults) = default_settings_for_source_type(&type_id) {
        let mut merged = defaults;
        merged.merge_from(&settings);
        settings = merged;
    }
    normalize_legacy_capture_settings(&type_id, &mut settings);

    let targets = capture_kind_for_source(&type_id)
        .map(|kind| runtime.list_capture_targets(kind))
        .unwrap_or_default();
    let schema = schema_for_source_type(&type_id, &targets, &settings);

    let lang = active_language(ctx);
    let color_order = color_byte_order_for_source(&type_id);
    let mut open = true;
    let mut changed = false;
    let mut restore_defaults = false;
    let mut close_clicked = false;

    let win_title = if lang.is_zh() {
        format!("“{source_name}”的属性")
    } else {
        format!("Properties for '{source_name}'")
    };

    egui::Window::new(win_title)
        .id(egui::Id::unique(("robs_properties_window", source_id)))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(560.0, 520.0))
        .min_size(Vec2::new(420.0, 320.0))
        .show(ctx, |ui| {
            // Footer with Restore Defaults and Close.
            let footer_h = crate::dialogs::dialog_footer_height(ui);
            egui::Panel::bottom(("robs_props_footer", source_id))
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
                .show(ui, |ui| {
                    ui.separator();
                    ui.horizontal_centered(|ui| {
                        if ui.button(tr(lang, "Restore Defaults")).clicked() {
                            restore_defaults = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let ok = egui::Button::new(RichText::new(tr(lang, "OK")).strong())
                                .fill(PRIMARY);
                            if ui.add(ok).clicked() || ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            // Scrollable schema property list.
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                        paint_icon(
                            ui.painter(),
                            icon_rect,
                            icon_for_source_type(&type_id),
                            TEXT_MUTED,
                        );
                        ui.label(
                            RichText::new(if lang.is_zh() {
                                format!("类型：{type_id}")
                            } else {
                                format!("Type: {type_id}")
                            })
                            .small()
                            .color(TEXT_MUTED),
                        );
                    });
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .id_salt(("robs_props_scroll", source_id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for prop in &schema.properties {
                                if render_property(
                                    ctx,
                                    ui,
                                    source_id,
                                    prop,
                                    &mut settings,
                                    color_order,
                                ) {
                                    changed = true;
                                }
                                ui.add_space(4.0);
                            }
                        });
                });
        });

    if restore_defaults {
        let fresh = default_settings_for_source_type(&type_id).unwrap_or_default();
        {
            let mut engine = runtime.engine.write();
            if let Some(src) = engine.get_source_mut(source_id) {
                src.settings = fresh;
            }
        }
        runtime.sync_source_settings(source_id);
        runtime.save_all_async();
    } else if changed {
        sync_compat_capture_settings(&type_id, &mut settings);
        {
            let mut engine = runtime.engine.write();
            if let Some(src) = engine.get_source_mut(source_id) {
                src.settings = settings;
            }
        }
        runtime.sync_source_settings(source_id);
        runtime.save_all_async();
    }

    if !open || close_clicked {
        runtime.save_all_async();
        ui_state.properties_source = None;
    }
}

/// Recursively renders a single [`Property`] widget, returning `true` if `settings` changed.
fn render_property(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    source_id: SourceId,
    prop: &Property,
    settings: &mut Settings,
    color_order: ColorByteOrder,
) -> bool {
    if !prop.visible {
        return false;
    }

    let lang = active_language(ctx);
    let label_text: String = if prop.name == "__plugin_info" && lang.is_zh() {
        if let Some(rest) = prop.label.strip_prefix("Third-party / plugin source (") {
            format!("第三方 / 插件来源（{}", rest.trim_end_matches(')')) + "）"
        } else {
            tr(lang, &prop.label).to_owned()
        }
    } else {
        tr(lang, &prop.label).to_owned()
    };
    let colon_label = if lang.is_zh() {
        format!("{label_text}：")
    } else {
        format!("{label_text}:")
    };
    let mut changed = false;

    ui.add_enabled_ui(prop.enabled, |ui| {
        match &prop.kind {
            PropertyKind::Bool => {
                let mut val = settings.get_bool(&prop.name);
                let resp = ui.checkbox(&mut val, &label_text);
                if let Some(tip) = &prop.tooltip {
                    resp.on_hover_text(tr(lang, tip));
                }
                if val != settings.get_bool(&prop.name) {
                    settings.set_bool(&prop.name, val);
                    changed = true;
                }
            }

            PropertyKind::Int {
                min,
                max,
                step,
                style,
                suffix,
            } => {
                let mut val = settings.get_i64(&prop.name).clamp(*min, *max);
                let old = val;
                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    match style {
                        NumberStyle::Slider => {
                            let mut slider = egui::Slider::new(&mut val, *min..=*max)
                                .step_by((*step).max(1) as f64);
                            if let Some(suf) = suffix {
                                slider = slider.suffix(format!(" {suf}"));
                            }
                            ui.add(slider);
                        }
                        NumberStyle::Scroller => {
                            let mut dv = egui::DragValue::new(&mut val)
                                .speed((*step).max(1) as f64)
                                .range(*min..=*max);
                            if let Some(suf) = suffix {
                                dv = dv.suffix(format!(" {suf}"));
                            }
                            ui.add(dv);
                        }
                    }
                });
                if val != old {
                    settings.set_i64(&prop.name, val);
                    changed = true;
                }
            }

            PropertyKind::Float {
                min,
                max,
                step,
                style,
                suffix,
            } => {
                let mut val = settings.get_f64(&prop.name).clamp(*min, *max);
                let old = val;
                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    let spd = if *step > 0.0 && step.is_finite() {
                        *step
                    } else {
                        0.05
                    };
                    match style {
                        NumberStyle::Slider => {
                            let mut slider = egui::Slider::new(&mut val, *min..=*max);
                            if let Some(suf) = suffix {
                                slider = slider.suffix(format!(" {suf}"));
                            }
                            ui.add(slider);
                        }
                        NumberStyle::Scroller => {
                            let mut dv = egui::DragValue::new(&mut val)
                                .speed(spd)
                                .range(*min..=*max);
                            if let Some(suf) = suffix {
                                dv = dv.suffix(format!(" {suf}"));
                            }
                            ui.add(dv);
                        }
                    }
                });
                if (val - old).abs() > f64::EPSILON {
                    settings.set_f64(&prop.name, val);
                    changed = true;
                }
            }

            PropertyKind::Text { style, monospace } => match style {
                TextStyle::InfoNormal => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(RichText::new(&label_text).color(HOVER_BLUE));
                    });
                }
                TextStyle::InfoWarning => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(RichText::new(&label_text).color(YELLOW));
                    });
                }
                TextStyle::InfoError => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(RichText::new(&label_text).color(RED));
                    });
                }
                TextStyle::Multiline => {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    let mut val = settings.get_string(&prop.name);
                    let mut edit = egui::TextEdit::multiline(&mut val)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY);
                    if *monospace {
                        edit = edit.code_editor();
                    }
                    if ui.add(edit).changed() {
                        settings.set_str(&prop.name, val);
                        changed = true;
                    }
                }
                TextStyle::Default | TextStyle::Password => {
                    ui.horizontal(|ui| {
                        let lbl = ui.label(&colon_label);
                        if let Some(tip) = &prop.tooltip {
                            lbl.on_hover_text(tr(lang, tip));
                        }
                        let mut val = settings.get_string(&prop.name);
                        let mut edit = egui::TextEdit::singleline(&mut val)
                            .password(*style == TextStyle::Password)
                            .desired_width(280.0);
                        if *monospace {
                            edit = edit.code_editor();
                        }
                        if ui.add(edit).changed() {
                            settings.set_str(&prop.name, val);
                            changed = true;
                        }
                    });
                }
            },

            PropertyKind::Path {
                style,
                filter,
                default_path,
            } => {
                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    let mut val = settings.get_string(&prop.name);
                    if ui
                        .add(egui::TextEdit::singleline(&mut val).desired_width(260.0))
                        .changed()
                    {
                        settings.set_str(&prop.name, val.clone());
                        changed = true;
                    }
                    if ui.button(tr(lang, "Browse...")).clicked() {
                        let mut dialog = rfd::FileDialog::new();
                        if !default_path.is_empty() {
                            dialog = dialog.set_directory(default_path);
                        }
                        let exts = parse_filter_extensions(filter);
                        if !exts.is_empty() && *style != PathStyle::Directory {
                            let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
                            dialog = dialog.add_filter(tr(lang, "Supported Files"), &ext_refs);
                        }
                        let picked = match style {
                            PathStyle::FileOpen => dialog.pick_file(),
                            PathStyle::FileSave => dialog.save_file(),
                            PathStyle::Directory => dialog.pick_folder(),
                        };
                        if let Some(path) = picked {
                            settings.set_str(&prop.name, path.display().to_string());
                            changed = true;
                        }
                    }
                });
            }

            PropertyKind::List { style, options } => {
                let current_val = settings.get_value(&prop.name).cloned();
                let current_label = options
                    .iter()
                    .find(|opt| {
                        current_val
                            .as_ref()
                            .is_some_and(|v| json_values_equal(&opt.value, v))
                    })
                    .map(|opt| tr_target_label(lang, &opt.label))
                    .unwrap_or_else(|| {
                        current_val
                            .as_ref()
                            .and_then(|v| v.as_str().map(|s| tr_target_label(lang, s)))
                            .or_else(|| current_val.as_ref().map(ToString::to_string))
                            .unwrap_or_else(|| tr(lang, "(Select...)").to_owned())
                    });

                match style {
                    ListStyle::Dropdown => {
                        ui.horizontal(|ui| {
                            let lbl = ui.label(&colon_label);
                            if let Some(tip) = &prop.tooltip {
                                lbl.on_hover_text(tr(lang, tip));
                            }
                            egui::ComboBox::from_id_salt(("prop_list", source_id, &prop.name))
                                .selected_text(current_label)
                                .width(280.0)
                                .show_ui(ui, |ui| {
                                    for opt in options {
                                        let selected = current_val
                                            .as_ref()
                                            .is_some_and(|v| json_values_equal(&opt.value, v));
                                        let disp = tr_target_label(lang, &opt.label);
                                        let resp = ui.add_enabled(
                                            !opt.disabled,
                                            egui::Button::selectable(selected, disp),
                                        );
                                        if resp.clicked() {
                                            settings.set_value(&prop.name, opt.value.clone());
                                            changed = true;
                                        }
                                    }
                                });
                        });
                    }
                    ListStyle::Editable => {
                        ui.horizontal(|ui| {
                            let lbl = ui.label(&colon_label);
                            if let Some(tip) = &prop.tooltip {
                                lbl.on_hover_text(tr(lang, tip));
                            }
                            let mut txt = settings.get_string(&prop.name);
                            if ui
                                .add(egui::TextEdit::singleline(&mut txt).desired_width(180.0))
                                .changed()
                            {
                                settings.set_str(&prop.name, txt);
                                changed = true;
                            }
                            egui::ComboBox::from_id_salt(("prop_edit_list", source_id, &prop.name))
                                .selected_text(tr(lang, "Presets"))
                                .width(120.0)
                                .show_ui(ui, |ui| {
                                    for opt in options {
                                        let disp = tr_target_label(lang, &opt.label);
                                        if ui
                                            .add_enabled(
                                                !opt.disabled,
                                                egui::Button::selectable(false, disp),
                                            )
                                            .clicked()
                                        {
                                            settings.set_value(&prop.name, opt.value.clone());
                                            changed = true;
                                        }
                                    }
                                });
                        });
                    }
                    ListStyle::Radio => {
                        ui.label(&colon_label);
                        ui.horizontal_wrapped(|ui| {
                            for opt in options {
                                let selected = current_val
                                    .as_ref()
                                    .is_some_and(|v| json_values_equal(&opt.value, v));
                                let disp = tr_target_label(lang, &opt.label);
                                if ui
                                    .add_enabled(
                                        !opt.disabled,
                                        egui::RadioButton::new(selected, disp),
                                    )
                                    .clicked()
                                {
                                    settings.set_value(&prop.name, opt.value.clone());
                                    changed = true;
                                }
                            }
                        });
                    }
                }
            }

            PropertyKind::Color => {
                let raw = settings.get_color(&prop.name);
                let [r, g, b, a] = unpack_color(raw, color_order);
                let mut rgb = [r, g, b];
                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    if egui::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
                        let new_alpha = if a == 0 { 255 } else { a };
                        settings.set_color(
                            &prop.name,
                            pack_color([rgb[0], rgb[1], rgb[2], new_alpha], color_order),
                        );
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]))
                            .monospace()
                            .small()
                            .color(TEXT_MUTED),
                    );
                });
            }

            PropertyKind::ColorAlpha => {
                let raw = settings.get_color(&prop.name);
                let [r, g, b, a] = unpack_color(raw, color_order);
                let mut srgba = Color32::from_rgba_unmultiplied(r, g, b, a);
                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    if egui::color_picker::color_edit_button_srgba(
                        ui,
                        &mut srgba,
                        egui::color_picker::Alpha::OnlyBlend,
                    )
                    .changed()
                    {
                        let out = [srgba.r(), srgba.g(), srgba.b(), srgba.a()];
                        settings.set_color(&prop.name, pack_color(out, color_order));
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!(
                            "#{:02X}{:02X}{:02X}{:02X}",
                            srgba.r(),
                            srgba.g(),
                            srgba.b(),
                            srgba.a()
                        ))
                        .monospace()
                        .small()
                        .color(TEXT_MUTED),
                    );
                });
            }

            PropertyKind::Font => {
                let mut font: FontDesc = settings.get_font(&prop.name);
                let original = font.clone();
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(&label_text).strong());
                    ui.horizontal(|ui| {
                        ui.label(tr(lang, "Face:"));
                        ui.add(egui::TextEdit::singleline(&mut font.face).desired_width(160.0));
                        ui.label(tr(lang, "Size:"));
                        ui.add(
                            egui::DragValue::new(&mut font.size)
                                .speed(1)
                                .range(6..=512)
                                .suffix(" pt"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut font.bold, tr(lang, "Bold"));
                        ui.checkbox(&mut font.italic, tr(lang, "Italic"));
                        ui.checkbox(&mut font.underline, tr(lang, "Underline"));
                        ui.checkbox(&mut font.strikeout, tr(lang, "Strikeout"));
                    });
                });
                if font != original {
                    settings.set_font(&prop.name, &font);
                    changed = true;
                }
            }

            PropertyKind::Button { url } => {
                let resp = ui.button(&label_text);
                let clicked = resp.clicked();
                if let Some(tip) = &prop.tooltip {
                    resp.on_hover_text(tr(lang, tip));
                }
                if clicked {
                    if let Some(target_url) = url {
                        ctx.open_url(egui::OpenUrl::new_tab(target_url));
                    }
                }
            }

            PropertyKind::EditableList { style, filter } => {
                let mut entries: Vec<String> = settings
                    .get_value(&prop.name)
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.as_str().map(str::to_owned).or_else(|| {
                                    item.get("value").and_then(Value::as_str).map(str::to_owned)
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let draft_id = egui::Id::unique(("prop_editable_list_draft", source_id, &prop.name));
                let mut new_entry: String =
                    ctx.data_mut(|d| d.get_temp_mut_or_default::<String>(draft_id).clone());

                let mut list_changed = false;
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new(&label_text).strong());
                    let mut remove_idx = None;
                    let mut swap_pair = None;
                    let len = entries.len();

                    for (idx, item) in entries.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(item);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let btn_size = Vec2::new(20.0, 18.0);
                                    if inline_icon_button(
                                        ui,
                                        btn_size,
                                        Icon::Minus,
                                        RED,
                                        tr(lang, "Remove entry"),
                                    )
                                    .clicked()
                                    {
                                        remove_idx = Some(idx);
                                    }
                                    if idx + 1 < len
                                        && inline_icon_button(
                                            ui,
                                            btn_size,
                                            Icon::ArrowDown,
                                            TEXT,
                                            tr(lang, "Move entry down"),
                                        )
                                        .clicked()
                                    {
                                        swap_pair = Some((idx, idx + 1));
                                    }
                                    if idx > 0
                                        && inline_icon_button(
                                            ui,
                                            btn_size,
                                            Icon::ArrowUp,
                                            TEXT,
                                            tr(lang, "Move entry up"),
                                        )
                                        .clicked()
                                    {
                                        swap_pair = Some((idx, idx - 1));
                                    }
                                },
                            );
                        });
                    }

                    if let Some(i) = remove_idx {
                        entries.remove(i);
                        list_changed = true;
                    } else if let Some((a, b)) = swap_pair {
                        entries.swap(a, b);
                        list_changed = true;
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut new_entry)
                                .desired_width(220.0)
                                .hint_text(match style {
                                    EditableListStyle::Strings => tr(lang, "Add text entry..."),
                                    EditableListStyle::Files => tr(lang, "File path..."),
                                    EditableListStyle::FilesAndUrls => {
                                        tr(lang, "File path or URL...")
                                    }
                                }),
                        );
                        if ui.button(tr(lang, "Add")).clicked() && !new_entry.trim().is_empty() {
                            entries.push(new_entry.trim().to_owned());
                            new_entry.clear();
                            list_changed = true;
                        }
                        if matches!(
                            style,
                            EditableListStyle::Files | EditableListStyle::FilesAndUrls
                        ) && ui.button(tr(lang, "Browse File...")).clicked()
                        {
                            let mut dlg = rfd::FileDialog::new();
                            let exts = parse_filter_extensions(filter);
                            if !exts.is_empty() {
                                let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
                                dlg = dlg.add_filter(tr(lang, "Files"), &refs);
                            }
                            if let Some(path) = dlg.pick_file() {
                                entries.push(path.display().to_string());
                                list_changed = true;
                            }
                        }
                    });
                });

                ctx.data_mut(|d| d.insert_temp(draft_id, new_entry));
                if list_changed {
                    let json_arr: Vec<Value> = entries.into_iter().map(Value::String).collect();
                    settings.set_value(&prop.name, Value::Array(json_arr));
                    changed = true;
                }
            }

            PropertyKind::FrameRate { options } => {
                let current_val = settings.get_value(&prop.name);
                let cur_num = current_val
                    .and_then(|v| v.get("numerator").and_then(Value::as_u64))
                    .unwrap_or(60) as u32;
                let cur_den = current_val
                    .and_then(|v| v.get("denominator").and_then(Value::as_u64))
                    .unwrap_or(1) as u32;
                let selected_label = options
                    .iter()
                    .find(|(_, n, d)| *n == cur_num && *d == cur_den)
                    .map(|(l, _, _)| tr(lang, l).to_owned())
                    .unwrap_or_else(|| format!("{cur_num}/{cur_den} FPS"));

                ui.horizontal(|ui| {
                    let lbl = ui.label(&colon_label);
                    if let Some(tip) = &prop.tooltip {
                        lbl.on_hover_text(tr(lang, tip));
                    }
                    egui::ComboBox::from_id_salt(("prop_fps", source_id, &prop.name))
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            for (label, num, den) in options {
                                let selected = *num == cur_num && *den == cur_den;
                                if ui.selectable_label(selected, tr(lang, label)).clicked() {
                                    settings.set_value(
                                        &prop.name,
                                        json!({ "numerator": num, "denominator": den }),
                                    );
                                    changed = true;
                                }
                            }
                        });
                });
            }

            PropertyKind::Group { style, children } => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let enabled_inner = match style {
                        GroupStyle::Normal => {
                            ui.label(RichText::new(&label_text).strong());
                            true
                        }
                        GroupStyle::Checkable => {
                            let mut checked = settings.get_bool(&prop.name);
                            if ui
                                .checkbox(&mut checked, RichText::new(&label_text).strong())
                                .changed()
                            {
                                settings.set_bool(&prop.name, checked);
                                changed = true;
                            }
                            checked
                        }
                    };
                    ui.add_space(4.0);
                    ui.add_enabled_ui(enabled_inner, |ui| {
                        for child in children {
                            if render_property(ctx, ui, source_id, child, settings, color_order) {
                                changed = true;
                            }
                        }
                    });
                });
            }
        }
    });

    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use robs_capture::{CaptureTargetId, TargetMetadata};

    #[test]
    fn color_packing_roundtrip_abgr_and_rgba() {
        let sample = [0x12, 0x34, 0x56, 0xAB];

        let abgr = pack_color(sample, ColorByteOrder::Abgr);
        assert_eq!(abgr, 0xAB56_3412);
        assert_eq!(unpack_color(abgr, ColorByteOrder::Abgr), sample);

        let rgba = pack_color(sample, ColorByteOrder::Rgba);
        assert_eq!(rgba, 0x1234_56AB);
        assert_eq!(unpack_color(rgba, ColorByteOrder::Rgba), sample);

        assert_eq!(color_byte_order_for_source("text_source"), ColorByteOrder::Rgba);
        assert_eq!(color_byte_order_for_source("color_source"), ColorByteOrder::Abgr);
    }

    #[test]
    fn parse_filter_extensions_handles_obs_filters() {
        let exts = parse_filter_extensions(
            "Image Files (*.PNG *.jpg *.webp);;All Files (*.*)",
        );
        assert_eq!(exts, vec!["png", "jpg", "webp"]);
        assert!(parse_filter_extensions("All Files (*.*)").is_empty());
    }

    #[test]
    fn capture_schemas_populate_enumerated_targets() {
        let display = CaptureTarget {
            id: CaptureTargetId::new("disp:0"),
            display_name: "Monitor 1 (1920x1080)".to_owned(),
            kind: CaptureKind::Display,
            metadata: TargetMetadata::Display {
                width: 1920,
                height: 1080,
                x: 0,
                y: 0,
                is_primary: true,
                hdr_capable: false,
            },
        };
        let disp_schema =
            build_capture_schema("display_capture", &[display]).expect("display schema");
        assert!(disp_schema.find("method").is_some());
        assert!(disp_schema.find("monitor_id").is_some());
        assert!(disp_schema.find("cursor").is_some());
        assert!(disp_schema.find("force_sdr").is_some());

        let audio_schema =
            build_capture_schema("audio_input_capture", &[]).expect("audio input schema");
        let dev_prop = audio_schema.find("device_id").expect("device_id property");
        if let PropertyKind::List { options, .. } = &dev_prop.kind {
            assert_eq!(options[0].value, json!("default"));
        } else {
            panic!("device_id must be a List property");
        }

        assert_eq!(capture_kind_for_source("window_capture"), Some(CaptureKind::Window));
        assert_eq!(capture_kind_for_source("game_capture"), Some(CaptureKind::Window));
        assert_eq!(
            capture_kind_for_source("audio_output_capture"),
            Some(CaptureKind::AudioOutput)
        );
        assert_eq!(capture_kind_for_source("color_source"), None);
    }

    #[test]
    fn game_capture_schema_matches_obs_and_preserves_offline_window() {
        let live_win = CaptureTarget {
            id: CaptureTargetId::new("Notepad:Notepad:notepad.exe"),
            display_name: "[notepad.exe]: Notepad".to_owned(),
            kind: CaptureKind::Window,
            metadata: TargetMetadata::Window {
                title: "Notepad".to_owned(),
                class_name: "Notepad".to_owned(),
                executable: "notepad.exe".to_owned(),
                pid: 1234,
                is_minimized: false,
            },
        };
        let mut settings = Settings::new();
        settings.set_str("capture_mode", "window");
        settings.set_str("window", "Minecraft* 1.21.4:GLFW30:javaw.exe");

        let schema = schema_for_source_type("game_capture", &[live_win], &settings);
        assert!(
            schema.find("__plugin_info").is_none(),
            "game_capture must use a native OBS schema, not fallback"
        );

        for key in [
            "capture_mode",
            "window",
            "priority",
            "sli_compatibility",
            "capture_cursor",
            "allow_transparency",
            "limit_framerate",
            "anti_cheat_hook",
            "capture_overlays",
            "hook_rate",
            "force_sdr",
            "capture_audio",
        ] {
            assert!(schema.find(key).is_some(), "missing game_capture key `{key}`");
        }

        // Verify capture_mode options
        if let PropertyKind::List { options, .. } = &schema.find("capture_mode").unwrap().kind {
            let vals: Vec<&Value> = options.iter().map(|o| &o.value).collect();
            assert_eq!(
                vals,
                vec![&json!("any_fullscreen"), &json!("window"), &json!("hotkey")]
            );
        } else {
            panic!("capture_mode must be List");
        }

        // Verify offline migrated game window is preserved alongside live windows
        if let PropertyKind::List { options, .. } = &schema.find("window").unwrap().kind {
            assert!(
                options
                    .iter()
                    .any(|o| o.value == json!("Minecraft* 1.21.4:GLFW30:javaw.exe")),
                "saved offline game window must be preserved"
            );
            assert!(
                options
                    .iter()
                    .any(|o| o.value == json!("Notepad:Notepad:notepad.exe")),
                "live window target must also be listed"
            );
        } else {
            panic!("window must be List");
        }

        // Verify hook_rate options 0..=3
        if let PropertyKind::List { options, .. } = &schema.find("hook_rate").unwrap().kind {
            let vals: Vec<&Value> = options.iter().map(|o| &o.value).collect();
            assert_eq!(vals, vec![&json!(0), &json!(1), &json!(2), &json!(3)]);
        } else {
            panic!("hook_rate must be List");
        }

        // Verify defaults
        let defaults = default_settings_for_source_type("game_capture").expect("defaults");
        assert!(defaults.get_bool("capture_cursor"));
        assert!(defaults.get_bool("anti_cheat_hook"));
        assert_eq!(defaults.get_i64("hook_rate"), 1);
    }

    #[test]
    fn window_capture_schema_uses_obs_keys_and_supports_legacy_target_id() {
        let mut legacy = Settings::new();
        legacy.set_str("target_id", "OBS Studio:Qt672QWindowIcon:obs64.exe");
        legacy.set_bool("capture_cursor", false);

        let schema = schema_for_source_type("window_capture", &[], &legacy);
        for key in [
            "window",
            "method",
            "priority",
            "cursor",
            "client_area",
            "force_sdr",
        ] {
            assert!(schema.find(key).is_some(), "missing window_capture key `{key}`");
        }

        // Legacy target_id must be preserved in the `window` dropdown when `window` is empty
        if let PropertyKind::List { options, .. } = &schema.find("window").unwrap().kind {
            assert!(
                options
                    .iter()
                    .any(|o| o.value == json!("OBS Studio:Qt672QWindowIcon:obs64.exe"))
            );
        } else {
            panic!("window must be List");
        }

        // Method options 0/1/2
        if let PropertyKind::List { options, .. } = &schema.find("method").unwrap().kind {
            assert_eq!(options.len(), 3);
            assert_eq!(options[0].value, json!(0));
            assert_eq!(options[1].value, json!(1));
            assert_eq!(options[2].value, json!(2));
        } else {
            panic!("method must be List");
        }

        // Normalization maps legacy keys into OBS native defaults
        let mut merged = default_settings_for_source_type("window_capture").unwrap();
        merged.merge_from(&legacy);
        normalize_legacy_capture_settings("window_capture", &mut merged);
        assert_eq!(
            merged.get_str("window"),
            "OBS Studio:Qt672QWindowIcon:obs64.exe"
        );
        assert!(!merged.get_bool("cursor"));
    }

    #[test]
    fn display_capture_schema_uses_obs_keys_and_preserves_saved_monitor() {
        let mut settings = Settings::new();
        settings.set_str("monitor_id", r"\\?\DISPLAY#DELA07B#5&12345");

        let schema = schema_for_source_type("display_capture", &[], &settings);
        for key in ["method", "monitor_id", "cursor", "force_sdr"] {
            assert!(schema.find(key).is_some(), "missing display_capture key `{key}`");
        }

        if let PropertyKind::List { options, .. } = &schema.find("monitor_id").unwrap().kind {
            assert!(
                options
                    .iter()
                    .any(|o| o.value == json!(r"\\?\DISPLAY#DELA07B#5&12345")),
                "saved monitor_id must be preserved even when disconnected"
            );
        } else {
            panic!("monitor_id must be List");
        }

        if let PropertyKind::List { options, .. } = &schema.find("method").unwrap().kind {
            assert_eq!(options.len(), 3);
            assert_eq!(options[0].label, "Automatic");
            assert_eq!(options[1].label, "DXGI Desktop Duplication");
            assert_eq!(options[2].label, "Windows 10 (1903 and up)");
        } else {
            panic!("method must be List");
        }
    }

    #[test]
    fn process_audio_and_audio_device_schemas_preserve_saved_ids() {
        let mut proc_settings = Settings::new();
        proc_settings.set_str("window", "Discord:Chrome_WidgetWin_1:Discord.exe");

        let proc_schema = schema_for_source_type("process_audio_capture", &[], &proc_settings);
        assert!(proc_schema.find("window").is_some());
        assert!(proc_schema.find("priority").is_some());
        if let PropertyKind::List { options, .. } = &proc_schema.find("window").unwrap().kind {
            assert!(
                options
                    .iter()
                    .any(|o| o.value == json!("Discord:Chrome_WidgetWin_1:Discord.exe"))
            );
        } else {
            panic!("process_audio_capture window must be List");
        }

        let guid = "{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}";
        let mut audio_settings = Settings::new();
        audio_settings.set_str("device_id", guid);

        let audio_schema = schema_for_source_type("audio_output_capture", &[], &audio_settings);
        assert!(audio_schema.find("use_device_timing").is_some());
        if let PropertyKind::List { options, .. } = &audio_schema.find("device_id").unwrap().kind {
            assert_eq!(options[0].value, json!("default"));
            let saved_opt = options
                .iter()
                .find(|o| o.value == json!(guid))
                .expect("saved audio GUID must be preserved");
            assert_eq!(saved_opt.label, format!("[Saved Device] {guid}"));
        } else {
            panic!("device_id must be List");
        }
    }

    #[test]
    fn camera_capture_and_dshow_input_match_obs_schema() {
        let mut settings = Settings::new();
        settings.set_str("video_device_id", "HD Pro Webcam C920:\\\\?\\usb#vid_046d");
        settings.set_str("resolution", "2560x1440");

        for type_id in ["camera_capture", "dshow_input"] {
            let schema = schema_for_source_type(type_id, &[], &settings);
            for key in [
                "video_device_id",
                "res_type",
                "resolution",
                "frame_interval",
                "video_format",
                "color_space",
                "color_range",
                "buffering",
                "flip_vertically",
                "audio_output_mode",
            ] {
                assert!(schema.find(key).is_some(), "missing `{key}` on `{type_id}`");
            }

            if let PropertyKind::List { options, .. } =
                &schema.find("video_device_id").unwrap().kind
            {
                assert!(
                    options
                        .iter()
                        .any(|o| o.value == json!("HD Pro Webcam C920:\\\\?\\usb#vid_046d"))
                );
            } else {
                panic!("video_device_id must be List");
            }

            if let PropertyKind::List { options, .. } = &schema.find("resolution").unwrap().kind {
                assert!(options.iter().any(|o| o.value == json!("2560x1440")));
                assert!(options.iter().any(|o| o.value == json!("1920x1080")));
                assert!(options.iter().any(|o| o.value == json!("1280x720")));
                assert!(options.iter().any(|o| o.value == json!("640x480")));
            } else {
                panic!("resolution must be List");
            }
        }
    }

    #[test]
    fn browser_source_and_media_source_expose_complete_obs_schemas() {
        let browser = schema_for_source_type("browser_source", &[], &Settings::new());
        for key in [
            "is_local_file",
            "local_file",
            "url",
            "width",
            "height",
            "fps_custom",
            "fps",
            "reroute_audio",
            "css",
            "shutdown",
            "restart_when_active",
            "webpage_control_level",
        ] {
            assert!(browser.find(key).is_some(), "missing browser_source key `{key}`");
        }

        if let PropertyKind::Int { min, max, .. } = browser.find("width").unwrap().kind {
            assert_eq!((min, max), (1, 8192));
        } else {
            panic!("width must be Int");
        }
        if let PropertyKind::Int { min, max, .. } = browser.find("fps").unwrap().kind {
            assert_eq!((min, max), (1, 240));
        } else {
            panic!("fps must be Int");
        }
        if let PropertyKind::List { options, .. } =
            &browser.find("webpage_control_level").unwrap().kind
        {
            assert_eq!(options.len(), 6);
            assert_eq!(options[0].value, json!(0));
            assert_eq!(options[5].value, json!(5));
        } else {
            panic!("webpage_control_level must be List");
        }

        let browser_defaults =
            default_settings_for_source_type("browser_source").expect("browser defaults");
        assert_eq!(browser_defaults.get_i64("width"), 800);
        assert_eq!(browser_defaults.get_i64("height"), 600);
        assert_eq!(browser_defaults.get_i64("fps"), 30);

        let media = schema_for_source_type("media_source", &[], &Settings::new());
        for key in [
            // Existing built-in MediaSource properties
            "local_file",
            "looping",
            "speed_percent",
            "restart_on_activate",
            "close_when_inactive",
            // Supplemented OBS 32.0.2 FFmpeg source fields
            "is_local_file",
            "input",
            "input_format",
            "buffering_mb",
            "reconnect_delay_sec",
            "hw_decode",
            "clear_on_media_end",
            "linear_alpha",
            "color_range",
        ] {
            assert!(media.find(key).is_some(), "missing media_source key `{key}`");
        }
    }
}
