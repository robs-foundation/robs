//! Source Filters dialog managing Audio DSP filters and GPU Video/Effect filters.
//!
//! Displays a two-column OBS-style interface for `ui_state.filters_source`:
//! - **Left column**: Split Audio Filters (all 9 built-in `robs-audio` filters) and
//!   Effect/Video Filters (all 10 built-in `robs-gpu` filters) with eye visibility
//!   toggles, `+` add menus, `-` remove, and Up/Down reorder buttons.
//! - **Right column**: Live parameter editors writing canonical OBS/ROBS [`Settings`]
//!   keys and syncing immediately via [`StudioRuntime::sync_source_filters`].

use egui::{Color32, RichText, Vec2};
use robs_core::{FilterId, FilterRecord, Settings};
use robs_gpu::{
    FrameBlendShape, MAX_FRAME_BLEND_FPS, frame_blend_fps_options, snap_blend_fps,
};

use crate::dialogs::properties::{ColorByteOrder, pack_color, unpack_color};
use crate::i18n::{active_language, tr};
use crate::icons::{Icon, icon_button, inline_icon_button};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{GREEN, TEXT, TEXT_MUTED};

/// Metadata entry for a built-in filter offered in the `+` menu.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BuiltinFilterSpec {
    /// Stable filter type identifier matching `robs-audio` / `robs-gpu` / `robs-migrate`.
    pub type_id: &'static str,
    /// User-visible display name.
    pub label: &'static str,
    /// `true` for audio DSP filters, `false` for video/effect filters.
    pub is_audio: bool,
}

/// All 9 built-in audio DSP filters supported by `robs-audio`.
pub const AUDIO_FILTER_SPECS: &[BuiltinFilterSpec] = &[
    BuiltinFilterSpec { type_id: "gain_filter", label: "Gain", is_audio: true },
    BuiltinFilterSpec { type_id: "compressor_filter", label: "Compressor", is_audio: true },
    BuiltinFilterSpec { type_id: "limiter_filter", label: "Limiter", is_audio: true },
    BuiltinFilterSpec { type_id: "noise_gate_filter", label: "Noise Gate", is_audio: true },
    BuiltinFilterSpec { type_id: "expander_filter", label: "Expander", is_audio: true },
    BuiltinFilterSpec {
        type_id: "upward_compressor_filter",
        label: "Upward Compressor",
        is_audio: true,
    },
    BuiltinFilterSpec { type_id: "basic_eq_filter", label: "3-Band Equalizer", is_audio: true },
    BuiltinFilterSpec {
        type_id: "noise_suppress_filter",
        label: "Noise Suppression",
        is_audio: true,
    },
    BuiltinFilterSpec {
        type_id: "invert_polarity_filter",
        label: "Invert Polarity",
        is_audio: true,
    },
];

/// All 11 built-in GPU video/effect filters supported by `robs-gpu`.
pub const VIDEO_FILTER_SPECS: &[BuiltinFilterSpec] = &[
    BuiltinFilterSpec { type_id: "chroma_key_filter", label: "Chroma Key", is_audio: false },
    BuiltinFilterSpec { type_id: "color_key_filter", label: "Color Key", is_audio: false },
    BuiltinFilterSpec { type_id: "luma_key_filter", label: "Luma Key", is_audio: false },
    BuiltinFilterSpec { type_id: "color_filter", label: "Color Correction", is_audio: false },
    BuiltinFilterSpec { type_id: "clut_filter", label: "Apply LUT", is_audio: false },
    BuiltinFilterSpec { type_id: "crop_filter", label: "Crop/Pad", is_audio: false },
    BuiltinFilterSpec { type_id: "sharpness_filter", label: "Sharpen", is_audio: false },
    BuiltinFilterSpec { type_id: "scroll_filter", label: "Scroll", is_audio: false },
    BuiltinFilterSpec { type_id: "mask_filter", label: "Image Mask/Blend", is_audio: false },
    BuiltinFilterSpec {
        type_id: "hdr_tonemap_filter",
        label: "HDR Tone Mapping",
        is_audio: false,
    },
    BuiltinFilterSpec {
        type_id: "frame_blending_filter",
        label: "Frame Blending",
        is_audio: false,
    },
];

