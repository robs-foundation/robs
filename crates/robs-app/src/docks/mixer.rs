//! OBS Studio 32.0.2 Yami Audio Mixer dock with sleek horizontal stacked audio strips
//! (and optional vertical console columns), 3-zone dB volume meters with Accessibility
//! color overrides, custom thin OBS logarithmic fader sliders, quick Audio Monitoring
//! toggles, empty-area context menu, and an optional flat bottom toolbar.
//!
//! Each audio-capable source in [`robs_core::engine::StudioEngine`] is rendered
//! directly on the dock surface (no heavy card frames) with:
//! - Header row: Source name (left, truncated cleanly) and live dB readout (right, muted `#9DA3B4`).
//! - Multi-channel 3-zone dB volume meter ([`paint_volume_meter`]) mapping `-60.0..=0.0 dB`
//!   across OBS's green (`[-60..-20]`), yellow (`[-20..-9]`), and red (`[-9..0]`) zones (or
//!   custom [`robs_core::AccessibilityConfig`] colors when `override_colors` is enabled) with
//!   a `3px` peak-hold tick, `3px` dark RMS magnitude tick, clip flash indicator, and adaptive
//!   `-60 -55 ... -5 0` dB scale labels.
//! - Controls row: sleek thin OBS logarithmic volume slider (`#3C404D` rail, `#476BD7` blue fill,
//!   crisp white handle) plus flat Audio Monitoring quick toggle (`Headphones`, horizontal mode),
//!   Mute toggle, and vertical three-dot (`MoreVert`) context menu.
//! - Optional fixed `28px` flat bottom toolbar (`engine.global.ui.show_dock_toolbars`) with
//!   `Gear` (Advanced Audio Properties) and `MoreVert` (Vertical/Horizontal Layout toggle,
//!   Unhide All, Show Hidden Sources).

use std::collections::HashSet;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Popup,
    PopupCloseBehavior, Rect, Response, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui,
    pos2, vec2,
};
use robs_audio::fader::{FaderCurve, db_to_mul, mul_to_db};
use robs_audio::volmeter::{ChannelMeter, VolmeterSnapshot};
use robs_core::engine::StudioEngine;
use robs_core::ids::{SceneId, SourceId};
use robs_core::scene::SceneItem;
use robs_core::source::SourceRecord;
use robs_core::{AccessibilityConfig, AccessibilityPreset, MonitoringType, SourceKind};

use crate::i18n::{UiLanguage, active_language, tr};
use crate::icons::{Icon, flat_icon_button};
use crate::menubar::{copy_source_filters, paste_source_filters};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{ThemePalette, active_palette, preview_accessibility_override};
#[cfg(test)]
use crate::theme::{GREEN, GREEN_BG, RED};

/// Minimum display floor of the audio volume meter in decibels (`-60.0 dBFS`).
pub const METER_MIN_DB: f32 = -60.0;

/// Nominal-to-warning zone boundary in decibels (`-20.0 dBFS`).
pub const METER_WARNING_DB: f32 = -20.0;

/// Warning-to-error (peak) zone boundary in decibels (`-9.0 dBFS`).
pub const METER_ERROR_DB: f32 = -9.0;

/// Maximum full-scale ceiling of the audio volume meter in decibels (`0.0 dBFS`).
pub const METER_MAX_DB: f32 = 0.0;

/// Fixed height reserved for the pinned bottom toolbar panel in the Audio Mixer dock.
const TOOLBAR_HEIGHT: f32 = 28.0;

/// Thickness of each individual audio channel bar in logical pixels (`4px * 2 + 1px = 9px` stereo).
const CHANNEL_BAR_THICKNESS: f32 = 4.0;

/// Spacing between adjacent channel bars in logical pixels.
const CHANNEL_BAR_GAP: f32 = 1.0;

/// Thickness of peak-hold and RMS magnitude indicator ticks in logical pixels.
const INDICATOR_THICKNESS: f32 = 3.0;

/// Length of the clip-flash indicator segment at the `0 dB` end of each bar.
const CLIP_INDICATOR_LENGTH: f32 = 4.0;

/// Gap between the main `0 dB` bar edge and the clip-flash indicator segment.
const CLIP_INDICATOR_GAP: f32 = 1.0;

/// Maximum number of discrete channels displayed in a single volume meter (7.1 = 8ch).
const MAX_DISPLAY_CHANNELS: usize = 8;

/// Primary text color for audio source names (`#E6E8EE`).
const SOURCE_TEXT_COLOR: Color32 = Color32::from_rgb(0xE6, 0xE8, 0xEE);

/// Muted slate color for right-aligned dB readouts and subtle mixer icons (`#9DA3B4`).
const DB_READOUT_COLOR: Color32 = Color32::from_rgb(0x9D, 0xA3, 0xB4);

/// All 13 OBS horizontal scale tick positions in `5 dB` increments (`-60` through `0`).
const HORIZONTAL_TICK_MARKS_DB: [i32; 13] = [
    -60, -55, -50, -45, -40, -35, -30, -25, -20, -15, -10, -5, 0,
];

/// Medium-density horizontal dB labels (`10 dB` step) when bar width is moderately narrow.
const HORIZONTAL_LABELS_MEDIUM_DB: [i32; 7] = [-60, -50, -40, -30, -20, -10, 0];

/// Compact horizontal dB labels (`20 dB` step) when bar width is narrow.
const HORIZONTAL_LABELS_COMPACT_DB: [i32; 4] = [-60, -40, -20, 0];

/// Ultra-compact horizontal dB labels when bar width is very small.
const HORIZONTAL_LABELS_MINIMAL_DB: [i32; 3] = [-60, -20, 0];

/// Minimum vertical meter height in logical pixels required to render all 7 OBS dB scale labels
/// without adjacent label collisions (`0`/`-6` and `-48`/`-60`).
const VERTICAL_FULL_SCALE_MIN_HEIGHT: f32 = 115.0;

/// Full 7-label OBS vertical dB scale (`0` down to `-60 dB`) rendered when the vertical meter
/// height is at least [`VERTICAL_FULL_SCALE_MIN_HEIGHT`].
const VERTICAL_METER_SCALE_FULL_DB: [f32; 7] = [0.0, -6.0, -12.0, -24.0, -36.0, -48.0, -60.0];

/// Sparse 5-label vertical dB scale (`0` down to `-60 dB`) rendered when the vertical meter
/// height is below [`VERTICAL_FULL_SCALE_MIN_HEIGHT`] to keep generous spacing between labels.
const VERTICAL_METER_SCALE_SPARSE_DB: [f32; 5] = [0.0, -12.0, -24.0, -36.0, -60.0];

/// Silent fallback channel reading used when a source has not yet produced audio frames.
const SILENT_CHANNEL: ChannelMeter = ChannelMeter {
    magnitude_db: f32::NEG_INFINITY,
    peak_db: f32::NEG_INFINITY,
    peak_hold_db: f32::NEG_INFINITY,
    input_peak_db: f32::NEG_INFINITY,
    clipped: false,
};

/// Dark RMS magnitude indicator notch color (matching OBS Studio's black magnitude bar).
const MAGNITUDE_TICK_COLOR: Color32 = Color32::from_rgb(12, 13, 18);

/// Desaturated background colors used when a source is muted or inactive.
const MUTED_BG_NOMINAL: Color32 = Color32::from_rgb(54, 56, 64);
const MUTED_BG_WARNING: Color32 = Color32::from_rgb(68, 70, 78);
const MUTED_BG_ERROR: Color32 = Color32::from_rgb(46, 48, 56);

/// Desaturated foreground colors used when a source is muted or inactive.
const MUTED_FG_NOMINAL: Color32 = Color32::from_rgb(132, 136, 148);
const MUTED_FG_WARNING: Color32 = Color32::from_rgb(164, 168, 180);
const MUTED_FG_ERROR: Color32 = Color32::from_rgb(112, 116, 128);

/// Maps a decibel value onto the normalized `[0.0, 1.0]` volume meter bar span
/// covering [`METER_MIN_DB`] (`-60.0 dB`) through [`METER_MAX_DB`] (`0.0 dB`).
///
/// - Values at or below `-60.0 dB`, `-inf`, and `NaN` map to `0.0`.
/// - `-20.0 dB` maps to `2.0 / 3.0` (`~0.6667`).
/// - `-9.0 dB` maps to `51.0 / 60.0` (`0.85`).
/// - Values at or above `0.0 dB` (including `+inf`) map to `1.0`.
#[must_use]
pub fn db_to_meter_fraction(db: f32) -> f32 {
    if db.is_nan() || db <= METER_MIN_DB {
        0.0
    } else if db >= METER_MAX_DB {
        1.0
    } else {
        ((db - METER_MIN_DB) / (METER_MAX_DB - METER_MIN_DB)).clamp(0.0, 1.0)
    }
}

/// Formats a linear audio volume multiplier into a human-readable dB readout
/// string (`"-XX.X dB"`, `"0.0 dB"`, or `"-inf dB"`).
///
/// Near-zero values (`|db| < 0.05`) are normalized to `"0.0 dB"` to avoid
/// displaying `"-0.0 dB"`.
#[must_use]
pub fn format_db_readout(volume_mul: f32) -> String {
    let db = mul_to_db(volume_mul);
    if !db.is_finite() {
        "-inf dB".to_owned()
    } else if db.abs() < 0.05 {
        "0.0 dB".to_owned()
    } else {
        format!("{db:.1} dB")
    }
}

/// Selects the horizontal dB scale labels that fit cleanly within `bar_len` logical pixels
/// without overlapping adjacent labels.
#[must_use]
fn horizontal_meter_scale_labels(bar_len: f32) -> &'static [i32] {
    if !bar_len.is_finite() || bar_len < 95.0 {
        &HORIZONTAL_LABELS_MINIMAL_DB
    } else if bar_len < 155.0 {
        &HORIZONTAL_LABELS_COMPACT_DB
    } else if bar_len < 280.0 {
        &HORIZONTAL_LABELS_MEDIUM_DB
    } else {
        &HORIZONTAL_TICK_MARKS_DB
    }
}

/// Selects the vertical volume meter dB scale labels that fit cleanly within `meter_height`
/// logical pixels without adjacent label overlap.
///
/// - When `meter_height < 115.0` (or non-finite), returns the 5-label sparse scale
///   `[0.0, -12.0, -24.0, -36.0, -60.0]`.
/// - When `meter_height >= 115.0`, returns all 7 OBS scale labels
///   `[0.0, -6.0, -12.0, -24.0, -36.0, -48.0, -60.0]`.
#[must_use]
fn vertical_meter_scale_labels(meter_height: f32) -> &'static [f32] {
    if meter_height >= VERTICAL_FULL_SCALE_MIN_HEIGHT {
        &VERTICAL_METER_SCALE_FULL_DB
    } else {
        &VERTICAL_METER_SCALE_SPARSE_DB
    }
}

/// Color zone classification for a decibel level on the 3-zone volume meter.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum MeterZone {
    /// Nominal operating region (`< -20.0 dB`).
    Nominal,
    /// Warning region (`[-20.0, -9.0) dB`).
    Warning,
    /// Peak / error region (`>= -9.0 dB`).
    Error,
}

/// Classifies a decibel reading into its corresponding OBS 3-zone color band.
#[must_use]
fn meter_zone_for_db(db: f32) -> MeterZone {
    if db >= METER_ERROR_DB {
        MeterZone::Error
    } else if db >= METER_WARNING_DB {
        MeterZone::Warning
    } else {
        MeterZone::Nominal
    }
}

