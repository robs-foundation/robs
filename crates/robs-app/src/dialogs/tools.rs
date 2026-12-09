//! Built-in OBS Studio 32.0.2 Tools dialogs, Multiview window, Missing Files inspector,
//! Log Viewer, and inline Profile / Scene Collection name prompt modal.
//!
//! Every resizable dialog uses the deterministic bounded layout pattern
//! (`egui::Panel::bottom(...).exact_size(dialog_footer_height(ui))` +
//! `egui::CentralPanel` + `egui::ScrollArea::auto_shrink([false, false])`) so windows
//! never auto-grow uncontrollably across frames.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, CornerRadius, Margin, RichText, Sense, Stroke, StrokeKind, Vec2};
use parking_lot::Mutex;
use robs_capture::CaptureKind;
use robs_core::{FpsType, OutputMode, ProfileConfig, ScaleType, SceneId, SourceId};
use robs_media::{
    BYTES_PER_TARGET_MB, ClipCompressionConfig, ClipCompressionResult, ClipCompressorJob,
    ClipFpsCap, ClipProbeInfo, ClipResolutionCap, DEFAULT_SIZE_SAFETY_FACTOR,
    compute_clip_compression_plan, default_compressed_clip_path, probe_clip,
};

use crate::dialogs::dialog_footer_height;
use crate::i18n::{active_language, tr, tr_clip_phase};
use crate::icons::{Icon, flat_icon_button};
use crate::menubar::{NAME_PROMPT_DATA_KEY, NamePromptKind, NamePromptState, open_folder_in_os};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{
    BG_BASE, BG_PREVIEW, GREEN, GREY5, PRIMARY, PRIMARY_LIGHTER, RED, TEXT, TEXT_MUTED, YELLOW,
};

// =============================================================================
// Formatting & Pure Calculation Helpers
// =============================================================================

/// Splits a total duration in seconds into `(hours, minutes, seconds)` clamped to `23:59:59`.
#[must_use]
pub fn hms_from_secs(total_secs: u32) -> (u32, u32, u32) {
    let clamped = total_secs.min(23 * 3600 + 59 * 60 + 59);
    let hours = clamped / 3600;
    let minutes = (clamped % 3600) / 60;
    let seconds = clamped % 60;
    (hours, minutes, seconds)
}

/// Combines `(hours, minutes, seconds)` into a total duration in seconds.
#[must_use]
pub fn secs_from_hms(hours: u32, minutes: u32, seconds: u32) -> u32 {
    hours
        .min(23)
        .saturating_mul(3600)
        .saturating_add(minutes.min(59).saturating_mul(60))
        .saturating_add(seconds.min(59))
}

/// Formats a floating-point remaining duration in seconds as `HH:MM:SS`.
#[must_use]
pub fn format_countdown_hms(remaining_secs: f64) -> String {
    let total = if remaining_secs.is_finite() && remaining_secs > 0.0 {
        remaining_secs.ceil() as u64
    } else {
        0
    };
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Computes a default `.mp4` output path for remuxing `input_path`.
///
/// If `input_path` already ends with `.mp4`, appends `-remuxed.mp4` to avoid overwriting
/// the source recording in place.
#[must_use]
pub fn default_remux_target_path(input_path: &Path) -> PathBuf {
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("recording");
    let is_mp4 = input_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    let file_name = if is_mp4 {
        format!("{stem}-remuxed.mp4")
    } else {
        format!("{stem}.mp4")
    };
    match input_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

/// Primary usage goal selected in Step 1 of the Auto-Configuration Wizard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoConfigGoal {
    /// Optimize for live streaming (recording secondary).
    #[default]
    Streaming,
    /// Optimize exclusively for local high-quality recording.
    Recording,
    /// Optimize for lightweight Virtual Camera output.
    VirtualCam,
}

/// Frame-rate preference selected in Step 2 of the Auto-Configuration Wizard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoConfigFpsPref {
    /// Prefer 60 FPS when resolution/bitrate allows, otherwise 30 FPS.
    #[default]
    Prefer60,
    /// Lock to 60 FPS.
    Fixed60,
    /// Lock to 30 FPS.
    Fixed30,
}

/// Transient multi-step state for the Auto-Configuration Wizard.
#[derive(Clone, Debug)]
pub struct AutoConfigWizardState {
    /// Current wizard step (`0` = Usage, `1` = Video Settings, `2` = Final Results).
    pub step: u8,
    /// User's primary usage goal.
    pub goal: AutoConfigGoal,
    /// Selected base canvas width in pixels.
    pub base_width: u32,
    /// Selected base canvas height in pixels.
    pub base_height: u32,
    /// Preferred frame-rate policy.
    pub fps_pref: AutoConfigFpsPref,
    /// Target streaming video bitrate tier in kbps.
    pub target_bitrate_kbps: u32,
    /// Prefer hardware encoder (`nvenc_h264`) over software `x264`.
    pub prefer_hardware_encoder: bool,
    /// Whether initial defaults were hydrated from the active profile.
    pub initialized: bool,
}

impl Default for AutoConfigWizardState {
    fn default() -> Self {
        Self {
            step: 0,
            goal: AutoConfigGoal::Streaming,
            base_width: 1920,
            base_height: 1080,
            fps_pref: AutoConfigFpsPref::Prefer60,
            target_bitrate_kbps: 6_000,
            prefer_hardware_encoder: true,
            initialized: false,
        }
    }
}

/// Computed optimal profile parameters produced by the Auto-Configuration Wizard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoConfigRecommendation {
    /// Base canvas width in pixels.
    pub base_width: u32,
    /// Base canvas height in pixels.
    pub base_height: u32,
    /// Scaled output width in pixels.
    pub output_width: u32,
    /// Scaled output height in pixels.
    pub output_height: u32,
    /// Output frame-rate numerator (`30` or `60`).
    pub fps_num: u32,
    /// Output frame-rate denominator (`1`).
    pub fps_den: u32,
    /// Recommended downscale resampling filter.
    pub scale_type: ScaleType,
    /// Recommended streaming video bitrate in kbps.
    pub video_bitrate_kbps: u32,
    /// Recommended audio bitrate in kbps.
    pub audio_bitrate_kbps: u32,
    /// Recommended video encoder identifier.
    pub video_encoder: &'static str,
    /// Recommended encoder speed/quality preset.
    pub encoder_preset: &'static str,
    /// Recommended Simple-mode recording quality label.
    pub recording_quality: &'static str,
    /// Recommended recording container format.
    pub recording_format: &'static str,
}

/// Computes deterministic OBS-style optimal profile settings from `wizard`.
#[must_use]
pub fn compute_auto_config_recommendation(
    wizard: &AutoConfigWizardState,
) -> AutoConfigRecommendation {
    let base_w = wizard.base_width.max(320);
    let base_h = wizard.base_height.max(240);

    let (output_w, output_h, fps_num, video_bitrate_kbps, recording_quality) = match wizard.goal {
        AutoConfigGoal::Streaming => {
            let br = wizard.target_bitrate_kbps.clamp(1500, 15_000);
            let (out_w, out_h) = if br >= 5_500 {
                (base_w.min(1920), base_h.min(1080))
            } else {
                (base_w.min(1280), base_h.min(720))
            };
            let fps = match wizard.fps_pref {
                AutoConfigFpsPref::Fixed60 => 60,
                AutoConfigFpsPref::Fixed30 => 30,
                AutoConfigFpsPref::Prefer60 => {
                    if br >= 4_500 {
                        60
                    } else {
                        30
                    }
                }
            };
            (out_w, out_h, fps, br, "Same as stream")
        }
        AutoConfigGoal::Recording => {
            let fps = match wizard.fps_pref {
                AutoConfigFpsPref::Fixed30 => 30,
                AutoConfigFpsPref::Prefer60 | AutoConfigFpsPref::Fixed60 => 60,
            };
            let br = if base_w >= 2560 { 24_000 } else { 16_000 };
            (base_w, base_h, fps, br, "High Quality, Medium File Size")
        }
        AutoConfigGoal::VirtualCam => {
            let fps = match wizard.fps_pref {
                AutoConfigFpsPref::Fixed60 => 60,
                AutoConfigFpsPref::Prefer60 | AutoConfigFpsPref::Fixed30 => 30,
            };
            (base_w.min(1920), base_h.min(1080), fps, 4_000, "Same as stream")
        }
    };

    let (video_encoder, encoder_preset) = if wizard.prefer_hardware_encoder {
        ("nvenc_h264", "p5")
    } else {
        ("x264", "veryfast")
    };

    let scale_type = if output_w != base_w || output_h != base_h {
        ScaleType::Lanczos
    } else {
        ScaleType::Bicubic
    };

    AutoConfigRecommendation {
        base_width: base_w,
        base_height: base_h,
        output_width: output_w,
        output_height: output_h,
        fps_num,
        fps_den: 1,
        scale_type,
        video_bitrate_kbps,
        audio_bitrate_kbps: 160,
        video_encoder,
        encoder_preset,
        recording_quality,
        recording_format: "hybrid_mp4",
    }
}

/// Applies an [`AutoConfigRecommendation`] onto `profile`.
pub fn apply_auto_config_to_profile(
    profile: &mut ProfileConfig,
    rec: &AutoConfigRecommendation,
) {
    profile.video.base_width = rec.base_width;
    profile.video.base_height = rec.base_height;
    profile.video.output_width = rec.output_width;
    profile.video.output_height = rec.output_height;
    profile.video.fps_type = FpsType::Common;
    profile.video.fps_num = rec.fps_num;
    profile.video.fps_den = rec.fps_den;
    profile.video.scale_type = rec.scale_type;

    profile.output_mode = OutputMode::Simple;
    profile.simple_output.video_bitrate_kbps = rec.video_bitrate_kbps;
    profile.simple_output.audio_bitrate_kbps = rec.audio_bitrate_kbps;
    profile.simple_output.video_encoder = rec.video_encoder.to_owned();
    profile.simple_output.encoder_preset = rec.encoder_preset.to_owned();
    profile.simple_output.recording_quality = rec.recording_quality.to_owned();
    profile.simple_output.recording_format = rec.recording_format.to_owned();

    profile.advanced_output.bitrate_kbps = rec.video_bitrate_kbps;
    profile.advanced_output.preset = rec.encoder_preset.to_owned();
}

// =============================================================================
// 1. Inline Profile / Scene Collection Name Prompt Modal
// =============================================================================