/// Returns default [`Settings`] populated with OBS-standard neutral/initial values for `type_id`.
#[must_use]
pub fn default_filter_settings(type_id: &str) -> Settings {
    let mut s = Settings::new();
    match type_id {
        "gain_filter" => {
            s.set_f64("db", 0.0);
        }
        "compressor_filter" => {
            s.set_f64("ratio", 10.0);
            s.set_f64("threshold", -18.0);
            s.set_f64("attack_time", 6.0);
            s.set_f64("release_time", 60.0);
            s.set_f64("output_gain", 0.0);
        }
        "limiter_filter" => {
            s.set_f64("threshold", -6.0);
            s.set_f64("release_time", 60.0);
        }
        "noise_gate_filter" => {
            s.set_f64("close_threshold", -32.0);
            s.set_f64("open_threshold", -26.0);
            s.set_f64("attack_time", 25.0);
            s.set_f64("hold_time", 200.0);
            s.set_f64("release_time", 150.0);
        }
        "expander_filter" => {
            s.set_f64("ratio", 2.0);
            s.set_f64("threshold", -40.0);
            s.set_f64("attack_time", 10.0);
            s.set_f64("release_time", 50.0);
            s.set_f64("output_gain", 0.0);
            s.set_str("detector", "RMS");
        }
        "upward_compressor_filter" => {
            s.set_f64("ratio", 0.5);
            s.set_f64("threshold", -20.0);
            s.set_f64("attack_time", 10.0);
            s.set_f64("release_time", 50.0);
            s.set_f64("output_gain", 0.0);
            s.set_f64("knee_width", 10.0);
        }
        "basic_eq_filter" => {
            s.set_f64("low", 0.0);
            s.set_f64("mid", 0.0);
            s.set_f64("high", 0.0);
        }
        "noise_suppress_filter" => {
            s.set_f64("suppress_level", -30.0);
            s.set_f64("noise_floor_adapt_rate", 0.05);
        }
        "chroma_key_filter" | "chroma_key_filter_v2" => {
            s.set_str("key_color_type", "green");
            s.set_color("key_color", 0xFF00_FF00);
            s.set_i64("similarity", 400);
            s.set_i64("smoothness", 80);
            s.set_i64("spill", 100);
            s.set_f64("opacity", 1.0);
            s.set_f64("contrast", 0.0);
            s.set_f64("brightness", 0.0);
            s.set_f64("gamma", 0.0);
        }
        "color_key_filter" | "color_key_filter_v2" => {
            s.set_str("key_color_type", "green");
            s.set_color("key_color", 0xFF00_FF00);
            s.set_i64("similarity", 80);
            s.set_i64("smoothness", 50);
            s.set_f64("opacity", 1.0);
            s.set_f64("contrast", 0.0);
            s.set_f64("brightness", 0.0);
            s.set_f64("gamma", 0.0);
        }
        "luma_key_filter" | "luma_key_filter_v2" => {
            s.set_f64("luma_min", 0.0);
            s.set_f64("luma_min_smooth", 0.0);
            s.set_f64("luma_max", 1.0);
            s.set_f64("luma_max_smooth", 0.0);
        }
        "color_filter" | "color_filter_v2" => {
            s.set_f64("gamma", 0.0);
            s.set_f64("contrast", 0.0);
            s.set_f64("brightness", 0.0);
            s.set_f64("saturation", 0.0);
            s.set_f64("hue_shift", 0.0);
            s.set_f64("opacity", 1.0);
            s.set_color("color_multiply", 0xFFFF_FFFF);
            s.set_color("color_add", 0xFF00_0000);
        }
        "clut_filter" | "color_grade_filter" => {
            s.set_str("image_path", "");
            s.set_f64("clut_amount", 1.0);
        }
        "crop_filter" => {
            s.set_i64("left", 0);
            s.set_i64("top", 0);
            s.set_i64("right", 0);
            s.set_i64("bottom", 0);
        }
        "sharpness_filter" | "sharpness_filter_v2" => {
            s.set_f64("sharpness", 0.08);
        }
        "scroll_filter" => {
            s.set_f64("speed_x", 0.0);
            s.set_f64("speed_y", 0.0);
            s.set_bool("loop", true);
        }
        "mask_filter" | "mask_filter_v2" => {
            s.set_str("type", "mask_color_filter.effect");
            s.set_str("image_path", "");
            s.set_color("color", 0xFFFF_FFFF);
            s.set_f64("opacity", 1.0);
        }
        "hdr_tonemap_filter" => {
            s.set_i64("tonemap_method", 0);
            s.set_f64("sdr_white_nits", 300.0);
            s.set_f64("hdr_input_maximum_nits", 1000.0);
            s.set_f64("sdr_output_maximum_nits", 300.0);
        }
        "frame_blending_filter" | "hasteclip_frame_blending" => {
            s.set_i64("blend_fps", 240);
            s.set_i64("blend_shape", FrameBlendShape::Even.as_i64());
        }
        _ => {}
    }
    s
}