/// Resolved 3-zone background and foreground palette for [`paint_volume_meter`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct MeterPalette {
    bg_nom: Color32,
    bg_warn: Color32,
    bg_err: Color32,
    fg_nom: Color32,
    fg_warn: Color32,
    fg_err: Color32,
}

/// Resolves the 3-zone volume meter color palette taking mute/inactive state and
/// [`AccessibilityConfig`] overrides (including non-default presets) into account.
#[cfg(test)]
#[must_use]
fn resolve_meter_palette(
    accessibility: &AccessibilityConfig,
    muted_palette: bool,
) -> MeterPalette {
    resolve_meter_palette_with_theme(accessibility, muted_palette, &ThemePalette::yami_default())
}

/// Resolves the 3-zone volume meter color palette against the active [`ThemePalette`] and
/// [`AccessibilityConfig`] overrides (honoring both `override_colors` and non-default presets).
#[must_use]
fn resolve_meter_palette_with_theme(
    accessibility: &AccessibilityConfig,
    muted_palette: bool,
    theme: &ThemePalette,
) -> MeterPalette {
    if muted_palette {
        if theme.is_dark {
            MeterPalette {
                bg_nom: MUTED_BG_NOMINAL,
                bg_warn: MUTED_BG_WARNING,
                bg_err: MUTED_BG_ERROR,
                fg_nom: MUTED_FG_NOMINAL,
                fg_warn: MUTED_FG_WARNING,
                fg_err: MUTED_FG_ERROR,
            }
        } else {
            MeterPalette {
                bg_nom: Color32::from_rgb(0xD1, 0xD5, 0xDB),
                bg_warn: Color32::from_rgb(0xC4, 0xC9, 0xD1),
                bg_err: Color32::from_rgb(0xB8, 0xBE, 0xC8),
                fg_nom: Color32::from_rgb(0x6B, 0x72, 0x80),
                fg_warn: Color32::from_rgb(0x52, 0x5B, 0x6B),
                fg_err: Color32::from_rgb(0x4B, 0x55, 0x63),
            }
        }
    } else if accessibility.override_colors
        || accessibility.preset != AccessibilityPreset::Default
    {
        let rgb = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        MeterPalette {
            bg_nom: rgb(accessibility.mixer_green),
            bg_warn: rgb(accessibility.mixer_yellow),
            bg_err: rgb(accessibility.mixer_red),
            fg_nom: rgb(accessibility.mixer_green_active),
            fg_warn: rgb(accessibility.mixer_yellow_active),
            fg_err: rgb(accessibility.mixer_red_active),
        }
    } else {
        MeterPalette {
            bg_nom: theme.green_bg,
            bg_warn: theme.yellow_bg,
            bg_err: theme.red_bg,
            fg_nom: theme.green,
            fg_warn: theme.yellow,
            fg_err: theme.red,
        }
    }
}

/// Advances [`MonitoringType`] to the next mode in the quick-toggle cycle
/// (`None -> MonitorOnly -> MonitorAndOutput -> None`).
#[must_use]
pub const fn next_monitoring_type(current: MonitoringType) -> MonitoringType {
    match current {
        MonitoringType::None => MonitoringType::MonitorOnly,
        MonitoringType::MonitorOnly => MonitoringType::MonitorAndOutput,
        MonitoringType::MonitorAndOutput => MonitoringType::None,
    }
}

/// Returns the human-readable OBS label for a [`MonitoringType`].
#[must_use]
pub const fn monitoring_label(monitoring: MonitoringType) -> &'static str {
    match monitoring {
        MonitoringType::None => "Monitor Off",
        MonitoringType::MonitorOnly => "Monitor Only (mute output)",
        MonitoringType::MonitorAndOutput => "Monitor and Output",
    }
}

/// Lightweight UI snapshot of an audio-capable source rendered in the mixer.
#[derive(Clone, Debug, PartialEq)]
struct MixerEntry {
    id: SourceId,
    name: String,
    volume: f32,
    muted: bool,
    monitoring: MonitoringType,
    mixers_mask: u8,
    hidden_in_mixer: bool,
    pinned_in_mixer: bool,
    volume_locked: bool,
    enabled: bool,
}

impl MixerEntry {
    fn from_source(source: &SourceRecord) -> Self {
        Self {
            id: source.id,
            name: source.name.clone(),
            volume: source.audio.volume,
            muted: source.audio.muted,
            monitoring: source.audio.monitoring,
            mixers_mask: source.audio.mixers_mask,
            hidden_in_mixer: source.audio.hidden_in_mixer,
            pinned_in_mixer: source.audio.pinned_in_mixer,
            volume_locked: source.audio.volume_locked,
            enabled: source.enabled,
        }
    }

    fn is_unassigned(&self) -> bool {
        self.mixers_mask == 0
    }
}

/// Returns `true` if `source` effectively produces OBS Studio 32.0.2 Audio Mixer output.
///
/// - `"browser_source"` produces mixer audio only when `settings.reroute_audio` is `true`
///   ("Control audio via OBS").
/// - `"game_capture"` produces mixer audio when `settings.capture_audio` is `true`
///   ("Capture Audio (BETA)"), even if an older migrated JSON lacked `SourceCaps::AUDIO`.
/// - All other sources produce mixer audio when [`SourceRecord::has_audio`] is `true`.
#[must_use]
fn source_has_effective_mixer_audio(source: &SourceRecord) -> bool {
    match source.type_id.as_str() {
        "browser_source" => source.settings.get_bool("reroute_audio"),
        "game_capture" => source.settings.get_bool("capture_audio"),
        _ => source.has_audio(),
    }
}

/// Recursively collects every [`SourceId`] referenced by `items` and nested `group_children`.
fn collect_referenced_source_ids(items: &[SceneItem], out: &mut HashSet<SourceId>) {
    for item in items {
        out.insert(item.source_id);
        if let Some(children) = &item.group_children {
            collect_referenced_source_ids(children, out);
        }
    }
}

/// Recursively collects every [`SourceId`] referenced by visible items, visible groups,
/// and visible nested scenes.
fn collect_visible_scene_source_ids(
    engine: &StudioEngine,
    items: &[SceneItem],
    visited_scenes: &mut HashSet<SceneId>,
    out: &mut HashSet<SourceId>,
) {
    for item in items {
        if !item.visible {
            continue;
        }
        out.insert(item.source_id);
        if let Some(children) = &item.group_children {
            collect_visible_scene_source_ids(engine, children, visited_scenes, out);
        }
        let target_scene_id = SceneId::from_uuid(item.source_id.as_uuid());
        let nested_scene = engine.get_scene(target_scene_id).or_else(|| {
            let is_scene_source = engine
                .get_source(item.source_id)
                .is_some_and(|rec| rec.kind == SourceKind::Scene || rec.type_id == "scene");
            if is_scene_source {
                engine.collection.scenes.iter().find(|s| s.name == item.name)
            } else {
                None
            }
        });
        if let Some(nested) = nested_scene {
            if visited_scenes.insert(nested.id) {
                collect_visible_scene_source_ids(engine, &nested.items, visited_scenes, out);
            }
        }
    }
}

/// Extracts audio-capable mixer entries following exact OBS Studio 32.0.2 visibility rules.
///
/// A source appears in the Audio Mixer iff:
/// 1. It effectively produces OBS mixer audio (`browser_source` only when `reroute_audio` is
///    `true`, `game_capture` when `capture_audio` is `true`, and otherwise `source.has_audio()`).
/// 2. It is either a Global Audio Channel (`obs_global_channel` non-empty or unreferenced by any
///    scene/group) OR currently visible in the active Program scene or active Transition scenes
///    (recursing into visible groups and visible nested scenes).
///
/// Counts hidden audio sources, excludes hidden entries unless `show_hidden` is `true`, and
/// orders pinned sources first while preserving relative collection order.
fn collect_mixer_entries_for_engine(
    engine: &StudioEngine,
    show_hidden: bool,
) -> (Vec<MixerEntry>, usize) {
    let mut all_scene_referenced = HashSet::new();
    for scene in &engine.collection.scenes {
        collect_referenced_source_ids(&scene.items, &mut all_scene_referenced);
    }

    let mut active_scene_sources = HashSet::new();
    let mut visited_scenes = HashSet::new();
    let mut active_scene_ids = Vec::with_capacity(3);
    if let Some(program_id) = engine.collection.current_scene {
        active_scene_ids.push(program_id);
    }
    if let Some(tr) = &engine.active_transition {
        if !active_scene_ids.contains(&tr.from_scene) {
            active_scene_ids.push(tr.from_scene);
        }
        if !active_scene_ids.contains(&tr.to_scene) {
            active_scene_ids.push(tr.to_scene);
        }
    }
    for scene_id in active_scene_ids {
        if visited_scenes.insert(scene_id) {
            if let Some(scene) = engine.get_scene(scene_id) {
                collect_visible_scene_source_ids(
                    engine,
                    &scene.items,
                    &mut visited_scenes,
                    &mut active_scene_sources,
                );
            }
        }
    }

    let mut hidden_count = 0usize;
    let mut entries = Vec::new();

    for source in &engine.collection.sources {
        if !source_has_effective_mixer_audio(source) {
            continue;
        }
        let is_global = !source.settings.get_str("obs_global_channel").is_empty()
            || !all_scene_referenced.contains(&source.id);
        let is_active_in_scene = active_scene_sources.contains(&source.id);
        if !is_global && !is_active_in_scene {
            continue;
        }

        if source.audio.hidden_in_mixer {
            hidden_count += 1;
            if !show_hidden {
                continue;
            }
        }
        entries.push(MixerEntry::from_source(source));
    }

    // Stable sort keeps pinned sources at the front while preserving order within each group.
    entries.sort_by_key(|entry| !entry.pinned_in_mixer);
    (entries, hidden_count)
}

/// Extracts audio-capable mixer entries, counts hidden audio sources, filters
/// hidden entries unless `show_hidden` is `true`, and orders pinned sources first
/// while preserving relative collection order.
#[cfg_attr(not(test), allow(dead_code))]
fn collect_mixer_entries(sources: &[SourceRecord], show_hidden: bool) -> (Vec<MixerEntry>, usize) {
    let mut hidden_count = 0usize;
    let mut entries = Vec::new();

    for source in sources {
        if !source.has_audio() {
            continue;
        }
        if source.audio.hidden_in_mixer {
            hidden_count += 1;
            if !show_hidden {
                continue;
            }
        }
        entries.push(MixerEntry::from_source(source));
    }

    // Stable sort keeps pinned sources at the front while preserving order within each group.
    entries.sort_by_key(|entry| !entry.pinned_in_mixer);
    (entries, hidden_count)
}

/// Transient inline rename draft stored in egui per-context temp memory for the Audio Mixer.
#[derive(Clone, Debug)]
struct MixerRenameState {
    source_id: SourceId,
    draft: String,
    needs_focus: bool,
}

/// Deferred mixer user interaction applied cleanly after releasing read locks.
enum MixerAction {
    SetVolume(SourceId, f32),
    SetMuted(SourceId, bool),
    SetMonitoring(SourceId, MonitoringType),
    ToggleVolumeLock(SourceId),
    TogglePinned(SourceId),
    ToggleHidden(SourceId),
    UnhideAll,
    ToggleShowHidden,
    StartRename(SourceId, String),
    CommitRename(SourceId, String),
    CancelRename,
    OpenProperties(SourceId),
    OpenFilters(SourceId),
    CopyFilters(SourceId),
    PasteFilters(SourceId),
    OpenAdvAudio,
    SetVerticalLayout(bool),
}