/// Renders the inline compact Profile / Scene Collection New, Duplicate, or Rename modal
/// whenever one has been requested via [`crate::menubar::open_name_prompt`].
pub fn render_name_prompt_modal(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let key = egui::Id::unique(NAME_PROMPT_DATA_KEY);
    let maybe_state = ctx.data(|d| d.get_temp::<Option<NamePromptState>>(key)).flatten();
    let Some(mut state) = maybe_state else {
        return;
    };

    let lang = active_language(ctx);
    let mut open = true;
    let mut confirmed = false;
    let mut cancelled = false;
    let trimmed = state.draft_name.trim().to_owned();
    let can_confirm = !trimmed.is_empty();

    egui::Window::new(tr(lang, state.kind.title()))
        .id(egui::Id::unique("robs_name_prompt_window"))
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .constrain(true)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(380.0, 148.0))
        .show(ctx, |ui| {
            ui.label(tr(lang, state.kind.prompt_label()));
            ui.add_space(4.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut state.draft_name)
                    .desired_width(f32::INFINITY)
                    .hint_text(tr(lang, "Enter name...")),
            );
            if state.needs_focus {
                resp.request_focus();
                state.needs_focus = false;
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && can_confirm {
                confirmed = true;
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancelled = true;
            }

            if let Some(err) = &state.error {
                ui.label(RichText::new(err).small().color(RED));
            } else if trimmed.is_empty() {
                ui.label(
                    RichText::new(tr(lang, "Name cannot be empty."))
                        .small()
                        .color(TEXT_MUTED),
                );
            } else {
                ui.add_space(16.0);
            }

            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr(lang, "Cancel")).clicked() {
                    cancelled = true;
                }
                let ok_btn =
                    egui::Button::new(RichText::new(tr(lang, "OK")).strong()).fill(PRIMARY);
                if ui.add_enabled(can_confirm, ok_btn).clicked() {
                    confirmed = true;
                }
            });
        });

    if confirmed && can_confirm {
        let result = match state.kind {
            NamePromptKind::NewProfile => runtime.create_profile(&trimmed, false),
            NamePromptKind::DuplicateProfile => runtime.create_profile(&trimmed, true),
            NamePromptKind::RenameProfile => runtime.rename_current_profile(&trimmed),
            NamePromptKind::NewCollection => runtime.create_scene_collection(&trimmed, false),
            NamePromptKind::DuplicateCollection => runtime.create_scene_collection(&trimmed, true),
            NamePromptKind::RenameCollection => runtime.rename_current_collection(&trimmed),
        };
        match result {
            Ok(()) => {
                let status = if lang.is_zh() {
                    match state.kind {
                        NamePromptKind::NewProfile => format!("已创建配置文件“{trimmed}”"),
                        NamePromptKind::DuplicateProfile => {
                            format!("已复制配置文件为“{trimmed}”")
                        }
                        NamePromptKind::RenameProfile => {
                            format!("已将配置文件重命名为“{trimmed}”")
                        }
                        NamePromptKind::NewCollection => format!("已创建场景集合“{trimmed}”"),
                        NamePromptKind::DuplicateCollection => {
                            format!("已复制场景集合为“{trimmed}”")
                        }
                        NamePromptKind::RenameCollection => {
                            format!("已将场景集合重命名为“{trimmed}”")
                        }
                    }
                } else {
                    match state.kind {
                        NamePromptKind::NewProfile => format!("Created profile '{trimmed}'"),
                        NamePromptKind::DuplicateProfile => {
                            format!("Duplicated profile as '{trimmed}'")
                        }
                        NamePromptKind::RenameProfile => format!("Renamed profile to '{trimmed}'"),
                        NamePromptKind::NewCollection => {
                            format!("Created scene collection '{trimmed}'")
                        }
                        NamePromptKind::DuplicateCollection => {
                            format!("Duplicated scene collection as '{trimmed}'")
                        }
                        NamePromptKind::RenameCollection => {
                            format!("Renamed scene collection to '{trimmed}'")
                        }
                    }
                };
                ui_state.set_status(status);
                ctx.data_mut(|d| d.insert_temp::<Option<NamePromptState>>(key, None));
            }
            Err(err) => {
                state.error = Some(err);
                ctx.data_mut(|d| d.insert_temp(key, Some(state)));
            }
        }
    } else if !open || cancelled {
        ctx.data_mut(|d| d.insert_temp::<Option<NamePromptState>>(key, None));
    } else {
        ctx.data_mut(|d| d.insert_temp(key, Some(state)));
    }
}

// =============================================================================
// 2. Remux Recordings Dialog (`File -> Remux Recordings...`)
// =============================================================================

#[derive(Clone, Debug, Default)]
struct RemuxDialogState {
    source_path: String,
    target_path: String,
    status: Option<(bool, String)>,
}

/// Renders the OBS-compatible Remux Recordings dialog (`ui_state.show_remux`).
pub fn render_remux_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let state_id = egui::Id::unique("robs_remux_dialog_state");
    let mut state = ctx.data_mut(|d| d.get_temp_mut_or_default::<RemuxDialogState>(state_id).clone());

    let lang = active_language(ctx);
    let mut open = ui_state.show_remux;
    let mut close_clicked = false;
    let mut run_remux = false;

    let can_remux = !state.source_path.trim().is_empty() && !state.target_path.trim().is_empty();

    egui::Window::new(tr(lang, "Remux Recordings"))
        .id(egui::Id::unique("robs_remux_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(620.0, 290.0))
        .min_size(Vec2::new(480.0, 240.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_remux_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let remux_btn = egui::Button::new(RichText::new(tr(lang, "Remux")).strong())
                            .fill(PRIMARY);
                        if ui.add_enabled(can_remux, remux_btn).clicked() {
                            run_remux = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_remux_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tr(
                                    lang,
                                    "Remux recorded FLV, MKV, MOV, or fragmented MP4 files into a standard MP4 container without re-encoding.",
                                ))
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(10.0);

                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                egui::Grid::new("robs_remux_grid")
                                    .num_columns(3)
                                    .spacing([8.0, 8.0])
                                    .show(ui, |ui| {
                                        let edit_w = (ui.available_width() - 210.0).max(180.0);
                                        ui.label(tr(lang, "OBS Recording:"));
                                        let src_changed = ui
                                            .add(
                                                egui::TextEdit::singleline(&mut state.source_path)
                                                    .desired_width(edit_w)
                                                    .hint_text(tr(
                                                        lang,
                                                        "Select source recording file...",
                                                    )),
                                            )
                                            .changed();
                                        if ui.button(tr(lang, "Browse...")).clicked() {
                                            let rec_dir = runtime.recordings_dir();
                                            let mut dlg = rfd::FileDialog::new().add_filter(
                                                tr(lang, "Recordings"),
                                                &["flv", "mkv", "ts", "mov", "mp4"],
                                            );
                                            if rec_dir.is_dir() {
                                                dlg = dlg.set_directory(&rec_dir);
                                            }
                                            if let Some(path) = dlg.pick_file() {
                                                state.target_path = default_remux_target_path(&path)
                                                    .display()
                                                    .to_string();
                                                state.source_path = path.display().to_string();
                                                state.status = None;
                                            }
                                        }
                                        if src_changed && state.target_path.trim().is_empty() {
                                            let p = Path::new(state.source_path.trim());
                                            if !state.source_path.trim().is_empty() {
                                                state.target_path = default_remux_target_path(p)
                                                    .display()
                                                    .to_string();
                                            }
                                        }
                                        ui.end_row();

                                        ui.label(tr(lang, "Target File:"));
                                        ui.add(
                                            egui::TextEdit::singleline(&mut state.target_path)
                                                .desired_width(edit_w)
                                                .hint_text(tr(lang, "Output .mp4 path...")),
                                        );
                                        if ui.button(tr(lang, "Browse...")).clicked() {
                                            let rec_dir = runtime.recordings_dir();
                                            let mut dlg = rfd::FileDialog::new()
                                                .add_filter(tr(lang, "MP4 Video"), &["mp4"]);
                                            if rec_dir.is_dir() {
                                                dlg = dlg.set_directory(&rec_dir);
                                            }
                                            if let Some(path) = dlg.save_file() {
                                                state.target_path = path.display().to_string();
                                            }
                                        }
                                        ui.end_row();
                                    });
                            });

                            if let Some((ok, msg)) = &state.status {
                                ui.add_space(10.0);
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    let color = if *ok { GREEN } else { RED };
                                    ui.label(RichText::new(msg).color(color));
                                });
                            }
                        });
                });
        });

    if run_remux {
        let src = PathBuf::from(state.source_path.trim());
        let dst = PathBuf::from(state.target_path.trim());
        match runtime.remux_recording_to_mp4(&src, &dst) {
            Ok(summary) => {
                ui_state.set_status(summary.clone());
                state.status = Some((true, summary));
            }
            Err(err) => {
                ui_state.set_status(if lang.is_zh() {
                    format!("封装失败：{err}")
                } else {
                    format!("Remux failed: {err}")
                });
                state.status = Some((false, err));
            }
        }
    }

    if !open || close_clicked {
        ui_state.show_remux = false;
    }

    ctx.data_mut(|d| d.insert_temp(state_id, state));
}

// =============================================================================
// 2b. Clip Compressor Dialog (`Tools/File -> Compress Clip to Target Size...`)
// =============================================================================

/// Quick target-size presets in MB (`8 MB`, `10 MB` Discord, `20 MB`, `25 MB`, `50 MB`, `100 MB`).
const CLIP_SIZE_PRESETS_MB: &[(u32, &str)] = &[
    (8, "8 MB"),
    (10, "10 MB (Discord)"),
    (20, "20 MB"),
    (25, "25 MB"),
    (50, "50 MB"),
    (100, "100 MB"),
];

#[derive(Clone)]
struct ClipCompressorUiState {
    initialized: bool,
    source_path: String,
    target_path: String,
    target_size_mb: u32,
    resolution_cap: ClipResolutionCap,
    fps_cap: ClipFpsCap,
    force_reencode: bool,
    probed_path: String,
    probe_result: Option<Result<ClipProbeInfo, String>>,
    active_job: Option<Arc<Mutex<ClipCompressorJob>>>,
    last_result: Option<Result<ClipCompressionResult, String>>,
}

impl Default for ClipCompressorUiState {
    fn default() -> Self {
        Self {
            initialized: false,
            source_path: String::new(),
            target_path: String::new(),
            target_size_mb: 20,
            resolution_cap: ClipResolutionCap::Auto,
            fps_cap: ClipFpsCap::Auto,
            force_reencode: false,
            probed_path: String::new(),
            probe_result: None,
            active_job: None,
            last_result: None,
        }
    }
}