/// Generates a unique filter display name given `base` and existing filter names on the source.
#[must_use]
pub fn unique_filter_name(base: &str, existing: &[FilterRecord]) -> String {
    if !existing.iter().any(|f| f.name == base) {
        return base.to_owned();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base} {n}");
        if !existing.iter().any(|f| f.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Renders the Source Filters window for `ui_state.filters_source`.
pub fn render_filters_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let Some(source_id) = ui_state.filters_source else {
        return;
    };

    let (snapshot, canvas_fps) = {
        let engine = runtime.engine.read();
        let fps = engine.profile.video.fps();
        let snap = engine.get_source(source_id).map(|s| {
            (
                s.name.clone(),
                s.has_audio(),
                s.has_video(),
                s.filters.clone(),
            )
        });
        (snap, fps)
    };

    let Some((source_name, has_audio, has_video, filters)) = snapshot else {
        ui_state.filters_source = None;
        return;
    };

    let mut selected_filter: Option<FilterId> = filters
        .get(ui_state.filter_selected_idx)
        .or_else(|| filters.first())
        .map(|f| f.id);

    let lang = active_language(ctx);
    let mut open = true;
    let mut close_clicked = false;
    let mut sync_needed = false;

    let mut pending_add: Option<BuiltinFilterSpec> = None;
    let mut pending_remove: Option<FilterId> = None;
    let mut pending_toggle: Option<(FilterId, bool)> = None;
    let mut pending_reorder: Option<(FilterId, usize)> = None;
    let mut pending_reset: Option<(FilterId, String)> = None;
    let mut pending_settings_update: Option<(FilterId, String, Settings)> = None;

    let win_title = if lang.is_zh() {
        format!("“{source_name}”的滤镜")
    } else {
        format!("Filters for '{source_name}'")
    };

    egui::Window::new(win_title)
        .id(egui::Id::unique(("robs_filters_window", source_id)))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(720.0, 500.0))
        .min_size(Vec2::new(540.0, 360.0))
        .show(ctx, |ui| {
            // Footer
            let footer_h = crate::dialogs::dialog_footer_height(ui);
            egui::Panel::bottom(("robs_filters_footer", source_id))
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
                .show(ui, |ui| {
                    ui.separator();
                    ui.horizontal_centered(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            // Left sidebar: split Audio Filters & Effect (Video) Filters
            egui::Panel::left(("robs_filters_left", source_id))
                .exact_size(240.0)
                .resizable(false)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("robs_filters_list_scroll", source_id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if has_audio {
                                render_filter_section(
                                    ui,
                                    tr(lang, "Audio Filters"),
                                    true,
                                    AUDIO_FILTER_SPECS,
                                    &filters,
                                    &mut selected_filter,
                                    &mut pending_add,
                                    &mut pending_remove,
                                    &mut pending_toggle,
                                    &mut pending_reorder,
                                );
                                ui.add_space(10.0);
                            }

                            if has_video {
                                render_filter_section(
                                    ui,
                                    tr(lang, "Effect Filters"),
                                    false,
                                    VIDEO_FILTER_SPECS,
                                    &filters,
                                    &mut selected_filter,
                                    &mut pending_add,
                                    &mut pending_remove,
                                    &mut pending_toggle,
                                    &mut pending_reorder,
                                );
                            }

                            if !has_audio && !has_video {
                                ui.label(
                                    RichText::new(tr(
                                        lang,
                                        "This source does not advertise audio or video filter capabilities.",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                            }
                        });
                });

            // Right panel: live parameter editor for selected filter
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    if let Some(fid) = selected_filter
                        && let Some(filter) = filters.iter().find(|f| f.id == fid)
                    {
                        let mut edited_name = filter.name.clone();
                        let mut edited_settings = filter.settings.clone();
                        let mut dirty = false;

                        ui.horizontal(|ui| {
                            ui.label(RichText::new(tr(lang, "Name:")).strong());
                            if ui
                                .add(egui::TextEdit::singleline(&mut edited_name).desired_width(180.0))
                                .changed()
                            {
                                dirty = true;
                            }
                            ui.label(
                                RichText::new(format!("({})", filter.type_id))
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button(tr(lang, "Defaults")).clicked() {
                                    pending_reset = Some((fid, filter.type_id.clone()));
                                }
                            });
                        });
                        ui.separator();

                        egui::ScrollArea::vertical()
                            .id_salt(("robs_filter_params_scroll", source_id, fid))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if render_filter_params(
                                    ui,
                                    &filter.type_id,
                                    &mut edited_settings,
                                    fid,
                                    canvas_fps,
                                ) {
                                    dirty = true;
                                }
                            });

                        if dirty {
                            pending_settings_update = Some((fid, edited_name, edited_settings));
                        }
                    } else {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                RichText::new(tr(
                                    lang,
                                    "Add or select a filter on the left to adjust its parameters.",
                                ))
                                .color(TEXT_MUTED),
                            );
                        });
                    }
                });
        });

    // Apply queued mutations cleanly to StudioEngine and sync runtime.
    if let Some(spec) = pending_add {
        let base_label = tr(lang, spec.label);
        let mut engine = runtime.engine.write();
        let unique_name = engine
            .get_source(source_id)
            .map(|s| unique_filter_name(base_label, &s.filters))
            .unwrap_or_else(|| base_label.to_owned());
        let mut record = FilterRecord::new(spec.type_id, unique_name, spec.is_audio);
        record.settings = default_filter_settings(spec.type_id);
        let new_id = record.id;
        if engine.add_filter(source_id, record).is_ok() {
            selected_filter = Some(new_id);
            sync_needed = true;
        }
    }

    if let Some(fid) = pending_remove {
        let mut engine = runtime.engine.write();
        if engine.remove_filter(source_id, fid).is_ok() {
            if selected_filter == Some(fid) {
                selected_filter = None;
            }
            sync_needed = true;
        }
    }

    if let Some((fid, enabled)) = pending_toggle {
        let mut engine = runtime.engine.write();
        if engine.set_filter_enabled(source_id, fid, enabled).is_ok() {
            sync_needed = true;
        }
    }

    if let Some((fid, new_idx)) = pending_reorder {
        let mut engine = runtime.engine.write();
        if engine.reorder_filter(source_id, fid, new_idx).is_ok() {
            sync_needed = true;
        }
    }

    if let Some((fid, type_id)) = pending_reset {
        let mut engine = runtime.engine.write();
        if let Some(src) = engine.get_source_mut(source_id)
            && let Some(flt) = src.get_filter_mut(fid)
        {
            flt.settings = default_filter_settings(&type_id);
            sync_needed = true;
        }
    }

    if let Some((fid, new_name, new_settings)) = pending_settings_update {
        let mut engine = runtime.engine.write();
        if let Some(src) = engine.get_source_mut(source_id)
            && let Some(flt) = src.get_filter_mut(fid)
        {
            if !new_name.trim().is_empty() {
                flt.name = new_name;
            }
            flt.settings = new_settings;
            sync_needed = true;
        }
    }

    if sync_needed {
        runtime.sync_source_filters(source_id);
    }

    // Update UiState selected filter index to match selected_filter.
    if let Some(fid) = selected_filter {
        let engine = runtime.engine.read();
        if let Some(src) = engine.get_source(source_id)
            && let Some(pos) = src.filters.iter().position(|f| f.id == fid)
        {
            ui_state.filter_selected_idx = pos;
        }
    } else {
        ui_state.filter_selected_idx = 0;
    }

    if !open || close_clicked {
        runtime.save_all_async();
        ui_state.filters_source = None;
    }
}