/// Renders the OBS Studio 32.0.2 Yami Audio Mixer dock inside `ui`.
///
/// Alias for [`render_audio_mixer_dock`] matching the uniform `render(ui, runtime, ui_state)`
/// signature across all docks.
pub fn render(ui: &mut Ui, runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    render_audio_mixer_dock(ui, runtime, ui_state);
}

/// Renders the OBS Studio 32.0.2 Yami Audio Mixer dock inside `ui`.
///
/// Supports both horizontal stacked source rows (OBS default) and vertical console-style
/// columns controlled by `engine.global.ui.mixer_vertical`, custom Accessibility meter
/// colors from `engine.global.accessibility`, empty-area right-click options, and an
/// optional bottom toolbar governed by `engine.global.ui.show_dock_toolbars`. All audio
/// mutations immediately update [`robs_core::engine::StudioEngine`] and synchronize the
/// live audio pipeline via [`StudioRuntime::sync_source_audio`].
pub fn render_audio_mixer_dock(
    ui: &mut Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (entries, hidden_count, mixer_vertical, show_dock_toolbars, saved_accessibility) = {
        let engine = runtime.engine.read();
        let (entries, hidden_count) =
            collect_mixer_entries_for_engine(&engine, ui_state.show_hidden_mixer_sources);
        (
            entries,
            hidden_count,
            engine.global.ui.mixer_vertical,
            engine.global.ui.show_dock_toolbars,
            engine.global.accessibility.clone(),
        )
    };
    let accessibility =
        preview_accessibility_override(ui.ctx()).unwrap_or(saved_accessibility);
    let pal = active_palette(ui.ctx());

    let rename_state_id = ui.scope_id().with("robs_mixer_inline_rename");
    let mut rename_state: Option<MixerRenameState> =
        ui.data_mut(|d| d.get_temp(rename_state_id));

    let mut actions: Vec<MixerAction> = Vec::new();
    let show_hidden = ui_state.show_hidden_mixer_sources;
    let has_copied_filters = !ui_state.copied_filters.is_empty();

    // Pinned 28px flat bottom toolbar: Gear (Advanced Audio Properties) + MoreVert (Layout / Unhide).
    if show_dock_toolbars {
        egui::Panel::bottom("robs_mixer_toolbar")
            .exact_size(TOOLBAR_HEIGHT)
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::new()
                    .fill(pal.bg_base)
                    .inner_margin(Margin::symmetric(4, 2)),
            )
            .show(ui, |ui| {
                render_bottom_toolbar(
                    ui,
                    show_hidden,
                    hidden_count,
                    mixer_vertical,
                    &mut actions,
                );
            });
    }

    // Main mixer body fills the exact remaining dock space inside a bounded CentralPanel.
    egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            if entries.is_empty() {
                render_empty_state(
                    ui,
                    hidden_count,
                    mixer_vertical,
                    show_hidden,
                    &mut actions,
                );
            } else if mixer_vertical {
                render_vertical_mixer(
                    ui,
                    runtime,
                    &entries,
                    hidden_count,
                    show_hidden,
                    has_copied_filters,
                    &accessibility,
                    &mut rename_state,
                    &mut actions,
                );
            } else {
                render_horizontal_mixer(
                    ui,
                    runtime,
                    &entries,
                    hidden_count,
                    show_hidden,
                    has_copied_filters,
                    &accessibility,
                    &mut rename_state,
                    &mut actions,
                );
            }
        });

    let lang = active_language(ui.ctx());
    apply_mixer_actions(runtime, ui_state, &mut rename_state, actions, lang);
    if let Some(state) = rename_state {
        ui.data_mut(|d| d.insert_temp(rename_state_id, state));
    } else {
        ui.data_mut(|d| d.remove::<MixerRenameState>(rename_state_id));
    }
}

/// Renders a clean placeholder when no visible audio sources are present, with full
/// empty-area right-click menu support.
fn render_empty_state(
    ui: &mut Ui,
    hidden_count: usize,
    mixer_vertical: bool,
    show_hidden: bool,
    actions: &mut Vec<MixerAction>,
) {
    let avail = ui.available_size();
    let (rect, bg_resp) =
        ui.allocate_exact_size(vec2(avail.x.max(40.0), avail.y.max(40.0)), Sense::click());
    let lang = active_language(ui.ctx());
    let msg = if hidden_count > 0 {
        if lang.is_zh() {
            format!("全部 {hidden_count} 个音频来源均已隐藏。\n右键点击或打开下方菜单以取消隐藏。")
        } else {
            format!(
                "All {hidden_count} audio source(s) are hidden.\nRight-click or open the menu below to unhide them."
            )
        }
    } else {
        tr(lang, "No audio sources in the current scene collection.").to_owned()
    };
    let pal = active_palette(ui.ctx());
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        msg,
        FontId::proportional(12.5),
        pal.text_muted,
    );
    attach_mixer_background_menu(&bg_resp, hidden_count, mixer_vertical, show_hidden, actions);
}

/// Renders audio sources as clean stacked horizontal strips directly on the dock body
/// with subtle `6px` vertical separation (OBS Studio default layout).
#[allow(clippy::too_many_arguments)]
fn render_horizontal_mixer(
    ui: &mut Ui,
    runtime: &StudioRuntime,
    entries: &[MixerEntry],
    hidden_count: usize,
    show_hidden: bool,
    has_copied_filters: bool,
    accessibility: &AccessibilityConfig,
    rename_state: &mut Option<MixerRenameState>,
    actions: &mut Vec<MixerAction>,
) {
    ScrollArea::vertical()
        .id_salt("audio_mixer_horizontal_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (idx, entry) in entries.iter().enumerate() {
                if idx > 0 {
                    ui.add_space(6.0);
                }
                let snapshot = runtime.volmeter_for(entry.id);
                render_horizontal_source_strip(
                    ui,
                    entry,
                    &snapshot,
                    hidden_count,
                    has_copied_filters,
                    accessibility,
                    rename_state,
                    actions,
                );
            }
            ui.add_space(4.0);
            let rem_w = ui.available_width().max(40.0);
            let rem_h = ui.available_height().max(24.0);
            let (_, blank_resp) = ui.allocate_exact_size(vec2(rem_w, rem_h), Sense::click());
            attach_mixer_background_menu(&blank_resp, hidden_count, false, show_hidden, actions);
        });
}

/// Renders a single OBS-style horizontal audio strip directly on the dock surface (no card box).
#[allow(clippy::too_many_arguments)]
fn render_horizontal_source_strip(
    ui: &mut Ui,
    entry: &MixerEntry,
    snapshot: &VolmeterSnapshot,
    hidden_count: usize,
    has_copied_filters: bool,
    accessibility: &AccessibilityConfig,
    rename_state: &mut Option<MixerRenameState>,
    actions: &mut Vec<MixerAction>,
) {
    let strip_w = (ui.available_width() - 6.0).max(110.0);

    let strip_resp = Frame::new()
        .fill(Color32::TRANSPARENT)
        .inner_margin(Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.set_width(strip_w);
            ui.set_max_width(strip_w);

            // Row 1: Source Name (left, cleanly truncated) + dB readout (right, muted #9DA3B4).
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                let is_renaming = rename_state
                    .as_ref()
                    .is_some_and(|st| st.source_id == entry.id);

                if is_renaming {
                    if let Some(st) = rename_state.as_mut() {
                        let resp = ui.add(
                            TextEdit::singleline(&mut st.draft)
                                .desired_width((ui.available_width() - 60.0).max(48.0))
                                .id(ui.scope_id().with(("mixer_rename_edit", entry.id))),
                        );
                        if st.needs_focus {
                            resp.request_focus();
                            st.needs_focus = false;
                        }
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            actions.push(MixerAction::CancelRename);
                        } else if ui.input(|i| i.key_pressed(Key::Enter))
                            || (resp.lost_focus() && !st.needs_focus)
                        {
                            actions.push(MixerAction::CommitRename(entry.id, st.draft.clone()));
                        }
                    }
                } else {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let pal = active_palette(ui.ctx());
                        let db_text = format_db_readout(entry.volume);
                        let db_color = if entry.muted || entry.volume <= 0.0 {
                            pal.text_muted
                        } else if pal.is_dark {
                            DB_READOUT_COLOR
                        } else {
                            pal.text_muted
                        };
                        let lang = active_language(ui.ctx());
                        let db_resp = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(db_text)
                                        .size(11.5)
                                        .color(db_color),
                                )
                                .sense(Sense::click()),
                            )
                            .on_hover_text(tr(
                                lang,
                                if entry.volume_locked {
                                    "Volume is locked"
                                } else {
                                    "Double-click to reset to 0.0 dB"
                                },
                            ));
                        if !entry.volume_locked && db_resp.double_clicked() {
                            actions.push(MixerAction::SetVolume(entry.id, db_to_mul(0.0)));
                        }

                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let name_color = if entry.hidden_in_mixer {
                                pal.text_muted
                            } else if pal.is_dark {
                                SOURCE_TEXT_COLOR
                            } else {
                                pal.text
                            };
                            let max_name_w = ui.available_width().max(32.0);
                            ui.scope(|ui| {
                                ui.set_max_width(max_name_w);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&entry.name)
                                            .size(12.5)
                                            .color(name_color),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&entry.name);
                            });
                        });
                    });
                }
            });

            ui.add_space(2.0);

            // Row 2: Sleek thin dual-channel horizontal dB meter + compact dB tick marks below.
            paint_volume_meter_with_accessibility(
                ui,
                snapshot,
                entry.muted,
                entry.enabled,
                false,
                accessibility,
            );

            ui.add_space(3.0);

            // Row 3: Sleek thin OBS volume slider + Monitoring toggle + Mute toggle + MoreVert menu.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let right_buttons_w = 22.0 * 3.0 + 2.0 * 2.0 + 4.0;
                let slider_w = (ui.available_width() - right_buttons_w).max(40.0);

                let mut def = FaderCurve::Logarithmic.mul_to_deflection(entry.volume);
                let slider_resp = paint_obs_volume_slider(
                    ui,
                    slider_w,
                    &mut def,
                    !entry.volume_locked,
                    entry.muted,
                );
                if slider_resp.changed() {
                    let new_mul = FaderCurve::Logarithmic.deflection_to_mul(def);
                    actions.push(MixerAction::SetVolume(entry.id, new_mul));
                }
                if !entry.volume_locked && slider_resp.double_clicked() {
                    actions.push(MixerAction::SetVolume(entry.id, db_to_mul(0.0)));
                }
                let lang = active_language(ui.ctx());
                if entry.volume_locked {
                    slider_resp
                        .on_disabled_hover_text(tr(lang, "Volume locked - unlock from menu"));
                } else {
                    let vol = entry.volume;
                    slider_resp.on_hover_ui(move |ui| {
                        let readout = format_db_readout(vol);
                        ui.label(if lang.is_zh() {
                            format!("{readout}（双击重置为 0.0 dB）")
                        } else {
                            format!("{readout} (double-click to reset to 0.0 dB)")
                        });
                    });
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    render_more_menu_button(ui, entry, hidden_count, has_copied_filters, actions);
                    render_mute_button(ui, entry, actions);
                    render_monitoring_button(ui, entry, actions);
                });
            });
        })
        .response;

    strip_resp.context_menu(|ui| {
        render_source_menu_items(ui, entry, hidden_count, has_copied_filters, actions);
    });
}