/// Renders the optional **Compress Clip to Target Size** tool (`ui_state.show_clip_compressor`).
///
/// Lets the user pick any recorded clip (or jump straight to their latest recording/replay),
/// choose a target size ceiling (e.g. `10 MB` or `20 MB`), preview the exact bitrate/resolution
/// plan, and run hardware-accelerated background compression without blocking the Studio UI.
pub fn render_clip_compressor_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let state_id = egui::Id::unique("robs_clip_compressor_state");
    let mut state = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<ClipCompressorUiState>(state_id)
            .clone()
    });

    if !state.initialized {
        state.initialized = true;
        let saved_target = runtime
            .engine
            .read()
            .global
            .clip_compress_target_mb
            .clamp(1, 2000);
        state.target_size_mb = saved_target;
    }

    let lang = active_language(ctx);
    // Poll active background compression job without blocking UI.
    let mut running_progress: Option<(f32, String)> = None;
    if let Some(job_arc) = state.active_job.clone() {
        let mut job = job_arc.lock();
        if let Some(result) = job.try_take_result() {
            drop(job);
            state.active_job = None;
            match &result {
                Ok(done) => {
                    let in_mb = done.input_bytes as f64 / BYTES_PER_TARGET_MB;
                    let out_mb = done.output_bytes as f64 / BYTES_PER_TARGET_MB;
                    ui_state.set_status(if lang.is_zh() {
                        format!(
                            "已压缩片段：{in_mb:.1} MB -> {out_mb:.1} MB ({})",
                            done.output_path.display()
                        )
                    } else {
                        format!(
                            "Compressed clip: {:.1} MB -> {:.1} MB ({})",
                            in_mb,
                            out_mb,
                            done.output_path.display()
                        )
                    });
                }
                Err(err) => {
                    ui_state.set_status(if lang.is_zh() {
                        format!("片段压缩失败：{err}")
                    } else {
                        format!("Clip compression failed: {err}")
                    });
                }
            }
            state.last_result = Some(result);
        } else {
            running_progress = Some((job.progress(), job.phase()));
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    // Refresh clip probe automatically whenever source_path changes to a valid existing file.
    let trimmed_src = state.source_path.trim().to_owned();
    if trimmed_src != state.probed_path {
        state.probed_path = trimmed_src.clone();
        state.probe_result = if trimmed_src.is_empty() {
            None
        } else {
            Some(probe_clip(Path::new(&trimmed_src)))
        };
    }

    let is_running = running_progress.is_some();
    let mut auto_compress_replay = runtime.engine.read().global.auto_compress_replay_clips;
    let initial_auto_compress = auto_compress_replay;
    let initial_target_mb = state.target_size_mb;

    let mut open = ui_state.show_clip_compressor;
    let mut close_clicked = false;
    let mut start_compress = false;
    let mut cancel_compress = false;
    let mut open_out_folder: Option<PathBuf> = None;
    let mut copy_out_path: Option<String> = None;

    let can_compress = !is_running
        && !state.source_path.trim().is_empty()
        && !state.target_path.trim().is_empty();

    egui::Window::new(tr(lang, "Compress Clip to Target Size"))
        .id(egui::Id::unique("robs_clip_compressor_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(660.0, 480.0))
        .min_size(Vec2::new(540.0, 400.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_clip_compressor_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        if is_running {
                            let cancel_btn = egui::Button::new(
                                RichText::new(tr(lang, "Cancel Compression")).strong(),
                            )
                            .fill(RED);
                            if ui.add(cancel_btn).clicked() {
                                cancel_compress = true;
                            }
                        } else {
                            let btn_text = if lang.is_zh() {
                                format!("压缩至 {} MB 以下", state.target_size_mb)
                            } else {
                                format!("Compress Under {} MB", state.target_size_mb)
                            };
                            let compress_btn =
                                egui::Button::new(RichText::new(btn_text).strong()).fill(PRIMARY);
                            if ui.add_enabled(can_compress, compress_btn).clicked() {
                                start_compress = true;
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_clip_compressor_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tr(
                                    lang,
                                    "Shrink any recorded clip to fit strictly under a target file size (for example 10 MB or 20 MB for Discord) using GPU-accelerated H.264/AAC encoding.",
                                ))
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(8.0);

                            // Card 1: Source & Target Paths
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                egui::Grid::new("robs_clip_compressor_paths")
                                    .num_columns(3)
                                    .spacing([8.0, 8.0])
                                    .show(ui, |ui| {
                                        let edit_w = (ui.available_width() - 255.0).max(160.0);
                                        ui.label(tr(lang, "Source Clip:"));
                                        let src_changed = ui
                                            .add_enabled(
                                                !is_running,
                                                egui::TextEdit::singleline(&mut state.source_path)
                                                    .desired_width(edit_w)
                                                    .hint_text(tr(
                                                        lang,
                                                        "Select a recorded video clip...",
                                                    )),
                                            )
                                            .changed();
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add_enabled(
                                                    !is_running,
                                                    egui::Button::new(tr(lang, "Browse...")),
                                                )
                                                .clicked()
                                            {
                                                let rec_dir = runtime.recordings_dir();
                                                let mut dlg = rfd::FileDialog::new().add_filter(
                                                    tr(lang, "Video Clips"),
                                                    &[
                                                        "mp4", "mov", "mkv", "flv", "avi", "wmv",
                                                        "webm", "ts",
                                                    ],
                                                );
                                                if rec_dir.is_dir() {
                                                    dlg = dlg.set_directory(&rec_dir);
                                                }
                                                if let Some(path) = dlg.pick_file() {
                                                    state.target_path =
                                                        default_compressed_clip_path(
                                                            &path,
                                                            f64::from(state.target_size_mb),
                                                        )
                                                        .display()
                                                        .to_string();
                                                    state.source_path = path.display().to_string();
                                                    state.last_result = None;
                                                }
                                            }
                                            if ui
                                                .add_enabled(
                                                    !is_running,
                                                    egui::Button::new(tr(lang, "Latest Clip")),
                                                )
                                                .on_hover_text(tr(
                                                    lang,
                                                    "Select the most recent video in your recordings folder",
                                                ))
                                                .clicked()
                                            {
                                                if let Some(latest) =
                                                    runtime.latest_recording_file()
                                                {
                                                    state.target_path =
                                                        default_compressed_clip_path(
                                                            &latest,
                                                            f64::from(state.target_size_mb),
                                                        )
                                                        .display()
                                                        .to_string();
                                                    state.source_path =
                                                        latest.display().to_string();
                                                    state.last_result = None;
                                                } else {
                                                    ui_state.set_status(tr(
                                                        lang,
                                                        "No video clips found in recordings folder",
                                                    ));
                                                }
                                            }
                                        });
                                        if src_changed && !state.source_path.trim().is_empty() {
                                            let p = Path::new(state.source_path.trim());
                                            state.target_path = default_compressed_clip_path(
                                                p,
                                                f64::from(state.target_size_mb),
                                            )
                                            .display()
                                            .to_string();
                                            state.last_result = None;
                                        }
                                        ui.end_row();

                                        ui.label(tr(lang, "Output MP4:"));
                                        ui.add_enabled(
                                            !is_running,
                                            egui::TextEdit::singleline(&mut state.target_path)
                                                .desired_width(edit_w)
                                                .hint_text(tr(
                                                    lang,
                                                    "Compressed output .mp4 path...",
                                                )),
                                        );
                                        if ui
                                            .add_enabled(
                                                !is_running,
                                                egui::Button::new(tr(lang, "Browse...")),
                                            )
                                            .clicked()
                                        {
                                            let rec_dir = runtime.recordings_dir();
                                            let mut dlg = rfd::FileDialog::new()
                                                .add_filter(tr(lang, "MP4 Video"), &["mp4"]);
                                            if rec_dir.is_dir() {
                                                dlg = dlg.set_directory(&rec_dir);
                                            }
                                            if let Some(path) = dlg.save_file() {
                                                state.target_path = path.display().to_string();
                                            }
                                        }
                                        ui.end_row();
                                    });
                            });

                            ui.add_space(8.0);

                            // Card 2: Target File Size & Quality Options
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(
                                    RichText::new(tr(lang, "Target Size & Quality")).strong(),
                                );
                                ui.add_space(4.0);

                                let mut target_changed = false;
                                ui.add_enabled_ui(!is_running, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(tr(lang, "Presets:"));
                                        for &(mb, label) in CLIP_SIZE_PRESETS_MB {
                                            let selected = state.target_size_mb == mb;
                                            let mut btn =
                                                egui::Button::selectable(selected, tr(lang, label));
                                            if selected {
                                                btn = btn.fill(PRIMARY);
                                            }
                                            if ui.add(btn).clicked() {
                                                state.target_size_mb = mb;
                                                target_changed = true;
                                            }
                                        }
                                    });

                                    ui.add_space(6.0);
                                    egui::Grid::new("robs_clip_compressor_opts")
                                        .num_columns(2)
                                        .spacing([12.0, 6.0])
                                        .show(ui, |ui| {
                                            ui.label(tr(lang, "Max Output Size:"));
                                            let drag_resp = ui.add(
                                                egui::DragValue::new(&mut state.target_size_mb)
                                                    .speed(1)
                                                    .range(1..=2000)
                                                    .suffix(" MB"),
                                            );
                                            if drag_resp.changed() {
                                                target_changed = true;
                                            }
                                            ui.end_row();

                                            ui.label(tr(lang, "Resolution Cap:"));
                                            egui::ComboBox::from_id_salt("clip_comp_res_cap")
                                                .selected_text(tr(lang, state.resolution_cap.label()))
                                                .width(200.0)
                                                .show_ui(ui, |ui| {
                                                    for opt in ClipResolutionCap::ALL {
                                                        ui.selectable_value(
                                                            &mut state.resolution_cap,
                                                            opt,
                                                            tr(lang, opt.label()),
                                                        );
                                                    }
                                                });
                                            ui.end_row();

                                            ui.label(tr(lang, "Frame Rate Cap:"));
                                            egui::ComboBox::from_id_salt("clip_comp_fps_cap")
                                                .selected_text(tr(lang, state.fps_cap.label()))
                                                .width(200.0)
                                                .show_ui(ui, |ui| {
                                                    for opt in ClipFpsCap::ALL {
                                                        ui.selectable_value(
                                                            &mut state.fps_cap,
                                                            opt,
                                                            tr(lang, opt.label()),
                                                        );
                                                    }
                                                });
                                            ui.end_row();
                                        });

                                    ui.add_space(4.0);
                                    ui.checkbox(
                                        &mut state.force_reencode,
                                        tr(
                                            lang,
                                            "Force re-encode even if the clip is already under the target size",
                                        ),
                                    );
                                    ui.checkbox(
                                        &mut auto_compress_replay,
                                        if lang.is_zh() {
                                            format!(
                                                "自动将保存的回放缓存片段压缩至 {} MB 以下（可选）",
                                                state.target_size_mb
                                            )
                                        } else {
                                            format!(
                                                "Automatically compress saved Replay Buffer clips under {} MB (optional)",
                                                state.target_size_mb
                                            )
                                        },
                                    );
                                });

                                if target_changed && !state.source_path.trim().is_empty() {
                                    let p = Path::new(state.source_path.trim());
                                    state.target_path = default_compressed_clip_path(
                                        p,
                                        f64::from(state.target_size_mb),
                                    )
                                    .display()
                                    .to_string();
                                }
                            });

                            // Card 3: Live Probe & Calculated Bitrate Plan
                            if let Some(probe_res) = &state.probe_result {
                                ui.add_space(8.0);
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    match probe_res {
                                        Ok(probe) => {
                                            let plan = compute_clip_compression_plan(
                                                probe,
                                                f64::from(state.target_size_mb),
                                                state.resolution_cap,
                                                state.fps_cap,
                                                DEFAULT_SIZE_SAFETY_FACTOR,
                                            );
                                            let orig_mb =
                                                probe.file_size_bytes as f64 / BYTES_PER_TARGET_MB;
                                            let clip_summary = if lang.is_zh() {
                                                format!(
                                                    "片段：{:.1} MB  |  {}  |  {}x{} @ {} fps  |  音频：{}",
                                                    orig_mb,
                                                    format_countdown_hms(probe.duration_secs),
                                                    probe.width,
                                                    probe.height,
                                                    probe.fps,
                                                    if probe.has_audio { "有" } else { "无" }
                                                )
                                            } else {
                                                format!(
                                                    "Clip: {:.1} MB  |  {}  |  {}x{} @ {} fps  |  Audio: {}",
                                                    orig_mb,
                                                    format_countdown_hms(probe.duration_secs),
                                                    probe.width,
                                                    probe.height,
                                                    probe.fps,
                                                    if probe.has_audio { "Yes" } else { "None" }
                                                )
                                            };
                                            ui.label(RichText::new(clip_summary).strong());
                                            if plan.already_under_target && !state.force_reencode {
                                                ui.label(
                                                    RichText::new(if lang.is_zh() {
                                                        format!(
                                                            "已小于 {} MB（当前 {:.1} MB）。点击压缩可直接复制，或勾选“强制重新编码”。",
                                                            state.target_size_mb, orig_mb
                                                        )
                                                    } else {
                                                        format!(
                                                            "Already under {} MB ({:.1} MB). Click Compress to copy directly or check 'Force re-encode'.",
                                                            state.target_size_mb, orig_mb
                                                        )
                                                    })
                                                    .color(GREEN),
                                                );
                                            } else {
                                                let audio_str = if plan.audio_bitrate_bps > 0 {
                                                    format!("{} kbps AAC", plan.audio_bitrate_bps / 1000)
                                                } else {
                                                    tr(lang, "No audio").to_owned()
                                                };
                                                let plan_text = if lang.is_zh() {
                                                    format!(
                                                        "方案：{}x{} @ {} fps  |  视频：{} kbps H.264  |  音频：{}  |  目标预算：{:.1} MB",
                                                        plan.output_width,
                                                        plan.output_height,
                                                        plan.output_fps,
                                                        plan.video_bitrate_bps / 1000,
                                                        audio_str,
                                                        plan.effective_budget_bytes as f64
                                                            / BYTES_PER_TARGET_MB
                                                    )
                                                } else {
                                                    format!(
                                                        "Plan: {}x{} @ {} fps  |  Video: {} kbps H.264  |  Audio: {}  |  Target budget: {:.1} MB",
                                                        plan.output_width,
                                                        plan.output_height,
                                                        plan.output_fps,
                                                        plan.video_bitrate_bps / 1000,
                                                        audio_str,
                                                        plan.effective_budget_bytes as f64
                                                            / BYTES_PER_TARGET_MB
                                                    )
                                                };
                                                ui.label(
                                                    RichText::new(plan_text).color(PRIMARY_LIGHTER),
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            ui.label(
                                                RichText::new(if lang.is_zh() {
                                                    format!("片段探测警告：{err}")
                                                } else {
                                                    format!("Clip probe warning: {err}")
                                                })
                                                .color(YELLOW),
                                            );
                                        }
                                    }
                                });
                            }

                            // Active progress bar
                            if let Some((progress, phase_text)) = &running_progress {
                                ui.add_space(8.0);
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    ui.label(
                                        RichText::new(tr_clip_phase(lang, phase_text)).strong(),
                                    );
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::ProgressBar::new(*progress)
                                            .show_percentage()
                                            .animate(true),
                                    );
                                });
                            }

                            // Result card
                            if let Some(res) = &state.last_result {
                                ui.add_space(8.0);
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    match res {
                                        Ok(done) => {
                                            let in_mb =
                                                done.input_bytes as f64 / BYTES_PER_TARGET_MB;
                                            let out_mb =
                                                done.output_bytes as f64 / BYTES_PER_TARGET_MB;
                                            let target_mb =
                                                done.target_bytes as f64 / BYTES_PER_TARGET_MB;
                                            let done_text = if lang.is_zh() {
                                                format!(
                                                    "已压缩 {in_mb:.1} MB -> {out_mb:.1} MB（上限 {target_mb:.0} MB），后端 {} [{}x{} @ {} fps]",
                                                    done.backend,
                                                    done.output_dimensions.0,
                                                    done.output_dimensions.1,
                                                    done.output_fps
                                                )
                                            } else {
                                                format!(
                                                    "Compressed {:.1} MB -> {:.1} MB (limit {:.0} MB) via {} [{}x{} @ {} fps]",
                                                    in_mb,
                                                    out_mb,
                                                    target_mb,
                                                    done.backend,
                                                    done.output_dimensions.0,
                                                    done.output_dimensions.1,
                                                    done.output_fps
                                                )
                                            };
                                            ui.label(
                                                RichText::new(done_text).color(GREEN).strong(),
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                if ui.button(tr(lang, "Open Folder")).clicked() {
                                                    if let Some(parent) = done.output_path.parent()
                                                    {
                                                        open_out_folder =
                                                            Some(parent.to_path_buf());
                                                    }
                                                }
                                                if ui.button(tr(lang, "Copy Output Path")).clicked()
                                                {
                                                    copy_out_path = Some(
                                                        done.output_path.display().to_string(),
                                                    );
                                                }
                                            });
                                        }
                                        Err(err) => {
                                            ui.label(
                                                RichText::new(if lang.is_zh() {
                                                    format!("压缩错误：{err}")
                                                } else {
                                                    format!("Compression error: {err}")
                                                })
                                                .color(RED),
                                            );
                                        }
                                    }
                                });
                            }
                        });
                });
        });

    if auto_compress_replay != initial_auto_compress || state.target_size_mb != initial_target_mb {
        {
            let mut eng = runtime.engine.write();
            eng.global.auto_compress_replay_clips = auto_compress_replay;
            eng.global.clip_compress_target_mb = state.target_size_mb;
        }
        let _ = runtime.save_all();
    }

    if cancel_compress {
        if let Some(job_arc) = &state.active_job {
            job_arc.lock().cancel();
        }
    }

    if start_compress {
        let cfg = ClipCompressionConfig {
            input_path: PathBuf::from(state.source_path.trim()),
            output_path: PathBuf::from(state.target_path.trim()),
            target_size_mb: f64::from(state.target_size_mb),
            resolution_cap: state.resolution_cap,
            fps_cap: state.fps_cap,
            force_reencode_if_already_under: state.force_reencode,
        };
        state.last_result = None;
        match ClipCompressorJob::start(cfg) {
            Ok(job) => {
                state.active_job = Some(Arc::new(Mutex::new(job)));
                ctx.request_repaint();
            }
            Err(err) => {
                state.last_result = Some(Err(err.clone()));
                ui_state.set_status(if lang.is_zh() {
                    format!("片段压缩错误：{err}")
                } else {
                    format!("Clip compression error: {err}")
                });
            }
        }
    }

    if let Some(folder) = open_out_folder {
        let _ = open_folder_in_os(&folder);
    }
    if let Some(path_str) = copy_out_path {
        ctx.copy_text(path_str);
        ui_state.set_status(tr(lang, "Compressed clip path copied to clipboard"));
    }

    if !open || close_clicked {
        ui_state.show_clip_compressor = false;
    }

    ctx.data_mut(|d| d.insert_temp(state_id, state));
}