/// Renders one category section (`Audio Filters` or `Effect Filters`) with toolbar.
#[allow(clippy::too_many_arguments)]
fn render_filter_section(
    ui: &mut egui::Ui,
    title: &str,
    is_audio: bool,
    specs: &[BuiltinFilterSpec],
    all_filters: &[FilterRecord],
    selected_filter: &mut Option<FilterId>,
    pending_add: &mut Option<BuiltinFilterSpec>,
    pending_remove: &mut Option<FilterId>,
    pending_toggle: &mut Option<(FilterId, bool)>,
    pending_reorder: &mut Option<(FilterId, usize)>,
) {
    let lang = active_language(ui.ctx());
    let section_indices: Vec<usize> = all_filters
        .iter()
        .enumerate()
        .filter(|(_, f)| f.is_audio == is_audio)
        .map(|(idx, _)| idx)
        .collect();

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong());
        ui.separator();

        if section_indices.is_empty() {
            ui.label(
                RichText::new(tr(lang, "No filters added"))
                    .small()
                    .color(TEXT_MUTED),
            );
        } else {
            for &global_idx in &section_indices {
                let flt = &all_filters[global_idx];
                let is_sel = *selected_filter == Some(flt.id);
                ui.horizontal(|ui| {
                    let (eye_icon, eye_col, eye_tip) = if flt.enabled {
                        (Icon::EyeOpen, GREEN, tr(lang, "Hide filter"))
                    } else {
                        (Icon::EyeClosed, TEXT_MUTED, tr(lang, "Show filter"))
                    };
                    if inline_icon_button(ui, Vec2::new(20.0, 20.0), eye_icon, eye_col, eye_tip)
                        .clicked()
                    {
                        *pending_toggle = Some((flt.id, !flt.enabled));
                    }
                    let resp = ui.selectable_label(is_sel, &flt.name);
                    if resp.clicked() {
                        *selected_filter = Some(flt.id);
                    }
                });
            }
        }

        ui.separator();

        let sel_section_pos = selected_filter
            .and_then(|fid| section_indices.iter().position(|&gi| all_filters[gi].id == fid));

        ui.horizontal(|ui| {
            let btn_size = Vec2::new(24.0, 22.0);
            let add_resp = icon_button(ui, btn_size, Icon::Plus, TEXT, tr(lang, "Add filter"));
            let add_popup_id = ui.scope_id().with(("robs_filter_add_popup", is_audio));
            egui::Popup::from_toggle_button_response(&add_resp)
                .id(add_popup_id)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(170.0);
                    for &spec in specs {
                        if ui.button(tr(lang, spec.label)).clicked() {
                            *pending_add = Some(spec);
                            ui.close();
                        }
                    }
                });

            let has_sel = sel_section_pos.is_some();
            let remove_col = if has_sel { TEXT } else { TEXT_MUTED };
            if ui
                .add_enabled_ui(has_sel, |ui| {
                    icon_button(
                        ui,
                        btn_size,
                        Icon::Minus,
                        remove_col,
                        tr(lang, "Remove selected filter"),
                    )
                })
                .inner
                .clicked()
                && let Some(fid) = *selected_filter
            {
                *pending_remove = Some(fid);
            }

            let can_up = sel_section_pos.is_some_and(|p| p > 0);
            let up_col = if can_up { TEXT } else { TEXT_MUTED };
            if ui
                .add_enabled_ui(can_up, |ui| {
                    icon_button(
                        ui,
                        btn_size,
                        Icon::ArrowUp,
                        up_col,
                        tr(lang, "Move filter up"),
                    )
                })
                .inner
                .clicked()
                && let Some(pos) = sel_section_pos
            {
                let cur_id = all_filters[section_indices[pos]].id;
                let target_global = section_indices[pos - 1];
                *pending_reorder = Some((cur_id, target_global));
            }

            let can_down = sel_section_pos.is_some_and(|p| p + 1 < section_indices.len());
            let down_col = if can_down { TEXT } else { TEXT_MUTED };
            if ui
                .add_enabled_ui(can_down, |ui| {
                    icon_button(
                        ui,
                        btn_size,
                        Icon::ArrowDown,
                        down_col,
                        tr(lang, "Move filter down"),
                    )
                })
                .inner
                .clicked()
                && let Some(pos) = sel_section_pos
            {
                let cur_id = all_filters[section_indices[pos]].id;
                let target_global = section_indices[pos + 1];
                *pending_reorder = Some((cur_id, target_global));
            }
        });
    });
}