/// Renders audio sources as side-by-side compact vertical console strips (`~76px` wide,
/// matching OBS Studio 32.0.2 Vertical Layout) directly on the dock body with no heavy card boxes.
#[allow(clippy::too_many_arguments)]
fn render_vertical_mixer(
    ui: &mut Ui,
    runtime: &StudioRuntime,
    entries: &[MixerEntry],
    hidden_count: usize,
    show_hidden: bool,
    has_copied_filters: bool,
    accessibility: &AccessibilityConfig,
    rename_state: &mut Option<MixerRenameState>,
    actions: &mut Vec<MixerAction>,
) {
    let meter_height = (ui.available_height() - 96.0).clamp(64.0, 160.0);

    ScrollArea::both()
        .id_salt("audio_mixer_vertical_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (idx, entry) in entries.iter().enumerate() {
                    if idx > 0 {
                        let pal = active_palette(ui.ctx());
                        let sep_rect = ui.allocate_space(vec2(1.0, meter_height + 80.0)).1;
                        ui.painter()
                            .rect_filled(sep_rect, CornerRadius::ZERO, pal.grey5);
                    }
                    let snapshot = runtime.volmeter_for(entry.id);
                    render_vertical_source_column(
                        ui,
                        entry,
                        &snapshot,
                        meter_height,
                        hidden_count,
                        has_copied_filters,
                        accessibility,
                        rename_state,
                        actions,
                    );
                }
                let rem_w = ui.available_width().max(24.0);
                let rem_h = (meter_height + 80.0).max(ui.available_height());
                let (_, blank_resp) = ui.allocate_exact_size(vec2(rem_w, rem_h), Sense::click());
                attach_mixer_background_menu(
                    &blank_resp,
                    hidden_count,
                    true,
                    show_hidden,
                    actions,
                );
            });
        });
}

/// Renders a single compact `~76px` audio source strip in OBS 32.0.2 vertical column layout.
#[allow(clippy::too_many_arguments)]
fn render_vertical_source_column(
    ui: &mut Ui,
    entry: &MixerEntry,
    snapshot: &VolmeterSnapshot,
    meter_height: f32,
    hidden_count: usize,
    has_copied_filters: bool,
    accessibility: &AccessibilityConfig,
    rename_state: &mut Option<MixerRenameState>,
    actions: &mut Vec<MixerAction>,
) {
    let column_width = 76.0;

    let strip_resp = Frame::new()
        .fill(Color32::TRANSPARENT)
        .inner_margin(Margin::symmetric(2, 2))
        .show(ui, |ui| {
            ui.set_width(column_width);
            ui.set_max_width(column_width);

            ui.vertical_centered(|ui| {
                // Header name (inline rename editor or clipped single line).
                let is_renaming = rename_state
                    .as_ref()
                    .is_some_and(|st| st.source_id == entry.id);

                if is_renaming {
                    if let Some(st) = rename_state.as_mut() {
                        let resp = ui.add(
                            TextEdit::singleline(&mut st.draft)
                                .desired_width(column_width - 4.0)
                                .id(ui.scope_id().with(("mixer_v_rename_edit", entry.id))),
                        );
                        if st.needs_focus {
                            resp.request_focus();
                            st.needs_focus = false;
                        }
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            actions.push(MixerAction::CancelRename);
                        } else if ui.input(|i| i.key_pressed(Key::Enter))
                            || (resp.lost_focus() && !st.needs_focus)
                        {
                            actions.push(MixerAction::CommitRename(entry.id, st.draft.clone()));
                        }
                    }
                } else {
                    let pal = active_palette(ui.ctx());
                    let name_color = if entry.hidden_in_mixer {
                        pal.text_muted
                    } else if pal.is_dark {
                        SOURCE_TEXT_COLOR
                    } else {
                        pal.text
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(&entry.name)
                                .size(11.5)
                                .color(name_color),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&entry.name);
                }

                // Live dB readout directly below source name.
                let pal = active_palette(ui.ctx());
                let db_text = format_db_readout(entry.volume);
                let db_color = if entry.muted || entry.volume <= 0.0 {
                    pal.text_muted
                } else if pal.is_dark {
                    DB_READOUT_COLOR
                } else {
                    pal.text_muted
                };
                let lang = active_language(ui.ctx());
                let db_resp = ui
                    .add(
                        egui::Label::new(RichText::new(db_text).size(10.5).color(db_color))
                            .sense(Sense::click()),
                    )
                    .on_hover_text(tr(
                        lang,
                        if entry.volume_locked {
                            "Volume is locked"
                        } else {
                            "Double-click to reset to 0.0 dB"
                        },
                    ));
                if !entry.volume_locked && db_resp.double_clicked() {
                    actions.push(MixerAction::SetVolume(entry.id, db_to_mul(0.0)));
                }

                ui.add_space(3.0);

                // Center body: Vertical blue OBS volume slider on left + sleek vertical stereo meter with dB ticks on right.
                ui.allocate_ui_with_layout(
                    vec2(column_width, meter_height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.add_space(4.0);
                        let mut def = FaderCurve::Logarithmic.mul_to_deflection(entry.volume);
                        let slider_resp = paint_obs_volume_slider_vertical(
                            ui,
                            meter_height,
                            &mut def,
                            !entry.volume_locked,
                            entry.muted,
                        );
                        if slider_resp.changed() {
                            let new_mul = FaderCurve::Logarithmic.deflection_to_mul(def);
                            actions.push(MixerAction::SetVolume(entry.id, new_mul));
                        }
                        if !entry.volume_locked && slider_resp.double_clicked() {
                            actions.push(MixerAction::SetVolume(entry.id, db_to_mul(0.0)));
                        }
                        let lang = active_language(ui.ctx());
                        if entry.volume_locked {
                            slider_resp.on_disabled_hover_text(tr(
                                lang,
                                "Volume locked - unlock from menu",
                            ));
                        } else {
                            let vol = entry.volume;
                            slider_resp.on_hover_ui(move |ui| {
                                let readout = format_db_readout(vol);
                                ui.label(if lang.is_zh() {
                                    format!("{readout}（双击重置为 0.0 dB）")
                                } else {
                                    format!("{readout} (double-click to reset to 0.0 dB)")
                                });
                            });
                        }

                        paint_volume_meter_sized(
                            ui,
                            snapshot,
                            entry.muted,
                            entry.enabled,
                            true,
                            meter_height,
                            accessibility,
                        );
                    },
                );

                ui.add_space(4.0);

                // Bottom flat control buttons row: Mute | MoreVert (monitoring is inside MoreVert to keep 76px clean).
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let total_btn_w = 22.0 * 2.0 + 4.0;
                    let pad = ((column_width - total_btn_w) * 0.5).max(0.0);
                    ui.add_space(pad);
                    render_mute_button(ui, entry, actions);
                    render_more_menu_button(ui, entry, hidden_count, has_copied_filters, actions);
                });
            });
        })
        .response;

    strip_resp.context_menu(|ui| {
        render_source_menu_items(ui, entry, hidden_count, has_copied_filters, actions);
    });
}

/// Paints a sleek thin horizontal OBS Studio volume fader slider (`#3C404D` dark rail,
/// `#476BD7` blue active fill, crisp white circular handle).
fn paint_obs_volume_slider(
    ui: &mut Ui,
    width: f32,
    value: &mut f32,
    enabled: bool,
    muted: bool,
) -> Response {
    let height = 20.0;
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(vec2(width.max(32.0), height), sense);

    let handle_radius = 6.0;
    let track_left = rect.left() + handle_radius;
    let track_right = (rect.right() - handle_radius).max(track_left + 1.0);
    let track_span = (track_right - track_left).max(1.0);

    if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let new_val = ((pos.x - track_left) / track_span).clamp(0.0, 1.0);
            if (new_val - *value).abs() > f32::EPSILON {
                *value = new_val;
                response.mark_changed();
            }
        }
    }

    if ui.is_rect_visible(rect) {
        let pal = active_palette(ui.ctx());
        let painter = ui.painter();
        let cy = rect.center().y;
        let rail_half_h = 2.0;
        let rail_rect = Rect::from_min_max(
            pos2(track_left, cy - rail_half_h),
            pos2(track_right, cy + rail_half_h),
        );

        // Rail background adapts to active light/dark theme.
        let rail_bg = if pal.is_dark { pal.input_bg } else { pal.grey5 };
        painter.rect_filled(rail_rect, CornerRadius::same(2), rail_bg);

        let frac = value.clamp(0.0, 1.0);
        let handle_x = track_left + frac * track_span;

        // Primary accent active fill, desaturated when muted or locked.
        let fill_color = if !enabled || muted {
            if pal.is_dark {
                MUTED_FG_NOMINAL
            } else {
                pal.text_muted
            }
        } else {
            pal.primary_light
        };
        if handle_x > track_left {
            let active_rect = Rect::from_min_max(
                pos2(track_left, cy - rail_half_h),
                pos2(handle_x, cy + rail_half_h),
            );
            painter.rect_filled(active_rect, CornerRadius::same(2), fill_color);
        }

        // Crisp circular fader handle.
        let radius = if enabled && (response.hovered() || response.dragged()) {
            handle_radius + 0.75
        } else {
            handle_radius
        };
        let handle_fill = if enabled {
            if pal.is_dark { pal.text } else { Color32::WHITE }
        } else {
            pal.text_muted
        };
        let handle_stroke = if pal.is_dark {
            pal.bg_window
        } else {
            pal.input_border
        };
        let handle_center = pos2(handle_x, cy);
        painter.circle_filled(handle_center, radius, handle_fill);
        painter.circle_stroke(handle_center, radius, Stroke::new(1.0, handle_stroke));
    }

    response
}

/// Paints a sleek thin vertical OBS Studio volume fader slider for Vertical Mixer Layout.
fn paint_obs_volume_slider_vertical(
    ui: &mut Ui,
    height: f32,
    value: &mut f32,
    enabled: bool,
    muted: bool,
) -> Response {
    let width = 18.0;
    let sense = if enabled {
        Sense::click_and_drag()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height.max(48.0)), sense);

    let handle_radius = 6.0;
    let track_top = rect.top() + handle_radius;
    let track_bottom = (rect.bottom() - handle_radius).max(track_top + 1.0);
    let track_span = (track_bottom - track_top).max(1.0);

    if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let new_val = ((track_bottom - pos.y) / track_span).clamp(0.0, 1.0);
            if (new_val - *value).abs() > f32::EPSILON {
                *value = new_val;
                response.mark_changed();
            }
        }
    }

    if ui.is_rect_visible(rect) {
        let pal = active_palette(ui.ctx());
        let painter = ui.painter();
        let cx = rect.center().x;
        let rail_half_w = 2.0;
        let rail_rect = Rect::from_min_max(
            pos2(cx - rail_half_w, track_top),
            pos2(cx + rail_half_w, track_bottom),
        );
        let rail_bg = if pal.is_dark { pal.input_bg } else { pal.grey5 };
        painter.rect_filled(rail_rect, CornerRadius::same(2), rail_bg);

        let frac = value.clamp(0.0, 1.0);
        let handle_y = track_bottom - frac * track_span;
        let fill_color = if !enabled || muted {
            if pal.is_dark {
                MUTED_FG_NOMINAL
            } else {
                pal.text_muted
            }
        } else {
            pal.primary_light
        };
        if handle_y < track_bottom {
            let active_rect = Rect::from_min_max(
                pos2(cx - rail_half_w, handle_y),
                pos2(cx + rail_half_w, track_bottom),
            );
            painter.rect_filled(active_rect, CornerRadius::same(2), fill_color);
        }

        let radius = if enabled && (response.hovered() || response.dragged()) {
            handle_radius + 0.75
        } else {
            handle_radius
        };
        let handle_fill = if enabled {
            if pal.is_dark { pal.text } else { Color32::WHITE }
        } else {
            pal.text_muted
        };
        let handle_stroke = if pal.is_dark {
            pal.bg_window
        } else {
            pal.input_border
        };
        let handle_center = pos2(cx, handle_y);
        painter.circle_filled(handle_center, radius, handle_fill);
        painter.circle_stroke(handle_center, radius, Stroke::new(1.0, handle_stroke));
    }

    response
}