// =============================================================================
// 3. Output Timer Dialog (`Tools -> Output Timer...`)
// =============================================================================

/// Renders the OBS-compatible Output Timer dialog (`ui_state.show_output_timer`).
pub fn render_output_timer_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (is_streaming, is_recording, is_rec_paused) = {
        let eng = runtime.engine.read();
        (eng.streaming, eng.recording, eng.recording_paused)
    };

    let lang = active_language(ctx);
    let mut open = ui_state.show_output_timer;
    let mut close_clicked = false;

    egui::Window::new(tr(lang, "Output Timer"))
        .id(egui::Id::unique("robs_output_timer_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(490.0, 360.0))
        .min_size(Vec2::new(430.0, 310.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_output_timer_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let summary = match (
                            ui_state.output_timer.stream_remaining_secs,
                            ui_state.output_timer.record_remaining_secs,
                        ) {
                            (Some(_), Some(_)) => tr(lang, "Streaming & Recording timers active"),
                            (Some(_), None) => tr(lang, "Streaming timer active"),
                            (None, Some(_)) => tr(lang, "Recording timer active"),
                            (None, None) => tr(lang, "No active timers"),
                        };
                        ui.label(RichText::new(summary).small().color(TEXT_MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_output_timer_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Streaming Timer Card
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(RichText::new(tr(lang, "Streaming Timer")).strong());
                                ui.add_space(4.0);

                                let (mut sh, mut sm, mut ss) =
                                    hms_from_secs(ui_state.output_timer.stream_secs);
                                let stream_running =
                                    ui_state.output_timer.stream_remaining_secs.is_some();

                                ui.horizontal(|ui| {
                                    ui.label(tr(lang, "Stop streaming after:"));
                                    let mut edited = false;
                                    ui.add_enabled_ui(!stream_running, |ui| {
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut sh)
                                                    .range(0..=23)
                                                    .suffix(lang.pick(" h", " 时")),
                                            )
                                            .changed();
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut sm)
                                                    .range(0..=59)
                                                    .suffix(lang.pick(" m", " 分")),
                                            )
                                            .changed();
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut ss)
                                                    .range(0..=59)
                                                    .suffix(lang.pick(" s", " 秒")),
                                            )
                                            .changed();
                                    });
                                    if edited {
                                        ui_state.output_timer.stream_secs =
                                            secs_from_hms(sh, sm, ss);
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if stream_running {
                                                let stop_btn = egui::Button::new(
                                                    RichText::new(tr(lang, "Stop")).strong(),
                                                )
                                                .fill(RED);
                                                if ui.add(stop_btn).clicked() {
                                                    ui_state.output_timer.stream_remaining_secs =
                                                        None;
                                                    ui_state.output_timer.stream_enabled = false;
                                                    ui_state.set_status(tr(
                                                        lang,
                                                        "Streaming output timer stopped",
                                                    ));
                                                }
                                            } else {
                                                let can_start =
                                                    ui_state.output_timer.stream_secs > 0;
                                                let start_btn = egui::Button::new(
                                                    RichText::new(tr(lang, "Start")).strong(),
                                                )
                                                .fill(PRIMARY);
                                                if ui
                                                    .add_enabled(can_start, start_btn)
                                                    .clicked()
                                                {
                                                    ui_state.output_timer.stream_enabled = true;
                                                    ui_state.output_timer.stream_remaining_secs =
                                                        Some(f64::from(
                                                            ui_state.output_timer.stream_secs,
                                                        ));
                                                    ui_state.set_status(tr(
                                                        lang,
                                                        "Streaming output timer started",
                                                    ));
                                                }
                                            }
                                        },
                                    );
                                });

                                if ui
                                    .checkbox(
                                        &mut ui_state.output_timer.auto_start_stream,
                                        tr(lang, "Enable streaming timer every time"),
                                    )
                                    .changed()
                                    && ui_state.output_timer.auto_start_stream
                                {
                                    ui_state.output_timer.stream_enabled = true;
                                }

                                let readout = match ui_state.output_timer.stream_remaining_secs {
                                    Some(rem) => {
                                        let suffix = if is_streaming {
                                            ""
                                        } else {
                                            lang.pick(" (waiting for stream)", "（等待直播开始）")
                                        };
                                        let hms = format_countdown_hms(rem);
                                        RichText::new(if lang.is_zh() {
                                            format!("剩余时间：{hms}{suffix}")
                                        } else {
                                            format!("Time remaining: {hms}{suffix}")
                                        })
                                        .monospace()
                                        .color(PRIMARY_LIGHTER)
                                    }
                                    None => RichText::new(lang.pick(
                                        "Streaming timer: 00:00:00",
                                        "直播定时器：00:00:00",
                                    ))
                                    .monospace()
                                    .color(TEXT_MUTED),
                                };
                                ui.label(readout);
                            });

                            ui.add_space(10.0);

                            // Recording Timer Card
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(RichText::new(tr(lang, "Recording Timer")).strong());
                                ui.add_space(4.0);

                                let (mut rh, mut rm, mut rs) =
                                    hms_from_secs(ui_state.output_timer.record_secs);
                                let record_running =
                                    ui_state.output_timer.record_remaining_secs.is_some();

                                ui.horizontal(|ui| {
                                    ui.label(tr(lang, "Stop recording after:"));
                                    let mut edited = false;
                                    ui.add_enabled_ui(!record_running, |ui| {
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut rh)
                                                    .range(0..=23)
                                                    .suffix(lang.pick(" h", " 时")),
                                            )
                                            .changed();
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut rm)
                                                    .range(0..=59)
                                                    .suffix(lang.pick(" m", " 分")),
                                            )
                                            .changed();
                                        edited |= ui
                                            .add(
                                                egui::DragValue::new(&mut rs)
                                                    .range(0..=59)
                                                    .suffix(lang.pick(" s", " 秒")),
                                            )
                                            .changed();
                                    });
                                    if edited {
                                        ui_state.output_timer.record_secs =
                                            secs_from_hms(rh, rm, rs);
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if record_running {
                                                let stop_btn = egui::Button::new(
                                                    RichText::new(tr(lang, "Stop")).strong(),
                                                )
                                                .fill(RED);
                                                if ui.add(stop_btn).clicked() {
                                                    ui_state.output_timer.record_remaining_secs =
                                                        None;
                                                    ui_state.output_timer.record_enabled = false;
                                                    ui_state.set_status(tr(
                                                        lang,
                                                        "Recording output timer stopped",
                                                    ));
                                                }
                                            } else {
                                                let can_start =
                                                    ui_state.output_timer.record_secs > 0;
                                                let start_btn = egui::Button::new(
                                                    RichText::new(tr(lang, "Start")).strong(),
                                                )
                                                .fill(PRIMARY);
                                                if ui
                                                    .add_enabled(can_start, start_btn)
                                                    .clicked()
                                                {
                                                    ui_state.output_timer.record_enabled = true;
                                                    ui_state.output_timer.record_remaining_secs =
                                                        Some(f64::from(
                                                            ui_state.output_timer.record_secs,
                                                        ));
                                                    ui_state.set_status(tr(
                                                        lang,
                                                        "Recording output timer started",
                                                    ));
                                                }
                                            }
                                        },
                                    );
                                });

                                if ui
                                    .checkbox(
                                        &mut ui_state.output_timer.auto_start_record,
                                        tr(lang, "Enable recording timer every time"),
                                    )
                                    .changed()
                                    && ui_state.output_timer.auto_start_record
                                {
                                    ui_state.output_timer.record_enabled = true;
                                }

                                ui.checkbox(
                                    &mut ui_state.output_timer.pause_with_record,
                                    tr(lang, "Pause timer when recording is paused"),
                                );

                                let readout = match ui_state.output_timer.record_remaining_secs {
                                    Some(rem) => {
                                        let (suffix, color) = if !is_recording {
                                            (
                                                lang.pick(" (waiting for recording)", "（等待录制开始）"),
                                                YELLOW,
                                            )
                                        } else if is_rec_paused
                                            && ui_state.output_timer.pause_with_record
                                        {
                                            (lang.pick(" (Paused)", "（已暂停）"), YELLOW)
                                        } else {
                                            ("", RED)
                                        };
                                        let hms = format_countdown_hms(rem);
                                        RichText::new(if lang.is_zh() {
                                            format!("剩余时间：{hms}{suffix}")
                                        } else {
                                            format!("Time remaining: {hms}{suffix}")
                                        })
                                        .monospace()
                                        .color(color)
                                    }
                                    None => RichText::new(lang.pick(
                                        "Recording timer: 00:00:00",
                                        "录制定时器：00:00:00",
                                    ))
                                    .monospace()
                                    .color(TEXT_MUTED),
                                };
                                ui.label(readout);
                            });
                        });
                });
        });

    if !open || close_clicked {
        ui_state.show_output_timer = false;
    }
}