/// Renders live parameter controls for the selected filter type. Returns `true` if modified.
fn render_filter_params(
    ui: &mut egui::Ui,
    type_id: &str,
    s: &mut Settings,
    fid: FilterId,
    canvas_fps: f64,
) -> bool {
    let lang = active_language(ui.ctx());
    let mut changed = false;

    match type_id {
        "gain_filter" => {
            changed |= float_slider(ui, s, "db", "Gain", 0.0, -30.0..=30.0, " dB");
        }
        "invert_polarity_filter" => {
            ui.label(
                RichText::new(tr(
                    lang,
                    "Inverts audio waveform polarity by 180 degrees (multiplies samples by -1.0). No parameters required.",
                ))
                .color(TEXT_MUTED),
            );
        }
        "compressor_filter" => {
            changed |= float_slider(ui, s, "ratio", "Ratio (X:1)", 10.0, 1.0..=32.0, ":1");
            changed |= float_slider(ui, s, "threshold", "Threshold", -18.0, -60.0..=0.0, " dB");
            changed |= float_slider(ui, s, "attack_time", "Attack", 6.0, 1.0..=500.0, " ms");
            changed |= float_slider(ui, s, "release_time", "Release", 60.0, 1.0..=1000.0, " ms");
            changed |= float_slider(ui, s, "output_gain", "Output Gain", 0.0, -32.0..=32.0, " dB");
        }
        "limiter_filter" => {
            changed |= float_slider(ui, s, "threshold", "Threshold", -6.0, -60.0..=0.0, " dB");
            changed |= float_slider(ui, s, "release_time", "Release", 60.0, 1.0..=1000.0, " ms");
        }
        "noise_gate_filter" => {
            changed |= float_slider(
                ui,
                s,
                "close_threshold",
                "Close Threshold",
                -32.0,
                -96.0..=0.0,
                " dB",
            );
            changed |= float_slider(
                ui,
                s,
                "open_threshold",
                "Open Threshold",
                -26.0,
                -96.0..=0.0,
                " dB",
            );
            changed |=
                float_slider(ui, s, "attack_time", "Attack Time", 25.0, 0.0..=10000.0, " ms");
            changed |= float_slider(ui, s, "hold_time", "Hold Time", 200.0, 0.0..=10000.0, " ms");
            changed |= float_slider(
                ui,
                s,
                "release_time",
                "Release Time",
                150.0,
                0.0..=10000.0,
                " ms",
            );
        }
        "expander_filter" => {
            changed |= float_slider(ui, s, "ratio", "Ratio (X:1)", 2.0, 1.0..=20.0, ":1");
            changed |= float_slider(ui, s, "threshold", "Threshold", -40.0, -60.0..=0.0, " dB");
            changed |= float_slider(ui, s, "attack_time", "Attack", 10.0, 1.0..=100.0, " ms");
            changed |= float_slider(ui, s, "release_time", "Release", 50.0, 1.0..=1000.0, " ms");
            changed |= float_slider(ui, s, "output_gain", "Output Gain", 0.0, -32.0..=32.0, " dB");
            let mut det = if s.contains_key("detector") {
                s.get_string("detector")
            } else {
                "RMS".to_owned()
            };
            ui.horizontal(|ui| {
                ui.label(tr(lang, "Detection:"));
                egui::ComboBox::from_id_salt(("expander_det", fid))
                    .selected_text(tr(lang, &det))
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(&mut det, "RMS".to_owned(), tr(lang, "RMS"))
                            .changed()
                            || ui
                                .selectable_value(&mut det, "Peak".to_owned(), tr(lang, "Peak"))
                                .changed()
                        {
                            s.set_str("detector", det.clone());
                            changed = true;
                        }
                    });
            });
        }
        "upward_compressor_filter" => {
            changed |= float_slider(ui, s, "ratio", "Ratio", 0.5, 0.0..=1.0, "");
            changed |= float_slider(ui, s, "threshold", "Threshold", -20.0, -60.0..=0.0, " dB");
            changed |= float_slider(ui, s, "attack_time", "Attack", 10.0, 1.0..=100.0, " ms");
            changed |= float_slider(ui, s, "release_time", "Release", 50.0, 1.0..=1000.0, " ms");
            changed |= float_slider(ui, s, "output_gain", "Output Gain", 0.0, -32.0..=32.0, " dB");
            changed |= float_slider(ui, s, "knee_width", "Knee Width", 10.0, 0.0..=20.0, " dB");
        }
        "basic_eq_filter" | "eq_filter" | "three_band_eq_filter" => {
            changed |= float_slider(ui, s, "low", "Low (< 800 Hz)", 0.0, -20.0..=20.0, " dB");
            changed |= float_slider(
                ui,
                s,
                "mid",
                "Mid (800 Hz - 5 kHz)",
                0.0,
                -20.0..=20.0,
                " dB",
            );
            changed |= float_slider(ui, s, "high", "High (> 5 kHz)", 0.0, -20.0..=20.0, " dB");
        }
        "noise_suppress_filter" | "noise_suppress_filter_v2" => {
            changed |= float_slider(
                ui,
                s,
                "suppress_level",
                "Suppression Level",
                -30.0,
                -60.0..=0.0,
                " dB",
            );
            changed |= float_slider(
                ui,
                s,
                "noise_floor_adapt_rate",
                "Noise Floor Adaptation",
                0.05,
                0.001..=0.5,
                "",
            );
        }
        "chroma_key_filter" | "chroma_key_filter_v2" => {
            changed |= render_key_color_controls(ui, s, fid);
            changed |= int_slider(ui, s, "similarity", "Similarity", 400, 1..=1000, "");
            changed |= int_slider(ui, s, "smoothness", "Smoothness", 80, 1..=1000, "");
            changed |= int_slider(ui, s, "spill", "Key Color Spill Reduction", 100, 1..=1000, "");
            changed |= float_slider(ui, s, "opacity", "Opacity", 1.0, 0.0..=1.0, "");
            changed |= float_slider(ui, s, "contrast", "Contrast", 0.0, -2.0..=2.0, "");
            changed |= float_slider(ui, s, "brightness", "Brightness", 0.0, -1.0..=1.0, "");
            changed |= float_slider(ui, s, "gamma", "Gamma", 0.0, -3.0..=3.0, "");
        }
        "color_key_filter" | "color_key_filter_v2" => {
            changed |= render_key_color_controls(ui, s, fid);
            changed |= int_slider(ui, s, "similarity", "Similarity", 80, 1..=1000, "");
            changed |= int_slider(ui, s, "smoothness", "Smoothness", 50, 1..=1000, "");
            changed |= float_slider(ui, s, "opacity", "Opacity", 1.0, 0.0..=1.0, "");
            changed |= float_slider(ui, s, "contrast", "Contrast", 0.0, -2.0..=2.0, "");
            changed |= float_slider(ui, s, "brightness", "Brightness", 0.0, -1.0..=1.0, "");
            changed |= float_slider(ui, s, "gamma", "Gamma", 0.0, -3.0..=3.0, "");
        }
        "luma_key_filter" | "luma_key_filter_v2" => {
            changed |= float_slider(ui, s, "luma_max", "Luma Max", 1.0, 0.0..=1.0, "");
            changed |=
                float_slider(ui, s, "luma_max_smooth", "Luma Max Smooth", 0.0, 0.0..=1.0, "");
            changed |= float_slider(ui, s, "luma_min", "Luma Min", 0.0, 0.0..=1.0, "");
            changed |=
                float_slider(ui, s, "luma_min_smooth", "Luma Min Smooth", 0.0, 0.0..=1.0, "");
        }
        "color_filter" | "color_filter_v2" => {
            changed |= float_slider(ui, s, "gamma", "Gamma", 0.0, -3.0..=3.0, "");
            changed |= float_slider(ui, s, "contrast", "Contrast", 0.0, -2.0..=2.0, "");
            changed |= float_slider(ui, s, "brightness", "Brightness", 0.0, -1.0..=1.0, "");
            changed |= float_slider(ui, s, "saturation", "Saturation", 0.0, -1.0..=5.0, "");
            changed |= float_slider(ui, s, "hue_shift", "Hue Shift", 0.0, -180.0..=180.0, " deg");
            changed |= float_slider(ui, s, "opacity", "Opacity", 1.0, 0.0..=1.0, "");
            changed |= color_row(ui, s, "color_multiply", "Color Multiply", 0xFFFF_FFFF);
            changed |= color_row(ui, s, "color_add", "Color Add", 0xFF00_0000);
        }
        "clut_filter" | "color_grade_filter" => {
            changed |= path_row(ui, s, "image_path", "LUT File (.cube / .png)", &["cube", "png"]);
            changed |= float_slider(ui, s, "clut_amount", "Amount", 1.0, 0.0..=1.0, "");
        }
        "crop_filter" => {
            changed |= int_drag(ui, s, "left", "Left", 0, -4096..=4096, " px");
            changed |= int_drag(ui, s, "top", "Top", 0, -4096..=4096, " px");
            changed |= int_drag(ui, s, "right", "Right", 0, -4096..=4096, " px");
            changed |= int_drag(ui, s, "bottom", "Bottom", 0, -4096..=4096, " px");
        }
        "sharpness_filter" | "sharpness_filter_v2" => {
            changed |= float_slider(ui, s, "sharpness", "Sharpness", 0.08, 0.0..=1.0, "");
        }
        "scroll_filter" => {
            changed |=
                float_slider(ui, s, "speed_x", "Horizontal Speed", 0.0, -500.0..=500.0, " px/s");
            changed |=
                float_slider(ui, s, "speed_y", "Vertical Speed", 0.0, -500.0..=500.0, " px/s");
            let mut loop_wrap = if s.contains_key("loop") {
                s.get_bool("loop")
            } else {
                true
            };
            if ui.checkbox(&mut loop_wrap, tr(lang, "Loop")).changed() {
                s.set_bool("loop", loop_wrap);
                changed = true;
            }
        }
        "mask_filter" | "mask_filter_v2" => {
            let modes = [
                ("mask_color_filter.effect", "Alpha Mask (Color Channel)"),
                ("mask_alpha_filter.effect", "Alpha Mask (Alpha Channel)"),
                ("blend_mul_filter.effect", "Blend (Multiply)"),
                ("blend_add_filter.effect", "Blend (Addition)"),
                ("blend_sub_filter.effect", "Blend (Subtraction)"),
            ];
            let cur = if s.contains_key("type") {
                s.get_string("type")
            } else {
                "mask_color_filter.effect".to_owned()
            };
            let cur_lbl = modes
                .iter()
                .find(|(id, _)| *id == cur)
                .map_or("Alpha Mask (Color Channel)", |(_, l)| *l);
            ui.horizontal(|ui| {
                ui.label(tr(lang, "Type:"));
                egui::ComboBox::from_id_salt(("mask_mode", fid))
                    .selected_text(tr(lang, cur_lbl))
                    .show_ui(ui, |ui| {
                        for &(id, label) in &modes {
                            if ui.selectable_label(cur == id, tr(lang, label)).clicked() {
                                s.set_str("type", id);
                                changed = true;
                            }
                        }
                    });
            });
            changed |= path_row(ui, s, "image_path", "Path", &["png", "jpg", "bmp", "webp"]);
            changed |= color_row(ui, s, "color", "Color", 0xFFFF_FFFF);
            changed |= float_slider(ui, s, "opacity", "Opacity", 1.0, 0.0..=1.0, "");
        }
        "hdr_tonemap_filter" => {
            let mut method = s.get_i64("tonemap_method");
            ui.horizontal(|ui| {
                ui.label(tr(lang, "Tone Mapping Method:"));
                egui::ComboBox::from_id_salt(("hdr_tm_method", fid))
                    .selected_text(if method == 1 {
                        "MaxRGB (ITU-R BT.2390)"
                    } else {
                        "Reinhard"
                    })
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut method, 0, "Reinhard").changed()
                            || ui
                                .selectable_value(&mut method, 1, "MaxRGB (ITU-R BT.2390)")
                                .changed()
                        {
                            s.set_i64("tonemap_method", method);
                            changed = true;
                        }
                    });
            });
            changed |=
                float_slider(ui, s, "sdr_white_nits", "SDR White Level", 300.0, 80.0..=1000.0, " nits");
            changed |= float_slider(
                ui,
                s,
                "hdr_input_maximum_nits",
                "HDR Input Maximum",
                1000.0,
                100.0..=10000.0,
                " nits",
            );
            changed |= float_slider(
                ui,
                s,
                "sdr_output_maximum_nits",
                "SDR Output Maximum",
                300.0,
                80.0..=1000.0,
                " nits",
            );
        }
        "frame_blending_filter" | "hasteclip_frame_blending" => {
            let options = frame_blend_fps_options(canvas_fps);
            let raw_fps = if s.contains_key("blend_fps") {
                s.get_i64("blend_fps")
            } else {
                240
            };
            let snapped = snap_blend_fps(raw_fps, canvas_fps);
            let mut shape = FrameBlendShape::from_i64(s.get_i64("blend_shape"));

            ui.horizontal(|ui| {
                ui.label(tr(lang, "Frame blending:"));
                if options.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "Canvas FPS ({canvas_fps:.0}) is too high to blend (max {MAX_FRAME_BLEND_FPS} fps)."
                        ))
                        .color(TEXT_MUTED),
                    );
                } else {
                    let (cur_fps, cur_mult) = snapped.unwrap_or(options[0]);
                    egui::ComboBox::from_id_salt(("frame_blend_fps", fid))
                        .selected_text(format!("{cur_fps} fps ({cur_mult}x)"))
                        .show_ui(ui, |ui| {
                            for &(fps, mult) in &options {
                                let label = format!("{fps} fps ({mult}x)");
                                if ui.selectable_label(cur_fps == fps, label).clicked() {
                                    s.set_i64("blend_fps", i64::from(fps));
                                    changed = true;
                                }
                            }
                        });
                }
            });
            ui.label(
                RichText::new(
                    "Captures multiple sub-frames per output frame and averages them in linear light for smooth motion blur (whole multiples of canvas FPS).",
                )
                .small()
                .color(TEXT_MUTED),
            );
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label(tr(lang, "Blend:"));
                let shape_lbl = match shape {
                    FrameBlendShape::Even => "Even",
                    FrameBlendShape::Soft => "Soft",
                };
                egui::ComboBox::from_id_salt(("frame_blend_shape", fid))
                    .selected_text(shape_lbl)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(&mut shape, FrameBlendShape::Even, "Even")
                            .changed()
                            || ui
                                .selectable_value(&mut shape, FrameBlendShape::Soft, "Soft")
                                .changed()
                        {
                            s.set_i64("blend_shape", shape.as_i64());
                            changed = true;
                        }
                    });
            });
            ui.label(
                RichText::new(match shape {
                    FrameBlendShape::Even => {
                        "Even: all sub-frames in each frame are weighed equally — crisp shutter window with no bleed between frames."
                    }
                    FrameBlendShape::Soft => {
                        "Soft: middle of each frame counts most, fading smoothly into adjacent frames for softer motion handoff."
                    }
                })
                .small()
                .color(TEXT_MUTED),
            );
            if let Some((fps, mult)) = snapped {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Active: blending {mult} pictures a frame ({fps} fps -> {canvas_fps:.0} fps, {}).",
                        if shape == FrameBlendShape::Soft {
                            "Soft"
                        } else {
                            "Even"
                        }
                    ))
                    .small()
                    .color(GREEN),
                );
            }
        }
        _ => {
            ui.label(
                RichText::new(if lang.is_zh() {
                    format!("自定义/第三方滤镜 `{type_id}` — 设置已原样保留。")
                } else {
                    format!("Custom/third-party filter `{type_id}` - settings preserved verbatim.")
                })
                .color(TEXT_MUTED),
            );
        }
    }

    changed
}