/// Renders the flat borderless Mute toggle button (`SpeakerOn` / `SpeakerMuted` / `SpeakerWarn`).
fn render_mute_button(ui: &mut Ui, entry: &MixerEntry, actions: &mut Vec<MixerAction>) {
    let pal = active_palette(ui.ctx());
    let lang = active_language(ui.ctx());
    let (icon, icon_color, tooltip) = if entry.muted {
        (
            Icon::SpeakerMuted,
            pal.red,
            tr(
                lang,
                if entry.is_unassigned() {
                    "Muted (Warning: not assigned to any output track) - click to unmute"
                } else {
                    "Muted - click to unmute"
                },
            ),
        )
    } else if entry.is_unassigned() {
        (
            Icon::SpeakerWarn,
            pal.yellow,
            tr(lang, "Warning: not assigned to any audio track - click to mute"),
        )
    } else {
        (
            Icon::SpeakerOn,
            if pal.is_dark { SOURCE_TEXT_COLOR } else { pal.text },
            tr(lang, "Click to mute source"),
        )
    };

    if flat_icon_button(ui, vec2(22.0, 22.0), icon, icon_color, tooltip).clicked() {
        actions.push(MixerAction::SetMuted(entry.id, !entry.muted));
    }
}

/// Renders the flat borderless Audio Monitoring quick-toggle button (`Icon::Headphones`).
fn render_monitoring_button(ui: &mut Ui, entry: &MixerEntry, actions: &mut Vec<MixerAction>) {
    let pal = active_palette(ui.ctx());
    let lang = active_language(ui.ctx());
    let (icon_color, tooltip) = match entry.monitoring {
        MonitoringType::None => (
            if pal.is_dark {
                DB_READOUT_COLOR
            } else {
                pal.text_muted
            },
            tr(
                lang,
                "Audio Monitoring: Monitor Off — click to switch to Monitor Only",
            ),
        ),
        MonitoringType::MonitorOnly => (
            pal.yellow,
            tr(
                lang,
                "Audio Monitoring: Monitor Only (mute output) — click to switch to Monitor and Output",
            ),
        ),
        MonitoringType::MonitorAndOutput => (
            pal.green,
            tr(
                lang,
                "Audio Monitoring: Monitor and Output — click to turn monitoring off",
            ),
        ),
    };

    if flat_icon_button(ui, vec2(22.0, 22.0), Icon::Headphones, icon_color, tooltip).clicked() {
        actions.push(MixerAction::SetMonitoring(
            entry.id,
            next_monitoring_type(entry.monitoring),
        ));
    }
}

/// Renders the flat borderless vertical three-dot (`MoreVert`) context menu button for a strip.
fn render_more_menu_button(
    ui: &mut Ui,
    entry: &MixerEntry,
    hidden_count: usize,
    has_copied_filters: bool,
    actions: &mut Vec<MixerAction>,
) {
    let pal = active_palette(ui.ctx());
    let lang = active_language(ui.ctx());
    let more_resp = flat_icon_button(
        ui,
        vec2(22.0, 22.0),
        Icon::MoreVert,
        if pal.is_dark {
            DB_READOUT_COLOR
        } else {
            pal.text_muted
        },
        tr(lang, "Source mixer options"),
    );

    let popup_id = ui.scope_id().with(("audio_mixer_more_popup", entry.id));
    Popup::from_toggle_button_response(&more_resp)
        .id(popup_id)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(184.0);
            render_source_menu_items(ui, entry, hidden_count, has_copied_filters, actions);
        });
}

/// Populates the per-source `MoreVert` / right-click context menu items.
fn render_source_menu_items(
    ui: &mut Ui,
    entry: &MixerEntry,
    hidden_count: usize,
    has_copied_filters: bool,
    actions: &mut Vec<MixerAction>,
) {
    let lang = active_language(ui.ctx());
    if ui.button(tr(lang, "Rename")).clicked() {
        actions.push(MixerAction::StartRename(entry.id, entry.name.clone()));
        ui.close();
    }
    if ui.button(tr(lang, "Filters")).clicked() {
        actions.push(MixerAction::OpenFilters(entry.id));
        ui.close();
    }
    if ui.button(tr(lang, "Copy Filters")).clicked() {
        actions.push(MixerAction::CopyFilters(entry.id));
        ui.close();
    }
    if ui
        .add_enabled(has_copied_filters, Button::new(tr(lang, "Paste Filters")))
        .clicked()
    {
        actions.push(MixerAction::PasteFilters(entry.id));
        ui.close();
    }
    if ui.button(tr(lang, "Properties")).clicked() {
        actions.push(MixerAction::OpenProperties(entry.id));
        ui.close();
    }

    ui.separator();

    ui.menu_button(tr(lang, "Audio Monitoring"), |ui| {
        for mode in [
            MonitoringType::None,
            MonitoringType::MonitorOnly,
            MonitoringType::MonitorAndOutput,
        ] {
            if ui
                .selectable_label(entry.monitoring == mode, tr(lang, monitoring_label(mode)))
                .clicked()
            {
                actions.push(MixerAction::SetMonitoring(entry.id, mode));
                ui.close();
            }
        }
    });

    let lock_label = tr(
        lang,
        if entry.volume_locked {
            "Unlock Volume"
        } else {
            "Lock Volume"
        },
    );
    if ui.button(lock_label).clicked() {
        actions.push(MixerAction::ToggleVolumeLock(entry.id));
        ui.close();
    }

    let pin_label = tr(lang, if entry.pinned_in_mixer { "Unpin" } else { "Pin" });
    if ui.button(pin_label).clicked() {
        actions.push(MixerAction::TogglePinned(entry.id));
        ui.close();
    }

    let hide_label = tr(
        lang,
        if entry.hidden_in_mixer {
            "Unhide"
        } else {
            "Hide"
        },
    );
    if ui.button(hide_label).clicked() {
        actions.push(MixerAction::ToggleHidden(entry.id));
        ui.close();
    }

    if ui
        .add_enabled(hidden_count > 0, Button::new(tr(lang, "Unhide All")))
        .clicked()
    {
        actions.push(MixerAction::UnhideAll);
        ui.close();
    }

    ui.separator();

    if ui.button(tr(lang, "Advanced Audio Properties")).clicked() {
        actions.push(MixerAction::OpenAdvAudio);
        ui.close();
    }
}

/// Attaches the empty-area right-click menu on the Audio Mixer background.
fn attach_mixer_background_menu(
    response: &Response,
    hidden_count: usize,
    mixer_vertical: bool,
    show_hidden: bool,
    actions: &mut Vec<MixerAction>,
) {
    response.context_menu(|ui| {
        render_mixer_global_menu_items(ui, show_hidden, hidden_count, mixer_vertical, actions);
    });
}

/// Renders the global Audio Mixer options shared by the empty-area right-click menu
/// and the bottom toolbar `MoreVert` popup.
fn render_mixer_global_menu_items(
    ui: &mut Ui,
    show_hidden: bool,
    hidden_count: usize,
    mixer_vertical: bool,
    actions: &mut Vec<MixerAction>,
) {
    let lang = active_language(ui.ctx());
    if ui
        .add_enabled(hidden_count > 0, Button::new(tr(lang, "Unhide All")))
        .clicked()
    {
        actions.push(MixerAction::UnhideAll);
        ui.close();
    }

    let layout_label = tr(
        lang,
        if mixer_vertical {
            "Horizontal Layout"
        } else {
            "Vertical Layout"
        },
    );
    if ui.button(layout_label).clicked() {
        actions.push(MixerAction::SetVerticalLayout(!mixer_vertical));
        ui.close();
    }

    let show_hidden_label = if show_hidden {
        if lang.is_zh() {
            format!("收起已隐藏的来源 ({hidden_count})")
        } else {
            format!("Hide Hidden Sources ({hidden_count})")
        }
    } else if lang.is_zh() {
        format!("显示已隐藏的来源 ({hidden_count})")
    } else {
        format!("Show Hidden Sources ({hidden_count})")
    };
    if ui.button(show_hidden_label).clicked() {
        actions.push(MixerAction::ToggleShowHidden);
        ui.close();
    }

    ui.separator();

    if ui.button(tr(lang, "Advanced Audio Properties")).clicked() {
        actions.push(MixerAction::OpenAdvAudio);
        ui.close();
    }
}

/// Renders the persistent `28px` flat OBS Audio Mixer bottom toolbar on the bottom-left:
/// `Gear` (Advanced Audio Properties) + `MoreVert` (Layout toggle, Unhide All).
fn render_bottom_toolbar(
    ui: &mut Ui,
    show_hidden: bool,
    hidden_count: usize,
    mixer_vertical: bool,
    actions: &mut Vec<MixerAction>,
) {
    ui.horizontal_centered(|ui| {
        let pal = active_palette(ui.ctx());
        let lang = active_language(ui.ctx());
        let icon_color = if pal.is_dark {
            SOURCE_TEXT_COLOR
        } else {
            pal.text
        };
        ui.spacing_mut().item_spacing.x = 2.0;
        let btn_size = vec2(24.0, 22.0);

        if flat_icon_button(
            ui,
            btn_size,
            Icon::Gear,
            icon_color,
            tr(lang, "Advanced Audio Properties"),
        )
        .clicked()
        {
            actions.push(MixerAction::OpenAdvAudio);
        }

        let more_btn = flat_icon_button(
            ui,
            btn_size,
            Icon::MoreVert,
            icon_color,
            tr(lang, "Audio Mixer Options"),
        );

        let popup_id = ui.scope_id().with("robs_mixer_toolbar_more_popup");
        Popup::from_toggle_button_response(&more_btn)
            .id(popup_id)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(184.0);
                render_mixer_global_menu_items(
                    ui,
                    show_hidden,
                    hidden_count,
                    mixer_vertical,
                    actions,
                );
            });
    });
}