// =============================================================================
// 4. Auto-Configuration Wizard (`Tools -> Auto-Configuration Wizard...`)
// =============================================================================

/// Renders the 3-step OBS Auto-Configuration Wizard (`ui_state.show_auto_config`).
pub fn render_auto_config_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let state_id = egui::Id::unique("robs_auto_config_wizard_state");
    let mut wizard = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<AutoConfigWizardState>(state_id)
            .clone()
    });

    if !wizard.initialized {
        let eng = runtime.engine.read();
        wizard.base_width = eng.profile.video.base_width.max(320);
        wizard.base_height = eng.profile.video.base_height.max(240);
        wizard.target_bitrate_kbps = eng.profile.simple_output.video_bitrate_kbps.clamp(1500, 15000);
        wizard.initialized = true;
    }

    let lang = active_language(ctx);
    let recommendation = compute_auto_config_recommendation(&wizard);

    let mut open = ui_state.show_auto_config;
    let mut cancel_clicked = false;
    let mut apply_clicked = false;

    egui::Window::new(tr(lang, "Auto-Configuration Wizard"))
        .id(egui::Id::unique("robs_auto_config_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(560.0, 400.0))
        .min_size(Vec2::new(460.0, 340.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_auto_config_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new(if lang.is_zh() {
                                format!("第 {} 步，共 3 步", wizard.step + 1)
                            } else {
                                format!("Step {} of 3", wizard.step + 1)
                            })
                            .small()
                            .color(TEXT_MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Cancel")).clicked() {
                                cancel_clicked = true;
                            }
                            if wizard.step < 2 {
                                let next_btn =
                                    egui::Button::new(RichText::new(tr(lang, "Next")).strong())
                                        .fill(PRIMARY);
                                if ui.add(next_btn).clicked() {
                                    wizard.step = (wizard.step + 1).min(2);
                                }
                            } else {
                                let apply_btn = egui::Button::new(
                                    RichText::new(tr(lang, "Apply Settings")).strong(),
                                )
                                .fill(PRIMARY);
                                if ui.add(apply_btn).clicked() {
                                    apply_clicked = true;
                                }
                            }
                            if wizard.step > 0 && ui.button(tr(lang, "Back")).clicked() {
                                wizard.step = wizard.step.saturating_sub(1);
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_auto_config_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| match wizard.step {
                            0 => {
                                ui.label(RichText::new(tr(lang, "Usage Information")).heading());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(tr(
                                        lang,
                                        "Specify what you want to use ROBS Studio for. You can always adjust individual settings later in Settings.",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(10.0);

                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    ui.radio_value(
                                        &mut wizard.goal,
                                        AutoConfigGoal::Streaming,
                                        tr(lang, "Optimize for streaming, recording is secondary"),
                                    );
                                    ui.add_space(6.0);
                                    ui.radio_value(
                                        &mut wizard.goal,
                                        AutoConfigGoal::Recording,
                                        tr(
                                            lang,
                                            "Optimize just for recording, I will not be streaming",
                                        ),
                                    );
                                    ui.add_space(6.0);
                                    ui.radio_value(
                                        &mut wizard.goal,
                                        AutoConfigGoal::VirtualCam,
                                        tr(lang, "I will only be using the virtual camera"),
                                    );
                                });
                            }
                            1 => {
                                ui.label(RichText::new(tr(lang, "Video Settings")).heading());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(tr(
                                        lang,
                                        "Choose your base canvas resolution, target frame rate, and preferred encoder profile.",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(10.0);

                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    egui::Grid::new("robs_auto_config_step2_grid")
                                        .num_columns(2)
                                        .spacing([12.0, 8.0])
                                        .show(ui, |ui| {
                                            ui.label(tr(lang, "Base (Canvas) Resolution:"));
                                            let res_label =
                                                format!("{}x{}", wizard.base_width, wizard.base_height);
                                            egui::ComboBox::from_id_salt("auto_cfg_base_res")
                                                .selected_text(res_label)
                                                .width(220.0)
                                                .show_ui(ui, |ui| {
                                                    for (w, h, tag) in [
                                                        (1920, 1080, "1920x1080 (Full HD)"),
                                                        (2560, 1440, "2560x1440 (QHD)"),
                                                        (3840, 2160, "3840x2160 (4K UHD)"),
                                                        (1280, 720, "1280x720 (HD)"),
                                                    ] {
                                                        if ui
                                                            .selectable_label(
                                                                wizard.base_width == w
                                                                    && wizard.base_height == h,
                                                                tag,
                                                            )
                                                            .clicked()
                                                        {
                                                            wizard.base_width = w;
                                                            wizard.base_height = h;
                                                        }
                                                    }
                                                });
                                            ui.end_row();

                                            ui.label(tr(lang, "FPS:"));
                                            let fps_label = match wizard.fps_pref {
                                                AutoConfigFpsPref::Prefer60 => {
                                                    tr(lang, "Either 60 or 30, prefer 60")
                                                }
                                                AutoConfigFpsPref::Fixed60 => "60",
                                                AutoConfigFpsPref::Fixed30 => "30",
                                            };
                                            egui::ComboBox::from_id_salt("auto_cfg_fps")
                                                .selected_text(fps_label)
                                                .width(220.0)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(
                                                        &mut wizard.fps_pref,
                                                        AutoConfigFpsPref::Prefer60,
                                                        tr(lang, "Either 60 or 30, prefer 60"),
                                                    );
                                                    ui.selectable_value(
                                                        &mut wizard.fps_pref,
                                                        AutoConfigFpsPref::Fixed60,
                                                        "60",
                                                    );
                                                    ui.selectable_value(
                                                        &mut wizard.fps_pref,
                                                        AutoConfigFpsPref::Fixed30,
                                                        "30",
                                                    );
                                                });
                                            ui.end_row();

                                            if wizard.goal == AutoConfigGoal::Streaming {
                                                ui.label(tr(lang, "Target Bitrate (kbps):"));
                                                ui.add(
                                                    egui::DragValue::new(
                                                        &mut wizard.target_bitrate_kbps,
                                                    )
                                                    .range(1500..=15_000)
                                                    .speed(100)
                                                    .suffix(" kbps"),
                                                );
                                                ui.end_row();
                                            }

                                            ui.label(tr(lang, "Encoder Preference:"));
                                            ui.checkbox(
                                                &mut wizard.prefer_hardware_encoder,
                                                tr(lang, "Prefer hardware encoding (NVENC / GPU)"),
                                            );
                                            ui.end_row();
                                        });
                                });
                            }
                            _ => {
                                ui.label(RichText::new(tr(lang, "Final Results")).heading());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(tr(
                                        lang,
                                        "ROBS Studio has calculated the following recommended profile settings. Click Apply Settings to save them.",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(10.0);

                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    egui::Grid::new("robs_auto_config_results_grid")
                                        .num_columns(2)
                                        .striped(true)
                                        .spacing([16.0, 6.0])
                                        .show(ui, |ui| {
                                            ui.label(tr(lang, "Video Encoder:"));
                                            ui.label(
                                                RichText::new(if lang.is_zh() {
                                                    format!(
                                                        "{}（预设：{}）",
                                                        recommendation.video_encoder,
                                                        recommendation.encoder_preset
                                                    )
                                                } else {
                                                    format!(
                                                        "{} (preset: {})",
                                                        recommendation.video_encoder,
                                                        recommendation.encoder_preset
                                                    )
                                                })
                                                .strong(),
                                            );
                                            ui.end_row();

                                            ui.label(tr(lang, "Video Bitrate:"));
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} kbps",
                                                    recommendation.video_bitrate_kbps
                                                ))
                                                .strong(),
                                            );
                                            ui.end_row();

                                            ui.label(tr(lang, "Audio Bitrate:"));
                                            ui.label(format!(
                                                "{} kbps",
                                                recommendation.audio_bitrate_kbps
                                            ));
                                            ui.end_row();

                                            ui.label(tr(lang, "Base (Canvas) Resolution:"));
                                            ui.label(format!(
                                                "{}x{}",
                                                recommendation.base_width,
                                                recommendation.base_height
                                            ));
                                            ui.end_row();

                                            ui.label(tr(lang, "Output (Scaled) Resolution:"));
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}x{}",
                                                    recommendation.output_width,
                                                    recommendation.output_height
                                                ))
                                                .strong(),
                                            );
                                            ui.end_row();

                                            ui.label(tr(lang, "FPS:"));
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} fps",
                                                    recommendation.fps_num
                                                ))
                                                .strong(),
                                            );
                                            ui.end_row();

                                            ui.label(tr(lang, "Recording Quality:"));
                                            ui.label(tr(lang, recommendation.recording_quality));
                                            ui.end_row();

                                            ui.label(tr(lang, "Recording Format:"));
                                            ui.label(recommendation.recording_format);
                                            ui.end_row();
                                        });
                                });
                            }
                        });
                });
        });

    if apply_clicked {
        {
            let mut eng = runtime.engine.write();
            apply_auto_config_to_profile(&mut eng.profile, &recommendation);
        }
        let _ = runtime.save_all();
        ui_state.set_status(if lang.is_zh() {
            format!(
                "已应用自动配置：{}x{} @ {} fps，{} kbps ({})",
                recommendation.output_width,
                recommendation.output_height,
                recommendation.fps_num,
                recommendation.video_bitrate_kbps,
                recommendation.video_encoder
            )
        } else {
            format!(
                "Auto-Configuration applied: {}x{} @ {} fps, {} kbps ({})",
                recommendation.output_width,
                recommendation.output_height,
                recommendation.fps_num,
                recommendation.video_bitrate_kbps,
                recommendation.video_encoder
            )
        });
        ui_state.show_auto_config = false;
        wizard = AutoConfigWizardState::default();
    } else if !open || cancel_clicked {
        ui_state.show_auto_config = false;
        wizard = AutoConfigWizardState::default();
    }

    ctx.data_mut(|d| d.insert_temp(state_id, wizard));
}