fn render_key_color_controls(ui: &mut egui::Ui, s: &mut Settings, fid: FilterId) -> bool {
    let lang = active_language(ui.ctx());
    let mut changed = false;
    let cur = if s.contains_key("key_color_type") {
        s.get_string("key_color_type")
    } else {
        "green".to_owned()
    };
    let presets = [
        ("green", "Green"),
        ("blue", "Blue"),
        ("magenta", "Magenta"),
        ("custom", "Custom Color"),
    ];
    let cur_lbl = presets
        .iter()
        .find(|(id, _)| *id == cur)
        .map_or("Green", |(_, l)| *l);

    ui.horizontal(|ui| {
        ui.label(tr(lang, "Key Color Type:"));
        egui::ComboBox::from_id_salt(("key_color_type", fid))
            .selected_text(tr(lang, cur_lbl))
            .show_ui(ui, |ui| {
                for &(id, label) in &presets {
                    if ui.selectable_label(cur == id, tr(lang, label)).clicked() {
                        s.set_str("key_color_type", id);
                        changed = true;
                    }
                }
            });
    });

    if cur == "custom" {
        changed |= color_row(ui, s, "key_color", "Key Color", 0xFF00_FF00);
    }

    changed
}

fn float_slider(
    ui: &mut egui::Ui,
    s: &mut Settings,
    key: &str,
    label: &str,
    default: f64,
    range: std::ops::RangeInclusive<f64>,
    suffix: &str,
) -> bool {
    let lang = active_language(ui.ctx());
    let mut val = if s.contains_key(key) {
        s.get_f64(key)
    } else {
        default
    };
    val = val.clamp(*range.start(), *range.end());
    let old = val;
    ui.horizontal(|ui| {
        ui.label(if lang.is_zh() {
            format!("{}：", tr(lang, label))
        } else {
            format!("{label}:")
        });
        let mut slider = egui::Slider::new(&mut val, range);
        if !suffix.is_empty() {
            slider = slider.suffix(suffix);
        }
        ui.add(slider);
    });
    if (val - old).abs() > f64::EPSILON {
        s.set_f64(key, val);
        true
    } else {
        false
    }
}