/// Applies all collected mixer actions to [`robs_core::engine::StudioEngine`], [`UiState`], and
/// synchronizes audio-modified sources with [`StudioRuntime`].
fn apply_mixer_actions(
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    rename_state: &mut Option<MixerRenameState>,
    actions: Vec<MixerAction>,
    lang: UiLanguage,
) {
    if actions.is_empty() {
        return;
    }

    let mut dirty_audio_sources: Vec<SourceId> = Vec::new();
    let mut copy_filters_targets: Vec<SourceId> = Vec::new();
    let mut paste_filters_targets: Vec<SourceId> = Vec::new();

    {
        let mut engine = runtime.engine.write();
        for action in actions {
            match action {
                MixerAction::SetVolume(id, mul) => {
                    if engine.set_source_volume(id, mul).is_ok() {
                        push_unique(&mut dirty_audio_sources, id);
                    }
                }
                MixerAction::SetMuted(id, muted) => {
                    if engine.set_source_muted(id, muted).is_ok() {
                        push_unique(&mut dirty_audio_sources, id);
                    }
                }
                MixerAction::SetMonitoring(id, monitoring) => {
                    if engine.set_source_monitoring(id, monitoring).is_ok() {
                        push_unique(&mut dirty_audio_sources, id);
                        let mon_label = tr(lang, monitoring_label(monitoring));
                        ui_state.set_status(if lang.is_zh() {
                            format!("音频监听：{mon_label}")
                        } else {
                            format!("Audio monitoring: {mon_label}")
                        });
                    }
                }
                MixerAction::ToggleVolumeLock(id) => {
                    if let Some(src) = engine.get_source_mut(id) {
                        src.audio.volume_locked = !src.audio.volume_locked;
                    }
                }
                MixerAction::TogglePinned(id) => {
                    if let Some(src) = engine.get_source_mut(id) {
                        src.audio.pinned_in_mixer = !src.audio.pinned_in_mixer;
                    }
                }
                MixerAction::ToggleHidden(id) => {
                    if let Some(src) = engine.get_source_mut(id) {
                        src.audio.hidden_in_mixer = !src.audio.hidden_in_mixer;
                    }
                }
                MixerAction::UnhideAll => {
                    for src in &mut engine.collection.sources {
                        if src.has_audio() {
                            src.audio.hidden_in_mixer = false;
                        }
                    }
                }
                MixerAction::ToggleShowHidden => {
                    ui_state.show_hidden_mixer_sources = !ui_state.show_hidden_mixer_sources;
                }
                MixerAction::StartRename(id, current_name) => {
                    *rename_state = Some(MixerRenameState {
                        source_id: id,
                        draft: current_name,
                        needs_focus: true,
                    });
                }
                MixerAction::CommitRename(id, new_name) => {
                    let trimmed = new_name.trim();
                    if !trimmed.is_empty() {
                        let _ = engine.rename_source(id, trimmed);
                    }
                    *rename_state = None;
                }
                MixerAction::CancelRename => {
                    *rename_state = None;
                }
                MixerAction::OpenProperties(id) => {
                    ui_state.properties_source = Some(id);
                }
                MixerAction::OpenFilters(id) => {
                    ui_state.filters_source = Some(id);
                }
                MixerAction::CopyFilters(id) => {
                    copy_filters_targets.push(id);
                }
                MixerAction::PasteFilters(id) => {
                    paste_filters_targets.push(id);
                }
                MixerAction::OpenAdvAudio => {
                    ui_state.show_adv_audio = true;
                }
                MixerAction::SetVerticalLayout(vertical) => {
                    engine.global.ui.mixer_vertical = vertical;
                }
            }
        }
    }

    for id in dirty_audio_sources {
        runtime.sync_source_audio(id);
    }
    for id in copy_filters_targets {
        copy_source_filters(runtime, ui_state, id);
    }
    for id in paste_filters_targets {
        paste_source_filters(runtime, ui_state, id);
        runtime.sync_source_filters(id);
    }
}

/// Pushes `id` into `list` only if not already present.
fn push_unique(list: &mut Vec<SourceId>, id: SourceId) {
    if !list.contains(&id) {
        list.push(id);
    }
}

/// Paints an OBS-style multi-channel 3-zone dB volume meter using [`egui::Painter`].
///
/// Renders each channel bar (`4px` thickness, `1px` gap -> `9px` total for stereo) over OBS's
/// three dB zones:
/// - Nominal (`-60..=-20 dB`): [`crate::theme::GREEN_BG`] background / [`crate::theme::GREEN`] foreground
/// - Warning (`-20..=-9 dB`): [`crate::theme::YELLOW_BG`] background / [`crate::theme::YELLOW`] foreground
/// - Error (`-9..=0 dB`): [`crate::theme::RED_BG`] background / [`crate::theme::RED`] foreground
///
/// When `muted` is `true` or `active` is `false`, bars render in desaturated grey
/// while retaining peak-hold, RMS magnitude, and scale geometry. Each channel also
/// renders a `3px` peak-hold tick, a `3px` dark RMS magnitude tick, a clip-flash
/// indicator (`>= 0 dB` or latched clip), and adaptive dB tick marks and scale labels.
pub fn paint_volume_meter(
    ui: &mut Ui,
    snapshot: &VolmeterSnapshot,
    muted: bool,
    active: bool,
    vertical: bool,
) {
    paint_volume_meter_with_accessibility(
        ui,
        snapshot,
        muted,
        active,
        vertical,
        &AccessibilityConfig::default(),
    );
}

/// Paints an OBS-style multi-channel 3-zone dB volume meter honoring custom
/// [`AccessibilityConfig`] meter color overrides when `override_colors` is `true`.
pub fn paint_volume_meter_with_accessibility(
    ui: &mut Ui,
    snapshot: &VolmeterSnapshot,
    muted: bool,
    active: bool,
    vertical: bool,
    accessibility: &AccessibilityConfig,
) {
    let default_v_height = ui.available_height().clamp(64.0, 160.0);
    paint_volume_meter_sized(
        ui,
        snapshot,
        muted,
        active,
        vertical,
        default_v_height,
        accessibility,
    );
}