// =============================================================================
// 5. Automatic Scene Switcher (`Tools -> Automatic Scene Switcher...`)
// =============================================================================

#[derive(Clone, Debug, Default)]
struct SceneSwitcherDraft {
    pattern: String,
    target_scene: String,
}

/// Renders the OBS-compatible Automatic Scene Switcher dialog (`ui_state.show_scene_switcher`).
pub fn render_scene_switcher_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let draft_id = egui::Id::unique("robs_scene_switcher_draft");
    let mut draft = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<SceneSwitcherDraft>(draft_id)
            .clone()
    });

    let scene_names: Vec<String> = {
        let eng = runtime.engine.read();
        eng.collection.scenes.iter().map(|s| s.name.clone()).collect()
    };
    if draft.target_scene.is_empty() {
        if let Some(first) = scene_names.first() {
            draft.target_scene = first.clone();
        }
    }

    let lang = active_language(ctx);
    let mut open = ui_state.show_scene_switcher;
    let mut close_clicked = false;

    egui::Window::new(tr(lang, "Automatic Scene Switcher"))
        .id(egui::Id::unique("robs_scene_switcher_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(620.0, 470.0))
        .min_size(Vec2::new(500.0, 360.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_scene_switcher_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let is_active = ui_state.scene_switcher.active;
                        let toggle_btn = if is_active {
                            egui::Button::new(RichText::new(tr(lang, "Stop")).strong()).fill(RED)
                        } else {
                            egui::Button::new(RichText::new(tr(lang, "Start")).strong())
                                .fill(PRIMARY)
                        };
                        if ui.add(toggle_btn).clicked() {
                            ui_state.scene_switcher.active = !is_active;
                            ui_state.scene_switcher.poll_accum_secs = 0.0;
                            ui_state.set_status(if ui_state.scene_switcher.active {
                                tr(lang, "Automatic Scene Switcher started")
                            } else {
                                tr(lang, "Automatic Scene Switcher stopped")
                            });
                        }
                        let (status_text, status_color) = if ui_state.scene_switcher.active {
                            (tr(lang, "Active"), GREEN)
                        } else {
                            (tr(lang, "Inactive"), TEXT_MUTED)
                        };
                        ui.label(RichText::new(status_text).strong().color(status_color));

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_scene_switcher_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Live matched window readout
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(tr(lang, "Active Window Match:")).strong(),
                                    );
                                    let title = if ui_state.scene_switcher.last_matched_title.is_empty()
                                    {
                                        tr(lang, "(waiting for active window)")
                                    } else {
                                        ui_state.scene_switcher.last_matched_title.as_str()
                                    };
                                    ui.label(RichText::new(title).monospace().color(PRIMARY_LIGHTER));
                                });
                            });

                            ui.add_space(8.0);

                            // Add Rule bar
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(
                                    RichText::new(tr(lang, "Add Window Match Rule")).strong(),
                                );
                                ui.add_space(4.0);

                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.pattern)
                                            .desired_width(210.0)
                                            .hint_text(tr(lang, "Window title substring...")),
                                    );

                                    // Quick-pick running window title
                                    egui::ComboBox::from_id_salt("auto_sw_pick_win")
                                        .selected_text(tr(lang, "Pick Window"))
                                        .width(105.0)
                                        .show_ui(ui, |ui| {
                                            let windows =
                                                runtime.list_capture_targets(CaptureKind::Window);
                                            if windows.is_empty() {
                                                ui.label(
                                                    RichText::new(tr(lang, "No windows detected"))
                                                        .color(TEXT_MUTED),
                                                );
                                            } else {
                                                for win in windows {
                                                    if ui
                                                        .selectable_label(false, &win.display_name)
                                                        .clicked()
                                                    {
                                                        draft.pattern = win.display_name;
                                                    }
                                                }
                                            }
                                        });

                                    egui::ComboBox::from_id_salt("auto_sw_target_scene")
                                        .selected_text(if draft.target_scene.is_empty() {
                                            tr(lang, "(Scene)")
                                        } else {
                                            draft.target_scene.as_str()
                                        })
                                        .width(135.0)
                                        .show_ui(ui, |ui| {
                                            for name in &scene_names {
                                                ui.selectable_value(
                                                    &mut draft.target_scene,
                                                    name.clone(),
                                                    name,
                                                );
                                            }
                                        });

                                    let can_add = !draft.pattern.trim().is_empty()
                                        && !draft.target_scene.is_empty();
                                    if ui
                                        .add_enabled(can_add, egui::Button::new(tr(lang, "Add")))
                                        .clicked()
                                    {
                                        ui_state.scene_switcher.rules.push((
                                            draft.pattern.trim().to_owned(),
                                            draft.target_scene.clone(),
                                        ));
                                        draft.pattern.clear();
                                    }
                                });
                            });

                            ui.add_space(8.0);

                            // Rules table
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(
                                    RichText::new(if lang.is_zh() {
                                        format!("规则 ({})", ui_state.scene_switcher.rules.len())
                                    } else {
                                        format!(
                                            "Rules ({})",
                                            ui_state.scene_switcher.rules.len()
                                        )
                                    })
                                    .strong(),
                                );
                                ui.add_space(4.0);

                                if ui_state.scene_switcher.rules.is_empty() {
                                    ui.label(
                                        RichText::new(tr(
                                            lang,
                                            "No rules configured. Add a window title pattern and target scene above.",
                                        ))
                                        .color(TEXT_MUTED),
                                    );
                                } else {
                                    let mut remove_idx: Option<usize> = None;
                                    egui::Grid::new("robs_scene_switcher_rules_grid")
                                        .num_columns(3)
                                        .striped(true)
                                        .spacing([12.0, 4.0])
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(tr(lang, "Window Title Pattern"))
                                                    .strong(),
                                            );
                                            ui.label(
                                                RichText::new(tr(lang, "Target Scene")).strong(),
                                            );
                                            ui.label("");
                                            ui.end_row();

                                            for (idx, (pattern, target)) in
                                                ui_state.scene_switcher.rules.iter().enumerate()
                                            {
                                                ui.label(pattern);
                                                ui.label(
                                                    RichText::new(target).color(PRIMARY_LIGHTER),
                                                );
                                                if flat_icon_button(
                                                    ui,
                                                    Vec2::splat(20.0),
                                                    Icon::Trash,
                                                    TEXT_MUTED,
                                                    tr(lang, "Remove rule"),
                                                )
                                                .clicked()
                                                {
                                                    remove_idx = Some(idx);
                                                }
                                                ui.end_row();
                                            }
                                        });
                                    if let Some(idx) = remove_idx {
                                        ui_state.scene_switcher.rules.remove(idx);
                                    }
                                }
                            });

                            ui.add_space(8.0);

                            // Fallback & Poll Interval
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                egui::Grid::new("robs_scene_switcher_opts_grid")
                                    .num_columns(2)
                                    .spacing([12.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(tr(lang, "When no window matches:"));
                                        let current_default = ui_state
                                            .scene_switcher
                                            .default_scene
                                            .as_deref()
                                            .unwrap_or(tr(lang, "Do not switch"));
                                        egui::ComboBox::from_id_salt("auto_sw_default_scene")
                                            .selected_text(current_default)
                                            .width(200.0)
                                            .show_ui(ui, |ui| {
                                                if ui
                                                    .selectable_label(
                                                        ui_state
                                                            .scene_switcher
                                                            .default_scene
                                                            .is_none(),
                                                        tr(lang, "Do not switch"),
                                                    )
                                                    .clicked()
                                                {
                                                    ui_state.scene_switcher.default_scene = None;
                                                }
                                                for name in &scene_names {
                                                    let selected = ui_state
                                                        .scene_switcher
                                                        .default_scene
                                                        .as_deref()
                                                        == Some(name.as_str());
                                                    if ui.selectable_label(selected, name).clicked()
                                                    {
                                                        ui_state.scene_switcher.default_scene =
                                                            Some(name.clone());
                                                    }
                                                }
                                            });
                                        ui.end_row();

                                        ui.label(tr(lang, "Check active window every:"));
                                        ui.add(
                                            egui::DragValue::new(
                                                &mut ui_state.scene_switcher.check_interval_ms,
                                            )
                                            .range(100..=5000)
                                            .speed(25)
                                            .suffix(" ms"),
                                        );
                                        ui.end_row();
                                    });
                            });
                        });
                });
        });

    if !open || close_clicked {
        ui_state.show_scene_switcher = false;
    }

    ctx.data_mut(|d| d.insert_temp(draft_id, draft));
}

// =============================================================================
// 6. Missing Files Dialog (`Scene Collection -> Show Missing Files`)
// =============================================================================

#[derive(Clone, Debug, Default)]
struct MissingFilesCache {
    scanned: bool,
    entries: Vec<(String, String, String)>,
}

/// Renders the Missing Files inspector dialog (`ui_state.show_missing_files`).
pub fn render_missing_files_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let cache_id = egui::Id::unique("robs_missing_files_cache");
    let mut cache = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<MissingFilesCache>(cache_id)
            .clone()
    });

    if !cache.scanned {
        cache.entries = runtime.find_missing_files();
        cache.scanned = true;
    }

    let lang = active_language(ctx);
    let mut open = ui_state.show_missing_files;
    let mut close_clicked = false;
    let mut rescan_requested = false;
    let mut replace_request: Option<(String, String, String, PathBuf)> = None;

    egui::Window::new(tr(lang, "Missing Files"))
        .id(egui::Id::unique("robs_missing_files_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(700.0, 400.0))
        .min_size(Vec2::new(520.0, 280.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_missing_files_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        if ui.button(tr(lang, "Rescan")).clicked() {
                            rescan_requested = true;
                        }
                        ui.label(
                            RichText::new(if lang.is_zh() {
                                format!("{} 个丢失的文件", cache.entries.len())
                            } else {
                                format!("{} missing file(s)", cache.entries.len())
                            })
                            .small()
                            .color(if cache.entries.is_empty() {
                                GREEN
                            } else {
                                YELLOW
                            }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_missing_files_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if cache.entries.is_empty() {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                    ui.label(
                                        RichText::new(tr(
                                            lang,
                                            "All referenced media, image, slideshow, and text files exist on disk.",
                                        ))
                                        .color(GREEN),
                                    );
                                });
                            } else {
                                ui.label(
                                    RichText::new(tr(
                                        lang,
                                        "The following source files could not be found. Click Browse... on any row to relink the file.",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(6.0);

                                egui::Grid::new("robs_missing_files_grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing([10.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(tr(lang, "Source")).strong());
                                        ui.label(RichText::new(tr(lang, "Property")).strong());
                                        ui.label(
                                            RichText::new(tr(lang, "Missing File Path")).strong(),
                                        );
                                        ui.label(RichText::new(tr(lang, "Action")).strong());
                                        ui.end_row();

                                        for (src_name, prop_or_type, missing_path) in &cache.entries
                                        {
                                            ui.label(RichText::new(src_name).strong());
                                            ui.label(
                                                RichText::new(prop_or_type).color(TEXT_MUTED),
                                            );
                                            ui.label(
                                                RichText::new(missing_path)
                                                    .monospace()
                                                    .color(YELLOW),
                                            );
                                            if ui.button(tr(lang, "Browse...")).clicked() {
                                                if let Some(new_path) =
                                                    rfd::FileDialog::new().pick_file()
                                                {
                                                    replace_request = Some((
                                                        src_name.clone(),
                                                        prop_or_type.clone(),
                                                        missing_path.clone(),
                                                        new_path,
                                                    ));
                                                }
                                            }
                                            ui.end_row();
                                        }
                                    });
                            }
                        });
                });
        });

    if let Some((src_name, prop_or_type, old_path, new_path)) = replace_request {
        if let Some(updated_id) =
            relink_missing_file_on_source(runtime, &src_name, &prop_or_type, &old_path, &new_path)
        {
            runtime.sync_source_settings(updated_id);
            ui_state.set_status(if lang.is_zh() {
                format!("已将“{src_name}”重新链接至 {}", new_path.display())
            } else {
                format!("Relinked '{src_name}' to {}", new_path.display())
            });
            rescan_requested = true;
        }
    }

    if rescan_requested {
        cache.entries = runtime.find_missing_files();
        cache.scanned = true;
    }

    if !open || close_clicked {
        ui_state.show_missing_files = false;
        cache.scanned = false;
    }

    ctx.data_mut(|d| d.insert_temp(cache_id, cache));
}