fn int_slider(
    ui: &mut egui::Ui,
    s: &mut Settings,
    key: &str,
    label: &str,
    default: i64,
    range: std::ops::RangeInclusive<i64>,
    suffix: &str,
) -> bool {
    let lang = active_language(ui.ctx());
    let mut val = if s.contains_key(key) {
        s.get_i64(key)
    } else {
        default
    };
    val = val.clamp(*range.start(), *range.end());
    let old = val;
    ui.horizontal(|ui| {
        ui.label(if lang.is_zh() {
            format!("{}：", tr(lang, label))
        } else {
            format!("{label}:")
        });
        let mut slider = egui::Slider::new(&mut val, range);
        if !suffix.is_empty() {
            slider = slider.suffix(suffix);
        }
        ui.add(slider);
    });
    if val != old {
        s.set_i64(key, val);
        true
    } else {
        false
    }
}

fn int_drag(
    ui: &mut egui::Ui,
    s: &mut Settings,
    key: &str,
    label: &str,
    default: i64,
    range: std::ops::RangeInclusive<i64>,
    suffix: &str,
) -> bool {
    let lang = active_language(ui.ctx());
    let mut val = if s.contains_key(key) {
        s.get_i64(key)
    } else {
        default
    };
    val = val.clamp(*range.start(), *range.end());
    let old = val;
    ui.horizontal(|ui| {
        ui.label(if lang.is_zh() {
            format!("{}：", tr(lang, label))
        } else {
            format!("{label}:")
        });
        let mut dv = egui::DragValue::new(&mut val).speed(1).range(range);
        if !suffix.is_empty() {
            dv = dv.suffix(suffix);
        }
        ui.add(dv);
    });
    if val != old {
        s.set_i64(key, val);
        true
    } else {
        false
    }
}