/// Internal volume meter painter allowing explicit vertical bar height alignment and
/// accessibility palette overrides.
fn paint_volume_meter_sized(
    ui: &mut Ui,
    snapshot: &VolmeterSnapshot,
    muted: bool,
    active: bool,
    vertical: bool,
    vertical_height: f32,
    accessibility: &AccessibilityConfig,
) {
    let fallback_stereo = [SILENT_CHANNEL, SILENT_CHANNEL];
    let channels: &[ChannelMeter] = if snapshot.channels.is_empty() {
        &fallback_stereo
    } else {
        let count = snapshot.channels.len().min(MAX_DISPLAY_CHANNELS);
        &snapshot.channels[..count]
    };
    let nr_channels = channels.len();
    let bars_cross_span = (nr_channels as f32) * CHANNEL_BAR_THICKNESS
        + (nr_channels.saturating_sub(1) as f32) * CHANNEL_BAR_GAP;

    let theme = active_palette(ui.ctx());
    let muted_palette = muted || !active;
    let palette = resolve_meter_palette_with_theme(accessibility, muted_palette, &theme);
    let (bg_nom, bg_warn, bg_err) = (palette.bg_nom, palette.bg_warn, palette.bg_err);
    let (fg_nom, fg_warn, fg_err) = (palette.fg_nom, palette.fg_warn, palette.fg_err);
    let scale_tick_color = theme.grey5;
    let scale_label_color = if theme.is_dark {
        DB_READOUT_COLOR
    } else {
        theme.text_muted
    };

    let warn_frac = db_to_meter_fraction(METER_WARNING_DB);
    let err_frac = db_to_meter_fraction(METER_ERROR_DB);

    let desired_size = if vertical {
        let label_column_w = 24.0;
        vec2(bars_cross_span + 6.0 + label_column_w, vertical_height.max(48.0))
    } else {
        let avail_w = (ui.available_width() - 2.0).max(60.0);
        let scale_h = 13.0;
        vec2(avail_w, bars_cross_span + scale_h)
    };

    let (rect, response) = ui.allocate_exact_size(desired_size, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();

    if vertical {
        // Vertical layout: -60 dB at bottom, 0 dB at top, clip cap above 0 dB, scale on right.
        let clip_top = rect.top();
        let clip_bottom = clip_top + CLIP_INDICATOR_LENGTH;
        let bar_top = clip_bottom + CLIP_INDICATOR_GAP;
        let bar_bottom = rect.bottom();
        let bar_len = (bar_bottom - bar_top).max(1.0);

        let y_for_frac = |frac: f32| -> f32 { bar_bottom - frac.clamp(0.0, 1.0) * bar_len };

        for (idx, ch) in channels.iter().enumerate() {
            let x0 = rect.left() + (idx as f32) * (CHANNEL_BAR_THICKNESS + CHANNEL_BAR_GAP);
            let x1 = x0 + CHANNEL_BAR_THICKNESS;

            let y_warn = y_for_frac(warn_frac);
            let y_err = y_for_frac(err_frac);

            // 3-zone background track.
            painter.rect_filled(
                Rect::from_min_max(pos2(x0, y_warn), pos2(x1, bar_bottom)),
                CornerRadius::ZERO,
                bg_nom,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(x0, y_err), pos2(x1, y_warn)),
                CornerRadius::ZERO,
                bg_warn,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(x0, bar_top), pos2(x1, y_err)),
                CornerRadius::ZERO,
                bg_err,
            );

            // 3-zone active foreground peak fill.
            let peak_frac = db_to_meter_fraction(ch.peak_db);
            if peak_frac > 0.0 {
                let nom_top = y_for_frac(peak_frac.min(warn_frac));
                painter.rect_filled(
                    Rect::from_min_max(pos2(x0, nom_top), pos2(x1, bar_bottom)),
                    CornerRadius::ZERO,
                    fg_nom,
                );
                if peak_frac > warn_frac {
                    let warn_top = y_for_frac(peak_frac.min(err_frac));
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x0, warn_top), pos2(x1, y_warn)),
                        CornerRadius::ZERO,
                        fg_warn,
                    );
                }
                if peak_frac > err_frac {
                    let err_top = y_for_frac(peak_frac);
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x0, err_top), pos2(x1, y_err)),
                        CornerRadius::ZERO,
                        fg_err,
                    );
                }
            }

            // 3px dark RMS magnitude tick.
            if ch.magnitude_db.is_finite() && ch.magnitude_db > METER_MIN_DB {
                let mag_y = y_for_frac(db_to_meter_fraction(ch.magnitude_db));
                let tick_top = (mag_y - INDICATOR_THICKNESS * 0.5)
                    .clamp(bar_top, (bar_bottom - INDICATOR_THICKNESS).max(bar_top));
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(x0, tick_top),
                        pos2(x1, (tick_top + INDICATOR_THICKNESS).min(bar_bottom)),
                    ),
                    CornerRadius::ZERO,
                    MAGNITUDE_TICK_COLOR,
                );
            }

            // 3px peak-hold tick.
            if ch.peak_hold_db.is_finite() && ch.peak_hold_db > METER_MIN_DB {
                let hold_y = y_for_frac(db_to_meter_fraction(ch.peak_hold_db));
                let tick_top = (hold_y - INDICATOR_THICKNESS * 0.5)
                    .clamp(bar_top, (bar_bottom - INDICATOR_THICKNESS).max(bar_top));
                let hold_color = if !muted_palette && ch.peak_hold_db >= METER_MAX_DB {
                    Color32::WHITE
                } else {
                    match meter_zone_for_db(ch.peak_hold_db) {
                        MeterZone::Nominal => fg_nom,
                        MeterZone::Warning => fg_warn,
                        MeterZone::Error => fg_err,
                    }
                };
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(x0, tick_top),
                        pos2(x1, (tick_top + INDICATOR_THICKNESS).min(bar_bottom)),
                    ),
                    CornerRadius::ZERO,
                    hold_color,
                );
            }

            // Clip flash indicator at the 0 dB end (>= 0 dB or latched).
            let is_clipped = ch.clipped || ch.peak_db >= METER_MAX_DB;
            let clip_color = if is_clipped {
                if muted_palette { MUTED_FG_ERROR } else { fg_err }
            } else {
                bg_err.gamma_multiply(0.7)
            };
            painter.rect_filled(
                Rect::from_min_max(pos2(x0, clip_top), pos2(x1, clip_bottom)),
                CornerRadius::ZERO,
                clip_color,
            );
        }

        // Right-hand dB scale ticks and labels.
        let tick_x0 = rect.left() + bars_cross_span + 2.0;
        let tick_x1 = tick_x0 + 3.0;
        let label_x = tick_x1 + 2.0;
        let font = FontId::proportional(8.5);
        let label_min_y = rect.top() + 4.0;
        let label_max_y = (rect.bottom() - 4.0).max(label_min_y);
        for &db in vertical_meter_scale_labels(rect.height()) {
            let y = y_for_frac(db_to_meter_fraction(db));
            painter.line_segment(
                [pos2(tick_x0, y), pos2(tick_x1, y)],
                Stroke::new(1.0, scale_tick_color),
            );
            let label_y = y.clamp(label_min_y, label_max_y);
            painter.text(
                pos2(label_x, label_y),
                Align2::LEFT_CENTER,
                static_db_tick_label(db as i32),
                font.clone(),
                scale_label_color,
            );
        }
    } else {
        // Horizontal layout: -60 dB at left, 0 dB at right, clip cap on far right, compact scale below.
        let bar_left = rect.left();
        let clip_right = rect.right();
        let clip_left = (clip_right - CLIP_INDICATOR_LENGTH).max(bar_left);
        let bar_right = (clip_left - CLIP_INDICATOR_GAP).max(bar_left + 1.0);
        let bar_len = (bar_right - bar_left).max(1.0);

        let x_for_frac = |frac: f32| -> f32 { bar_left + frac.clamp(0.0, 1.0) * bar_len };

        for (idx, ch) in channels.iter().enumerate() {
            let y0 = rect.top() + (idx as f32) * (CHANNEL_BAR_THICKNESS + CHANNEL_BAR_GAP);
            let y1 = y0 + CHANNEL_BAR_THICKNESS;

            let x_warn = x_for_frac(warn_frac);
            let x_err = x_for_frac(err_frac);

            // 3-zone background track.
            painter.rect_filled(
                Rect::from_min_max(pos2(bar_left, y0), pos2(x_warn, y1)),
                CornerRadius::ZERO,
                bg_nom,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(x_warn, y0), pos2(x_err, y1)),
                CornerRadius::ZERO,
                bg_warn,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(x_err, y0), pos2(bar_right, y1)),
                CornerRadius::ZERO,
                bg_err,
            );

            // 3-zone active foreground peak fill.
            let peak_frac = db_to_meter_fraction(ch.peak_db);
            if peak_frac > 0.0 {
                let nom_right = x_for_frac(peak_frac.min(warn_frac));
                painter.rect_filled(
                    Rect::from_min_max(pos2(bar_left, y0), pos2(nom_right, y1)),
                    CornerRadius::ZERO,
                    fg_nom,
                );
                if peak_frac > warn_frac {
                    let warn_right = x_for_frac(peak_frac.min(err_frac));
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x_warn, y0), pos2(warn_right, y1)),
                        CornerRadius::ZERO,
                        fg_warn,
                    );
                }
                if peak_frac > err_frac {
                    let err_right = x_for_frac(peak_frac);
                    painter.rect_filled(
                        Rect::from_min_max(pos2(x_err, y0), pos2(err_right, y1)),
                        CornerRadius::ZERO,
                        fg_err,
                    );
                }
            }

            // 3px dark RMS magnitude tick.
            if ch.magnitude_db.is_finite() && ch.magnitude_db > METER_MIN_DB {
                let mag_x = x_for_frac(db_to_meter_fraction(ch.magnitude_db));
                let tick_left = (mag_x - INDICATOR_THICKNESS * 0.5)
                    .clamp(bar_left, (bar_right - INDICATOR_THICKNESS).max(bar_left));
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(tick_left, y0),
                        pos2((tick_left + INDICATOR_THICKNESS).min(bar_right), y1),
                    ),
                    CornerRadius::ZERO,
                    MAGNITUDE_TICK_COLOR,
                );
            }

            // 3px peak-hold tick.
            if ch.peak_hold_db.is_finite() && ch.peak_hold_db > METER_MIN_DB {
                let hold_x = x_for_frac(db_to_meter_fraction(ch.peak_hold_db));
                let tick_left = (hold_x - INDICATOR_THICKNESS * 0.5)
                    .clamp(bar_left, (bar_right - INDICATOR_THICKNESS).max(bar_left));
                let hold_color = if !muted_palette && ch.peak_hold_db >= METER_MAX_DB {
                    Color32::WHITE
                } else {
                    match meter_zone_for_db(ch.peak_hold_db) {
                        MeterZone::Nominal => fg_nom,
                        MeterZone::Warning => fg_warn,
                        MeterZone::Error => fg_err,
                    }
                };
                painter.rect_filled(
                    Rect::from_min_max(
                        pos2(tick_left, y0),
                        pos2((tick_left + INDICATOR_THICKNESS).min(bar_right), y1),
                    ),
                    CornerRadius::ZERO,
                    hold_color,
                );
            }

            // Clip flash indicator at the 0 dB end (>= 0 dB or latched).
            let is_clipped = ch.clipped || ch.peak_db >= METER_MAX_DB;
            let clip_color = if is_clipped {
                if muted_palette { MUTED_FG_ERROR } else { fg_err }
            } else {
                bg_err.gamma_multiply(0.7)
            };
            painter.rect_filled(
                Rect::from_min_max(pos2(clip_left, y0), pos2(clip_right, y1)),
                CornerRadius::ZERO,
                clip_color,
            );
        }

        // Compact horizontal dB tick marks (-60 -55 -50 ... -5 0) and adaptive non-overlapping labels.
        let tick_y0 = rect.top() + bars_cross_span + 1.0;
        let tick_y1 = tick_y0 + 2.5;
        let label_y = tick_y1 + 0.5;
        let font = FontId::proportional(8.0);
        let visible_labels = horizontal_meter_scale_labels(bar_len);

        for &db_i in &HORIZONTAL_TICK_MARKS_DB {
            let x = x_for_frac(db_to_meter_fraction(db_i as f32));
            painter.line_segment(
                [pos2(x, tick_y0), pos2(x, tick_y1)],
                Stroke::new(1.0, scale_tick_color),
            );
        }

        for &db_i in visible_labels {
            let db = db_i as f32;
            let x = x_for_frac(db_to_meter_fraction(db));
            let align = if db_i == -60 {
                Align2::LEFT_TOP
            } else if db_i == 0 {
                Align2::RIGHT_TOP
            } else {
                Align2::CENTER_TOP
            };
            painter.text(
                pos2(x, label_y),
                align,
                static_db_tick_label(db_i),
                font.clone(),
                scale_label_color,
            );
        }
    }

    /// Zero-allocation static label lookup for standard OBS audio meter dB tick marks.
    #[inline]
    const fn static_db_tick_label(db: i32) -> &'static str {
        match db {
            -60 => "-60",
            -55 => "-55",
            -50 => "-50",
            -45 => "-45",
            -40 => "-40",
            -35 => "-35",
            -30 => "-30",
            -25 => "-25",
            -20 => "-20",
            -15 => "-15",
            -10 => "-10",
            -5 => "-5",
            0 => "0",
            _ => "",
        }
    }

    // Hover tooltip summarizing live peak / hold dB per channel.
    if response.hovered() {
        let lang = active_language(ui.ctx());
        let mut tip = String::new();
        for (i, ch) in channels.iter().enumerate() {
            if i > 0 {
                tip.push('\n');
            }
            let peak_s = if ch.peak_db.is_finite() {
                format!("{:.1} dB", ch.peak_db)
            } else {
                "-inf dB".to_owned()
            };
            let hold_s = if ch.peak_hold_db.is_finite() {
                format!("{:.1} dB", ch.peak_hold_db)
            } else {
                "-inf dB".to_owned()
            };
            let clip_tag = if ch.clipped || ch.peak_db >= METER_MAX_DB {
                lang.pick(" [CLIP]", " [削波]")
            } else {
                ""
            };
            if lang.is_zh() {
                tip.push_str(&format!(
                    "声道 {}：峰值 {peak_s} | 保持 {hold_s}{clip_tag}",
                    i + 1
                ));
            } else {
                tip.push_str(&format!(
                    "Ch {}: Peak {peak_s} | Hold {hold_s}{clip_tag}",
                    i + 1
                ));
            }
        }
        response.on_hover_text(tip);
    }
}

#[cfg(test)]
mod tests {
    use robs_core::types::{SourceCaps, SourceKind};

    use super::*;