/// Relinks a missing file path on the matching source inside `runtime.engine` and returns its [`SourceId`].
fn relink_missing_file_on_source(
    runtime: &StudioRuntime,
    source_name: &str,
    type_or_prop: &str,
    old_path: &str,
    new_path: &Path,
) -> Option<SourceId> {
    let new_str = new_path.display().to_string();
    let mut eng = runtime.engine.write();
    let src = eng
        .collection
        .sources
        .iter_mut()
        .find(|s| s.name == source_name)?;

    let key = match src.type_id.as_str() {
        "media_source" | "ffmpeg_source" => "local_file",
        "image_source" | "text_source" | "text_gdiplus" | "text_gdiplus_v2"
        | "text_gdiplus_v3" | "text_ft2_source" | "text_ft2_source_v2" | "text_pango_source" => {
            "file"
        }
        _ if type_or_prop == "local_file" => "local_file",
        _ => "file",
    };

    if src.type_id == "slideshow" && src.settings.contains_key("files") {
        let mut updated_array = false;
        if let Some(serde_json::Value::Array(arr)) = src.settings.get_value("files").cloned() {
            let mut next_arr = arr;
            for entry in &mut next_arr {
                if let Some(s) = entry.as_str() {
                    if s == old_path {
                        *entry = serde_json::Value::String(new_str.clone());
                        updated_array = true;
                    }
                } else if let Some(obj) = entry.as_object_mut() {
                    if obj.get("value").and_then(|v| v.as_str()) == Some(old_path) {
                        obj.insert("value".to_owned(), serde_json::Value::String(new_str.clone()));
                        updated_array = true;
                    }
                }
            }
            if updated_array {
                src.settings
                    .set_value("files", serde_json::Value::Array(next_arr));
            }
        }
        if !updated_array {
            src.settings.set_str(key, &new_str);
        }
    } else {
        src.settings.set_str(key, &new_str);
    }

    Some(src.id)
}

// =============================================================================
// 7. Multiview Window (`View -> Open Multiview (Window)`)
// =============================================================================

/// Renders the OBS-style Multiview window (`ui_state.show_multiview`) displaying Preview and
/// Program monitors on top and a clickable scene-switching grid below.
pub fn render_multiview_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    struct SceneTile {
        id: SceneId,
        name: String,
        item_count: usize,
        is_program: bool,
        is_preview: bool,
    }

    let lang = active_language(ctx);
    let (
        studio_mode,
        preview_name,
        program_name,
        tiles,
        preview_tex,
        program_tex,
    ) = {
        let eng = runtime.engine.read();
        let prog_id = eng.collection.current_scene;
        let prev_id = eng.collection.current_preview_scene.or(prog_id);
        let prev_name = prev_id
            .and_then(|id| eng.get_scene(id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| tr(lang, "None").to_owned());
        let prog_name = prog_id
            .and_then(|id| eng.get_scene(id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| tr(lang, "None").to_owned());
        let tiles: Vec<SceneTile> = eng
            .collection
            .scenes
            .iter()
            .map(|scene| SceneTile {
                id: scene.id,
                name: scene.name.clone(),
                item_count: scene.items.len(),
                is_program: prog_id == Some(scene.id),
                is_preview: prev_id == Some(scene.id),
            })
            .collect();
        (
            eng.global.ui.studio_mode,
            prev_name,
            prog_name,
            tiles,
            runtime.preview_tex_id,
            runtime.program_tex_id,
        )
    };

    let mut open = ui_state.show_multiview;
    let mut close_clicked = false;
    let mut clicked_scene: Option<(SceneId, String, bool)> = None;

    egui::Window::new(tr(lang, "Multiview (Windowed)"))
        .id(egui::Id::unique("robs_multiview_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(820.0, 560.0))
        .min_size(Vec2::new(560.0, 400.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_multiview_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let hint = if studio_mode {
                            tr(
                                lang,
                                "Studio Mode: Click to load Preview, double-click to transition to Program",
                            )
                        } else {
                            tr(lang, "Click any scene tile to switch live Program scene")
                        };
                        ui.label(RichText::new(hint).small().color(TEXT_MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_multiview_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let avail_w = ui.available_width().max(320.0);
                            let pane_gap = 8.0;
                            let pane_w = ((avail_w - pane_gap) * 0.5).max(160.0);
                            let pane_h = (pane_w * 9.0 / 16.0).clamp(110.0, 260.0);

                            // Top Preview & Program monitors
                            let prev_label = if lang.is_zh() {
                                format!("预览：{preview_name}")
                            } else {
                                format!("Preview: {preview_name}")
                            };
                            let prog_label = if lang.is_zh() {
                                format!("节目：{program_name}")
                            } else {
                                format!("Program: {program_name}")
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = pane_gap;
                                paint_multiview_monitor(
                                    ui,
                                    Vec2::new(pane_w, pane_h),
                                    preview_tex,
                                    &prev_label,
                                    GREEN,
                                );
                                paint_multiview_monitor(
                                    ui,
                                    Vec2::new(pane_w, pane_h),
                                    program_tex,
                                    &prog_label,
                                    RED,
                                );
                            });

                            ui.add_space(10.0);
                            ui.separator();
                            ui.add_space(6.0);

                            // Clickable 4-column scene grid
                            let cols = 4usize;
                            let tile_gap = 8.0;
                            let tile_w = ((avail_w - tile_gap * (cols as f32 - 1.0)) / cols as f32)
                                .max(110.0);
                            let tile_h = (tile_w * 9.0 / 16.0).clamp(72.0, 140.0);

                            for row in tiles.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = tile_gap;
                                    for tile in row {
                                        let border_color = if tile.is_program {
                                            RED
                                        } else if tile.is_preview && studio_mode {
                                            GREEN
                                        } else {
                                            GREY5
                                        };
                                        let border_w = if tile.is_program
                                            || (tile.is_preview && studio_mode)
                                        {
                                            2.0
                                        } else {
                                            1.0
                                        };

                                        let (rect, resp) = ui.allocate_exact_size(
                                            Vec2::new(tile_w, tile_h),
                                            Sense::click(),
                                        );
                                        let painter = ui.painter();
                                        let fill = if resp.hovered() { BG_BASE } else { BG_PREVIEW };
                                        painter.rect_filled(rect, CornerRadius::same(4), fill);
                                        painter.rect_stroke(
                                            rect,
                                            CornerRadius::same(4),
                                            Stroke::new(border_w, border_color),
                                            StrokeKind::Inside,
                                        );

                                        // Status badge in top-right corner
                                        if tile.is_program {
                                            paint_multiview_badge(
                                                painter,
                                                rect,
                                                tr(lang, "LIVE"),
                                                RED,
                                            );
                                        } else if tile.is_preview && studio_mode {
                                            paint_multiview_badge(
                                                painter,
                                                rect,
                                                tr(lang, "PVW"),
                                                GREEN,
                                            );
                                        }

                                        // Scene title and item count centered
                                        painter.text(
                                            rect.center() - Vec2::new(0.0, 6.0),
                                            egui::Align2::CENTER_CENTER,
                                            &tile.name,
                                            egui::FontId::proportional(13.0),
                                            TEXT,
                                        );
                                        let count_text = if lang.is_zh() {
                                            format!("{} 个来源", tile.item_count)
                                        } else {
                                            format!(
                                                "{} {}",
                                                tile.item_count,
                                                if tile.item_count == 1 {
                                                    "source"
                                                } else {
                                                    "sources"
                                                }
                                            )
                                        };
                                        painter.text(
                                            rect.center() + Vec2::new(0.0, 12.0),
                                            egui::Align2::CENTER_CENTER,
                                            count_text,
                                            egui::FontId::proportional(11.0),
                                            TEXT_MUTED,
                                        );

                                        if resp.double_clicked() {
                                            clicked_scene = Some((tile.id, tile.name.clone(), true));
                                        } else if resp.clicked() {
                                            clicked_scene =
                                                Some((tile.id, tile.name.clone(), false));
                                        }
                                    }
                                });
                                ui.add_space(tile_gap);
                            }
                        });
                });
        });

    if let Some((scene_id, name, is_double_click)) = clicked_scene {
        let mut eng = runtime.engine.write();
        if eng.global.ui.studio_mode {
            let _ = eng.set_preview_scene(scene_id);
            if is_double_click {
                let _ = eng.trigger_studio_transition();
                drop(eng);
                ui_state.set_status(if lang.is_zh() {
                    format!("多画面视图已转场至“{name}”")
                } else {
                    format!("Multiview transitioned to '{name}'")
                });
            } else {
                drop(eng);
                ui_state.set_status(if lang.is_zh() {
                    format!("多画面视图预览已设为“{name}”")
                } else {
                    format!("Multiview preview set to '{name}'")
                });
            }
        } else {
            let _ = eng.set_program_scene(scene_id);
            drop(eng);
            ui_state.set_status(if lang.is_zh() {
                format!("多画面视图已切换至“{name}”")
            } else {
                format!("Multiview switched to '{name}'")
            });
        }
    }

    if !open || close_clicked {
        ui_state.show_multiview = false;
    }
}

/// Paints a single Multiview monitor pane (Preview or Program) with live GPU texture and border.
fn paint_multiview_monitor(
    ui: &mut egui::Ui,
    size: Vec2,
    tex_id: Option<egui::TextureId>,
    label: &str,
    border_color: Color32,
) {
    let lang = active_language(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), Color32::BLACK);

    if let Some(tid) = tex_id {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(tid, rect.shrink(2.0), uv, Color32::WHITE);
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            tr(lang, "No GPU Preview Texture"),
            egui::FontId::proportional(12.0),
            TEXT_MUTED,
        );
    }

    // Bottom translucent caption strip
    let bar_h = 22.0;
    let bar_rect = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + 2.0, (rect.max.y - bar_h).max(rect.min.y)),
        egui::pos2(rect.max.x - 2.0, rect.max.y - 2.0),
    );
    painter.rect_filled(
        bar_rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(0x13, 0x14, 0x1A, 210),
    );
    painter.text(
        bar_rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(12.0),
        TEXT,
    );

    painter.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(2.0, border_color),
        StrokeKind::Inside,
    );
}

/// Paints a compact corner badge (`LIVE` / `PVW`) in the top-right corner of a Multiview tile.
fn paint_multiview_badge(painter: &egui::Painter, tile_rect: egui::Rect, text: &str, color: Color32) {
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(tile_rect.max.x - 42.0, tile_rect.min.y + 5.0),
        Vec2::new(36.0, 16.0),
    );
    painter.rect_filled(badge_rect, CornerRadius::same(3), color);
    painter.text(
        badge_rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(10.0),
        TEXT,
    );
}