fn color_row(
    ui: &mut egui::Ui,
    s: &mut Settings,
    key: &str,
    label: &str,
    default_abgr: u32,
) -> bool {
    let lang = active_language(ui.ctx());
    let raw = if s.contains_key(key) {
        s.get_color(key)
    } else {
        default_abgr
    };
    let [r, g, b, a] = unpack_color(raw, ColorByteOrder::Abgr);
    let mut srgba = Color32::from_rgba_unmultiplied(r, g, b, a);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(if lang.is_zh() {
            format!("{}：", tr(lang, label))
        } else {
            format!("{label}:")
        });
        if egui::color_picker::color_edit_button_srgba(
            ui,
            &mut srgba,
            egui::color_picker::Alpha::Opaque,
        )
        .changed()
        {
            s.set_color(
                key,
                pack_color([srgba.r(), srgba.g(), srgba.b(), 255], ColorByteOrder::Abgr),
            );
            changed = true;
        }
    });
    changed
}

fn path_row(
    ui: &mut egui::Ui,
    s: &mut Settings,
    key: &str,
    label: &str,
    extensions: &[&str],
) -> bool {
    let lang = active_language(ui.ctx());
    let mut val = s.get_string(key);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(if lang.is_zh() {
            format!("{}：", tr(lang, label))
        } else {
            format!("{label}:")
        });
        if ui
            .add(egui::TextEdit::singleline(&mut val).desired_width(220.0))
            .changed()
        {
            s.set_str(key, val.clone());
            changed = true;
        }
        if ui.button(tr(lang, "Browse...")).clicked() {
            let mut dlg = rfd::FileDialog::new();
            if !extensions.is_empty() {
                dlg = dlg.add_filter(tr(lang, "Supported Files"), extensions);
            }
            if let Some(path) = dlg.pick_file() {
                s.set_str(key, path.display().to_string());
                changed = true;
            }
        }
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_and_video_filter_catalogs_cover_all_builtin_filters() {
        assert_eq!(AUDIO_FILTER_SPECS.len(), 9);
        assert_eq!(VIDEO_FILTER_SPECS.len(), 11);
        assert!(AUDIO_FILTER_SPECS.iter().all(|s| s.is_audio));
        assert!(VIDEO_FILTER_SPECS.iter().all(|s| !s.is_audio));

        for spec in AUDIO_FILTER_SPECS.iter().chain(VIDEO_FILTER_SPECS.iter()) {
            assert!(!spec.type_id.is_empty());
            assert!(!spec.label.is_empty());
            let _defaults = default_filter_settings(spec.type_id);
        }
    }

    #[test]
    fn default_filter_settings_match_gpu_and_audio_contracts() {
        let comp = default_filter_settings("compressor_filter");
        assert!((comp.get_f64("ratio") - 10.0).abs() < 1e-6);
        assert!((comp.get_f64("threshold") - (-18.0)).abs() < 1e-6);

        let ns = default_filter_settings("noise_suppress_filter");
        assert!((ns.get_f64("suppress_level") - (-30.0)).abs() < 1e-6);
        assert!((ns.get_f64("noise_floor_adapt_rate") - 0.05).abs() < 1e-6);

        let chroma = default_filter_settings("chroma_key_filter");
        assert_eq!(chroma.get_str("key_color_type"), "green");
        assert_eq!(chroma.get_i64("similarity"), 400);

        let color = default_filter_settings("color_filter");
        assert!((color.get_f64("opacity") - 1.0).abs() < 1e-6);
        assert_eq!(color.get_color("color_multiply"), 0xFFFF_FFFF);
    }

    #[test]
    fn unique_filter_name_deduplicates_incrementally() {
        let mut existing = Vec::new();
        let n1 = unique_filter_name("Gain", &existing);
        assert_eq!(n1, "Gain");
        existing.push(FilterRecord::new("gain_filter", n1, true));

        let n2 = unique_filter_name("Gain", &existing);
        assert_eq!(n2, "Gain 2");
        existing.push(FilterRecord::new("gain_filter", n2, true));

        let n3 = unique_filter_name("Gain", &existing);
        assert_eq!(n3, "Gain 3");
    }
}