    #[test]
    fn db_to_meter_fraction_exact_breakpoints_and_clamping() {
        assert_eq!(db_to_meter_fraction(-60.0), 0.0);
        assert!(
            (db_to_meter_fraction(-20.0) - (2.0 / 3.0)).abs() < 1e-6,
            "expected -20 dB -> 2/3, got {}",
            db_to_meter_fraction(-20.0)
        );
        assert!(
            (db_to_meter_fraction(-9.0) - (51.0 / 60.0)).abs() < 1e-6,
            "expected -9 dB -> 0.85, got {}",
            db_to_meter_fraction(-9.0)
        );
        assert_eq!(db_to_meter_fraction(0.0), 1.0);

        // Non-finite and out-of-range inputs clamp cleanly.
        assert_eq!(db_to_meter_fraction(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_meter_fraction(f32::NAN), 0.0);
        assert_eq!(db_to_meter_fraction(-120.0), 0.0);
        assert_eq!(db_to_meter_fraction(6.0), 1.0);
        assert_eq!(db_to_meter_fraction(f32::INFINITY), 1.0);
    }

    #[test]
    fn db_to_meter_fraction_is_strictly_monotonic_in_meter_range() {
        let mut prev = -1.0_f32;
        for step in 0..=120 {
            let db = METER_MIN_DB + (step as f32) * 0.5;
            let frac = db_to_meter_fraction(db);
            assert!(
                frac > prev,
                "meter fraction not strictly increasing at {db} dB: {frac} <= {prev}"
            );
            assert!((0.0..=1.0).contains(&frac));
            prev = frac;
        }
    }

    #[test]
    fn meter_zone_boundaries_match_obs_thresholds() {
        assert_eq!(meter_zone_for_db(-60.0), MeterZone::Nominal);
        assert_eq!(meter_zone_for_db(-20.01), MeterZone::Nominal);
        assert_eq!(meter_zone_for_db(-20.0), MeterZone::Warning);
        assert_eq!(meter_zone_for_db(-9.01), MeterZone::Warning);
        assert_eq!(meter_zone_for_db(-9.0), MeterZone::Error);
        assert_eq!(meter_zone_for_db(0.0), MeterZone::Error);
    }

    #[test]
    fn format_db_readout_handles_unity_silence_and_negative_zero() {
        assert_eq!(format_db_readout(1.0), "0.0 dB");
        assert_eq!(format_db_readout(0.0), "-inf dB");
        assert_eq!(format_db_readout(-0.5), "-inf dB");
        assert_eq!(format_db_readout(f32::NAN), "-inf dB");
        assert_eq!(format_db_readout(db_to_mul(-12.5)), "-12.5 dB");
        assert_eq!(format_db_readout(db_to_mul(-0.01)), "0.0 dB");
    }

    #[test]
    fn logarithmic_fader_slider_roundtrip_invariant() {
        for &db in &[-60.0_f32, -30.0, -20.0, -9.0, -3.0, 0.0] {
            let mul = db_to_mul(db);
            let def = FaderCurve::Logarithmic.mul_to_deflection(mul);
            let round_mul = FaderCurve::Logarithmic.deflection_to_mul(def);
            assert!(
                (mul_to_db(round_mul) - db).abs() < 1e-3,
                "log fader round-trip mismatch at {db} dB"
            );
        }
        assert_eq!(FaderCurve::Logarithmic.deflection_to_mul(0.0), 0.0);
        assert!((FaderCurve::Logarithmic.deflection_to_mul(1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn collect_mixer_entries_filters_audio_hidden_and_orders_pinned_first() {
        let video_only =
            SourceRecord::new("color_source", "BG", SourceKind::Input, SourceCaps::VIDEO);

        let mut mic =
            SourceRecord::new("wasapi_input", "Mic", SourceKind::Input, SourceCaps::AUDIO);
        mic.audio.mixers_mask = 0; // Unassigned

        let mut desktop = SourceRecord::new(
            "wasapi_output",
            "Desktop Audio",
            SourceKind::Input,
            SourceCaps::AUDIO,
        );
        desktop.audio.pinned_in_mixer = true;

        let mut hidden_music = SourceRecord::new(
            "ffmpeg_source",
            "BGM",
            SourceKind::Input,
            SourceCaps::VIDEO | SourceCaps::AUDIO,
        );
        hidden_music.audio.hidden_in_mixer = true;

        let mut pinned_hidden = SourceRecord::new(
            "wasapi_input",
            "Alerts",
            SourceKind::Input,
            SourceCaps::AUDIO,
        );
        pinned_hidden.audio.hidden_in_mixer = true;
        pinned_hidden.audio.pinned_in_mixer = true;

        let sources = vec![video_only, mic, desktop, hidden_music, pinned_hidden];

        // Hidden sources excluded by default; pinned appears before unpinned.
        let (visible, hidden_count) = collect_mixer_entries(&sources, false);
        assert_eq!(hidden_count, 2);
        let visible_names: Vec<&str> = visible.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(visible_names, vec!["Desktop Audio", "Mic"]);
        assert!(!visible[0].is_unassigned());
        assert!(visible[1].is_unassigned());

        // Revealing hidden sources keeps both pinned sources first in original order.
        let (all, hidden_count_all) = collect_mixer_entries(&sources, true);
        assert_eq!(hidden_count_all, 2);
        let all_names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(all_names, vec!["Desktop Audio", "Alerts", "Mic", "BGM"]);
    }

    #[test]
    fn vertical_meter_scale_labels_switches_between_sparse_and_full_at_threshold() {
        let sparse = [0.0, -12.0, -24.0, -36.0, -60.0];
        let full = [0.0, -6.0, -12.0, -24.0, -36.0, -48.0, -60.0];

        assert_eq!(vertical_meter_scale_labels(64.0), &sparse);
        assert_eq!(vertical_meter_scale_labels(90.0), &sparse);
        assert_eq!(vertical_meter_scale_labels(114.99), &sparse);
        assert_eq!(vertical_meter_scale_labels(f32::NAN), &sparse);

        assert_eq!(vertical_meter_scale_labels(115.0), &full);
        assert_eq!(vertical_meter_scale_labels(160.0), &full);
    }

    #[test]
    fn horizontal_meter_scale_labels_adapts_density_to_width() {
        assert_eq!(horizontal_meter_scale_labels(f32::NAN), &[-60, -20, 0]);
        assert_eq!(horizontal_meter_scale_labels(70.0), &[-60, -20, 0]);
        assert_eq!(horizontal_meter_scale_labels(120.0), &[-60, -40, -20, 0]);
        assert_eq!(
            horizontal_meter_scale_labels(200.0),
            &[-60, -50, -40, -30, -20, -10, 0]
        );
        assert_eq!(
            horizontal_meter_scale_labels(320.0),
            &[-60, -55, -50, -45, -40, -35, -30, -25, -20, -15, -10, -5, 0]
        );
    }

    #[test]
    fn monitoring_quick_toggle_cycles_all_three_modes() {
        let m0 = MonitoringType::None;
        let m1 = next_monitoring_type(m0);
        let m2 = next_monitoring_type(m1);
        let m3 = next_monitoring_type(m2);
        assert_eq!(m1, MonitoringType::MonitorOnly);
        assert_eq!(m2, MonitoringType::MonitorAndOutput);
        assert_eq!(m3, MonitoringType::None);
        assert_eq!(monitoring_label(m0), "Monitor Off");
        assert_eq!(monitoring_label(m1), "Monitor Only (mute output)");
        assert_eq!(monitoring_label(m2), "Monitor and Output");
    }

    #[test]
    fn resolve_meter_palette_respects_accessibility_and_mute_state() {
        let default_acc = AccessibilityConfig::default();
        let normal = resolve_meter_palette(&default_acc, false);
        assert_eq!(normal.bg_nom, GREEN_BG);
        assert_eq!(normal.fg_nom, GREEN);
        assert_eq!(normal.fg_err, RED);

        let cb = AccessibilityConfig::color_blind_preset();
        let cb_pal = resolve_meter_palette(&cb, false);
        assert_eq!(
            cb_pal.bg_nom,
            Color32::from_rgb(cb.mixer_green[0], cb.mixer_green[1], cb.mixer_green[2])
        );
        assert_eq!(
            cb_pal.fg_nom,
            Color32::from_rgb(
                cb.mixer_green_active[0],
                cb.mixer_green_active[1],
                cb.mixer_green_active[2]
            )
        );
        assert_eq!(
            cb_pal.fg_err,
            Color32::from_rgb(
                cb.mixer_red_active[0],
                cb.mixer_red_active[1],
                cb.mixer_red_active[2]
            )
        );

        // Non-default preset applies accessibility colors even when override_colors is false.
        let mut cb_preset_only = AccessibilityConfig::color_blind_preset();
        cb_preset_only.override_colors = false;
        let cb_preset_pal = resolve_meter_palette(&cb_preset_only, false);
        assert_eq!(cb_preset_pal, cb_pal);

        // Muted / inactive strips always render desaturated grey regardless of overrides.
        let muted_cb = resolve_meter_palette(&cb, true);
        assert_eq!(muted_cb.bg_nom, MUTED_BG_NOMINAL);
        assert_eq!(muted_cb.fg_nom, MUTED_FG_NOMINAL);
    }

    #[test]
    fn collect_mixer_entries_for_engine_matches_obs_32_visibility_rules() {
        use robs_core::ActiveTransition;

        let mut engine = StudioEngine::new_default();
        let main_scene_id = engine.collection.current_scene.expect("default scene");
        let brb_scene_id = engine.create_scene("BRB").expect("BRB scene");
        let nested_scene_id = engine.create_scene("Nested Audio").expect("Nested scene");

        // 1. Global audio channels: one explicitly tagged, one unreferenced legacy global.
        let global_desktop_id = engine
            .create_source(
                "audio_output_capture",
                "Desktop Audio",
                SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .unwrap();
        engine
            .get_source_mut(global_desktop_id)
            .unwrap()
            .settings
            .set_str("obs_global_channel", "DesktopAudioDevice1");

        let legacy_global_mic_id = engine
            .create_source(
                "audio_input_capture",
                "Legacy Global Mic",
                SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .unwrap();

        // 2. Active scene visible audio source vs hidden audio source.
        let visible_media_id = engine
            .create_source(
                "media_source",
                "Visible Video",
                SourceKind::Input,
                SourceCaps::VIDEO | SourceCaps::AUDIO,
            )
            .unwrap();
        engine
            .add_source_to_scene(main_scene_id, visible_media_id)
            .unwrap();

        let hidden_media_id = engine
            .create_source(
                "media_source",
                "Hidden Video",
                SourceKind::Input,
                SourceCaps::VIDEO | SourceCaps::AUDIO,
            )
            .unwrap();
        let hidden_item_id = engine
            .add_source_to_scene(main_scene_id, hidden_media_id)
            .unwrap();
        engine
            .set_item_visible(main_scene_id, hidden_item_id, false)
            .unwrap();

        // 3. Inactive scene audio source must NOT appear while BRB is not active.
        let brb_music_id = engine
            .create_source(
                "media_source",
                "BRB Music",
                SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .unwrap();
        engine
            .add_source_to_scene(brb_scene_id, brb_music_id)
            .unwrap();

        // 4. Visible `game_capture` with `capture_audio: true` MUST appear even without
        //    `SourceCaps::AUDIO` persisted on `caps`.
        let game_with_audio_id = engine
            .create_source(
                "game_capture",
                "Game With Audio",
                SourceKind::Input,
                SourceCaps::VIDEO,
            )
            .unwrap();
        engine
            .get_source_mut(game_with_audio_id)
            .unwrap()
            .settings
            .set_bool("capture_audio", true);
        engine
            .add_source_to_scene(main_scene_id, game_with_audio_id)
            .unwrap();

        let game_no_audio_id = engine
            .create_source(
                "game_capture",
                "Game Silent",
                SourceKind::Input,
                SourceCaps::VIDEO,
            )
            .unwrap();
        engine
            .add_source_to_scene(main_scene_id, game_no_audio_id)
            .unwrap();

        // 5. `browser_source`: only appears when `reroute_audio: true`, even if `SourceCaps::AUDIO`
        //    was set on `caps`.
        let browser_no_reroute_id = engine
            .create_source(
                "browser_source",
                "Browser Default",
                SourceKind::Input,
                SourceCaps::VIDEO | SourceCaps::AUDIO,
            )
            .unwrap();
        engine
            .add_source_to_scene(main_scene_id, browser_no_reroute_id)
            .unwrap();

        let browser_rerouted_id = engine
            .create_source(
                "browser_source",
                "Browser Alerts",
                SourceKind::Input,
                SourceCaps::VIDEO,
            )
            .unwrap();
        engine
            .get_source_mut(browser_rerouted_id)
            .unwrap()
            .settings
            .set_bool("reroute_audio", true);
        engine
            .add_source_to_scene(main_scene_id, browser_rerouted_id)
            .unwrap();

        // 6. Visible nested scene audio source MUST appear.
        let nested_audio_id = engine
            .create_source(
                "process_audio_capture",
                "Nested Discord",
                SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .unwrap();
        engine
            .add_source_to_scene(nested_scene_id, nested_audio_id)
            .unwrap();
        let nested_scene_source_id = SourceId::from_uuid(nested_scene_id.as_uuid());
        let mut nested_rec = SourceRecord::new(
            "scene",
            "Nested Audio",
            SourceKind::Scene,
            SourceCaps::VIDEO | SourceCaps::COMPOSITE,
        );
        nested_rec.id = nested_scene_source_id;
        engine.collection.sources.push(nested_rec);
        engine
            .add_source_to_scene(main_scene_id, nested_scene_source_id)
            .unwrap();

        let (entries, hidden_count) = collect_mixer_entries_for_engine(&engine, false);
        assert_eq!(hidden_count, 0);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"Desktop Audio"));
        assert!(names.contains(&"Legacy Global Mic"));
        assert!(names.contains(&"Visible Video"));
        assert!(names.contains(&"Game With Audio"));
        assert!(names.contains(&"Browser Alerts"));
        assert!(names.contains(&"Nested Discord"));

        assert!(!names.contains(&"Hidden Video"));
        assert!(!names.contains(&"BRB Music"));
        assert!(!names.contains(&"Game Silent"));
        assert!(!names.contains(&"Browser Default"));

        // 7. During an active transition Main -> BRB, BRB Music also becomes visible in mixer.
        let tr_id = engine
            .collection
            .current_transition
            .expect("default transition");
        engine.active_transition = Some(ActiveTransition::new_auto(
            tr_id,
            main_scene_id,
            brb_scene_id,
            300,
        ));
        let (tr_entries, _) = collect_mixer_entries_for_engine(&engine, false);
        let tr_names: Vec<&str> = tr_entries.iter().map(|e| e.name.as_str()).collect();
        assert!(tr_names.contains(&"BRB Music"));
        assert!(tr_names.contains(&"Visible Video"));
        assert!(tr_names.contains(&"Desktop Audio"));
        assert!(tr_names.contains(&"Legacy Global Mic"));
        assert!(!tr_names.contains(&"Browser Default"));
        assert!(!tr_names.contains(&"Hidden Video"));
        let _ = (
            global_desktop_id,
            legacy_global_mic_id,
            game_no_audio_id,
            browser_no_reroute_id,
        );
    }
}