// =============================================================================
// 8. Log Viewer Dialog (`Help -> Log Files -> View Current Log`)
// =============================================================================

/// Builds a pure-ASCII diagnostic log snapshot summarizing ROBS runtime, pipeline,
/// hardware, telemetry, and migration state.
#[must_use]
pub fn build_diagnostic_log(runtime: &StudioRuntime, ui_state: &UiState) -> String {
    let eng = runtime.engine.read();
    let v = &eng.profile.video;
    let a = &eng.profile.audio;
    let t = &eng.telemetry;

    let mut out = String::with_capacity(2048);
    out.push_str("=== ROBS Studio Diagnostic Log ===\n");
    out.push_str(&format!("Version: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!(
        "Platform: {} ({})\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    out.push_str(&format!("Config Dir: {}\n", runtime.config_dir.display()));
    out.push_str(&format!(
        "Recordings Dir: {}\n",
        runtime.recordings_dir().display()
    ));
    out.push_str(&format!("Active Profile: {}\n", eng.profile.name));
    out.push_str(&format!(
        "Active Scene Collection: {} ({} scenes, {} sources, {} transitions)\n",
        eng.collection.name,
        eng.collection.scenes.len(),
        eng.collection.sources.len(),
        eng.collection.transitions.len()
    ));
    out.push_str("\n--- Video Pipeline ---\n");
    out.push_str(&format!(
        "Base Canvas: {}x{} | Scaled Output: {}x{}\n",
        v.base_width, v.base_height, v.output_width, v.output_height
    ));
    out.push_str(&format!(
        "FPS: {:.2} ({}/{}) | Scale Filter: {:?}\n",
        v.fps(),
        v.fps_num,
        v.fps_den,
        v.scale_type
    ));
    out.push_str(&format!(
        "Color: {:?} / {:?} / {:?}\n",
        v.color_format, v.color_space, v.color_range
    ));
    out.push_str(&format!(
        "GPU Compositor: {}\n",
        if runtime.compositor.is_some() {
            "Initialized (wgpu)"
        } else {
            "Headless / Pending"
        }
    ));

    out.push_str("\n--- Audio Pipeline ---\n");
    out.push_str(&format!(
        "Sample Rate: {} Hz | Layout: {} ({} ch)\n",
        a.sample_rate,
        a.speakers.label(),
        a.speakers.channels()
    ));
    out.push_str(&format!(
        "Active Source Runtimes: {}\n",
        runtime.source_runtimes.len()
    ));

    out.push_str("\n--- Output & Remote Control ---\n");
    out.push_str(&format!("Output Mode: {:?}\n", eng.profile.output_mode));
    out.push_str(&format!(
        "Simple Output: encoder={}, preset={}, video={} kbps, audio={} kbps, format={}\n",
        eng.profile.simple_output.video_encoder,
        eng.profile.simple_output.encoder_preset,
        eng.profile.simple_output.video_bitrate_kbps,
        eng.profile.simple_output.audio_bitrate_kbps,
        eng.profile.simple_output.recording_format
    ));
    out.push_str(&format!(
        "Streaming: {} | Recording: {} (paused={}) | Replay Buffer: {} ({} bytes) | Virtual Cam: {}\n",
        eng.streaming,
        eng.recording,
        eng.recording_paused,
        eng.replay_buffer_active,
        runtime.replay_buffer_bytes,
        eng.virtual_cam_active
    ));
    out.push_str(&format!(
        "WebSocket Server: {} ({})\n",
        if runtime.websocket_running {
            "Running"
        } else {
            "Stopped"
        },
        runtime.websocket_addr.as_deref().unwrap_or("n/a")
    ));

    out.push_str("\n--- Live Telemetry ---\n");
    out.push_str(&format!(
        "FPS: {:.2} / {:.2} | Avg Frame Time: {:.2} ms\n",
        t.active_fps, t.target_fps, t.average_frame_time_ms
    ));
    out.push_str(&format!(
        "CPU: {:.1}% | Memory: {:.1} MiB\n",
        t.cpu_usage_percent, t.memory_usage_mb
    ));
    out.push_str(&format!(
        "Render Lag: {}/{} | Encode Lag: {}/{}\n",
        t.render_missed_frames,
        t.render_total_frames,
        t.encode_skipped_frames,
        t.encode_total_frames
    ));

    if let Some(report) = ui_state
        .last_migration_report
        .as_ref()
        .or(runtime.auto_migrated_report.as_ref())
    {
        out.push_str("\n--- Legacy OBS Migration ---\n");
        out.push_str(&format!(
            "Global Migrated: {} | Profiles: {} | Collections: {} | Warnings: {}\n",
            report.global_migrated,
            report.profiles_migrated.len(),
            report.collections_migrated.len(),
            report.warnings.len()
        ));
    }

    if let Some(status) = ui_state.current_status_text() {
        out.push_str(&format!("\nLatest Status: {status}\n"));
    }

    // Append tail of the latest log file on disk if one exists under <config_dir>/logs/.
    let logs_dir = runtime.config_dir.join("logs");
    if let Ok(entries) = std::fs::read_dir(&logs_dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        if let Some(latest) = files.last() {
            if let Ok(contents) = std::fs::read_to_string(latest) {
                let tail: Vec<&str> = contents.lines().rev().take(60).collect();
                if !tail.is_empty() {
                    out.push_str(&format!("\n--- File Log ({}) ---\n", latest.display()));
                    for line in tail.into_iter().rev() {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            }
        }
    }

    out
}

/// Renders the ROBS Current Log Viewer dialog (`ui_state.show_log_viewer`).
pub fn render_log_viewer_dialog(
    ctx: &egui::Context,
    runtime: &StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ctx);
    let mut open = ui_state.show_log_viewer;
    let mut close_clicked = false;
    let mut copy_clicked = false;
    let mut open_folder_clicked = false;

    let mut log_text = build_diagnostic_log(runtime, ui_state);

    egui::Window::new(tr(lang, "Current Log File"))
        .id(egui::Id::unique("robs_log_viewer_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(700.0, 480.0))
        .min_size(Vec2::new(500.0, 340.0))
        .show(ctx, |ui| {
            let footer_h = dialog_footer_height(ui);
            egui::Panel::bottom("robs_log_viewer_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let copy_btn = egui::Button::new(
                            RichText::new(tr(lang, "Copy to Clipboard")).strong(),
                        )
                        .fill(PRIMARY);
                        if ui.add(copy_btn).clicked() {
                            copy_clicked = true;
                        }
                        if ui.button(tr(lang, "Open Config Folder")).clicked() {
                            open_folder_clicked = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(Margin::same(8)))
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("robs_log_viewer_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut log_text)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY)
                                    .interactive(true),
                            );
                        });
                });
        });

    if copy_clicked {
        ctx.copy_text(log_text);
        ui_state.set_status(tr(lang, "Diagnostic log copied to clipboard"));
    }
    if open_folder_clicked {
        match open_folder_in_os(&runtime.config_dir) {
            Ok(()) => ui_state.set_status(if lang.is_zh() {
                format!("已打开配置文件夹：{}", runtime.config_dir.display())
            } else {
                format!("Opened config folder: {}", runtime.config_dir.display())
            }),
            Err(err) => ui_state.set_status(err),
        }
    }
    if !open || close_clicked {
        ui_state.show_log_viewer = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hms_conversion_and_countdown_formatting_roundtrip() {
        assert_eq!(hms_from_secs(0), (0, 0, 0));
        assert_eq!(hms_from_secs(3661), (1, 1, 1));
        assert_eq!(secs_from_hms(1, 1, 1), 3661);
        assert_eq!(secs_from_hms(99, 99, 99), 23 * 3600 + 59 * 60 + 59);
        assert_eq!(format_countdown_hms(0.0), "00:00:00");
        assert_eq!(format_countdown_hms(-5.0), "00:00:00");
        assert_eq!(format_countdown_hms(61.2), "00:01:02");
        assert_eq!(format_countdown_hms(3661.0), "01:01:01");
    }

    #[test]
    fn default_remux_target_path_avoids_overwriting_mp4() {
        let mkv = Path::new("/recordings/clip.mkv");
        assert_eq!(
            default_remux_target_path(mkv),
            PathBuf::from("/recordings/clip.mp4")
        );

        let flv = Path::new("stream.flv");
        assert_eq!(default_remux_target_path(flv), PathBuf::from("stream.mp4"));

        let mp4 = Path::new("/recordings/already.mp4");
        assert_eq!(
            default_remux_target_path(mp4),
            PathBuf::from("/recordings/already-remuxed.mp4")
        );
    }

    #[test]
    fn auto_config_wizard_computes_and_applies_optimal_profile() {
        // Low-bitrate streaming downscales to 720p30 with Lanczos.
        let low_stream = AutoConfigWizardState {
            step: 2,
            goal: AutoConfigGoal::Streaming,
            base_width: 1920,
            base_height: 1080,
            fps_pref: AutoConfigFpsPref::Prefer60,
            target_bitrate_kbps: 3000,
            prefer_hardware_encoder: false,
            initialized: true,
        };
        let rec_low = compute_auto_config_recommendation(&low_stream);
        assert_eq!((rec_low.output_width, rec_low.output_height), (1280, 720));
        assert_eq!(rec_low.fps_num, 30);
        assert_eq!(rec_low.scale_type, ScaleType::Lanczos);
        assert_eq!(rec_low.video_encoder, "x264");

        // High-quality local recording keeps native 1440p60 with hardware NVENC.
        let high_rec = AutoConfigWizardState {
            step: 2,
            goal: AutoConfigGoal::Recording,
            base_width: 2560,
            base_height: 1440,
            fps_pref: AutoConfigFpsPref::Prefer60,
            target_bitrate_kbps: 6000,
            prefer_hardware_encoder: true,
            initialized: true,
        };
        let rec_hi = compute_auto_config_recommendation(&high_rec);
        assert_eq!((rec_hi.output_width, rec_hi.output_height), (2560, 1440));
        assert_eq!(rec_hi.fps_num, 60);
        assert_eq!(rec_hi.video_bitrate_kbps, 24_000);
        assert_eq!(rec_hi.video_encoder, "nvenc_h264");

        let mut profile = ProfileConfig::default();
        apply_auto_config_to_profile(&mut profile, &rec_hi);
        assert_eq!(profile.video.base_width, 2560);
        assert_eq!(profile.video.output_height, 1440);
        assert_eq!(profile.video.fps_num, 60);
        assert_eq!(profile.simple_output.video_bitrate_kbps, 24_000);
        assert_eq!(profile.simple_output.video_encoder, "nvenc_h264");
        assert_eq!(profile.output_mode, OutputMode::Simple);
    }

    #[test]
    fn diagnostic_log_is_ascii_and_includes_key_sections() {
        let dir = std::env::temp_dir().join(format!(
            "robs_tools_diag_test_{}",
            std::process::id()
        ));
        let mut rt = StudioRuntime::new_with_config_dir(dir.clone());
        let ui = UiState::new(crate::docks::default_dock_state());

        let log = build_diagnostic_log(&rt, &ui);
        assert!(log.is_ascii(), "diagnostic log should be pure ASCII");
        assert!(log.contains("=== ROBS Studio Diagnostic Log ==="));
        assert!(log.contains("--- Video Pipeline ---"));
        assert!(log.contains("--- Audio Pipeline ---"));
        assert!(log.contains("--- Output & Remote Control ---"));
        assert!(log.contains("--- Live Telemetry ---"));

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
