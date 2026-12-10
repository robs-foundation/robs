//! OBS Studio 28+ Yami Controls dock containing stacked full-width action buttons for
//! Streaming, Recording (with Pause/Resume), Replay Buffer (with Save), Virtual Camera
//! (with adjacent Settings cog), Studio Mode, Settings, and Exit.

use egui::{
    Align2, CornerRadius, FontId, Frame, Response, ScrollArea, Sense, Stroke, StrokeKind, Vec2,
};

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::{SettingsTab, UiState};
use crate::theme;

/// Uniform height in logical pixels for stacked OBS Studio Yami control buttons.
const CONTROL_BUTTON_HEIGHT: f32 = 28.0;

/// Uniform vertical and horizontal spacing in logical pixels between control buttons.
const CONTROL_BUTTON_SPACING: f32 = 4.0;

/// Returns the label for the primary streaming toggle button.
#[must_use]
pub const fn stream_button_label(streaming: bool) -> &'static str {
    if streaming {
        "Stop Streaming"
    } else {
        "Start Streaming"
    }
}

/// Returns the label for the primary recording toggle button.
#[must_use]
pub const fn record_button_label(recording: bool) -> &'static str {
    if recording {
        "Stop Recording"
    } else {
        "Start Recording"
    }
}

/// Returns the label for the adjacent recording pause/resume button.
#[must_use]
pub const fn pause_button_label(paused: bool) -> &'static str {
    if paused {
        "Resume"
    } else {
        "Pause"
    }
}

/// Returns the label for the primary replay buffer toggle button.
#[must_use]
pub const fn replay_button_label(active: bool) -> &'static str {
    if active {
        "Stop Replay Buffer"
    } else {
        "Start Replay Buffer"
    }
}

/// Returns the label for the virtual camera toggle button.
#[must_use]
pub const fn virtual_cam_button_label(active: bool) -> &'static str {
    if active {
        "Stop Virtual Camera"
    } else {
        "Start Virtual Camera"
    }
}

/// Snapshot of live output and Studio Mode flags read from the engine.
struct ControlsSnapshot {
    streaming: bool,
    recording: bool,
    recording_paused: bool,
    replay_buffer_active: bool,
    virtual_cam_active: bool,
    studio_mode: bool,
}

/// Renders a clean theme-aware OBS Studio full-width control button using the active
/// [`theme::ThemePalette`] for resting, hover, pressed, and active accent states.
fn render_control_button(
    ui: &mut egui::Ui,
    size: Vec2,
    label: &str,
    active: bool,
) -> Response {
    let palette = theme::active_palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let is_pressed = response.is_pointer_button_down_on();
        let is_accent = active || is_pressed;
        let fill = if active {
            if response.hovered() {
                palette.primary_light
            } else {
                palette.primary
            }
        } else if is_pressed {
            palette.primary
        } else if response.hovered() {
            palette.button_hover
        } else {
            palette.input_bg
        };

        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), fill);

        let stroke_color = if is_accent {
            palette.primary_light
        } else if response.hovered() {
            palette.input_border
        } else {
            palette.subtle_border
        };
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, stroke_color),
            StrokeKind::Inside,
        );

        let text_color = if is_accent {
            palette.text_on_primary
        } else {
            palette.text
        };
        let clip_rect = rect.shrink2(Vec2::new(6.0, 0.0));
        let clip_painter = ui.painter_at(clip_rect);
        clip_painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            text_color,
        );
    }
    response
}

/// Renders a compact square theme-aware OBS button containing a centered vector icon
/// (used for the Virtual Camera settings gear button beside `Start Virtual Camera`).
fn render_control_square_icon_button(
    ui: &mut egui::Ui,
    size: Vec2,
    icon: Icon,
    tooltip: &str,
) -> Response {
    let palette = theme::active_palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let is_pressed = response.is_pointer_button_down_on();
        let fill = if is_pressed {
            palette.primary
        } else if response.hovered() {
            palette.button_hover
        } else {
            palette.input_bg
        };

        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), fill);

        let stroke_color = if is_pressed {
            palette.primary_light
        } else if response.hovered() {
            palette.input_border
        } else {
            palette.subtle_border
        };
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, stroke_color),
            StrokeKind::Inside,
        );

        let icon_color = if is_pressed {
            palette.text_on_primary
        } else {
            palette.text
        };
        let icon_rect = rect.shrink(6.5);
        paint_icon(painter, icon_rect, icon, icon_color);
    }
    response.on_hover_text(tooltip)
}

/// Renders the OBS Studio Yami Controls dock with stacked `28px` full-width buttons inside
/// a bounded vertical [`ScrollArea`] so it never overflows or pushes dock height.
///
/// Button order (exact OBS Studio layout):
/// 1. `Start Streaming` / `Stop Streaming`
/// 2. `Start Recording` / `Stop Recording` (with compact `Pause` / `Resume` button while recording)
/// 3. `Start Replay Buffer` / `Stop Replay Buffer` (with compact `Save` button while active)
/// 4. `Start Virtual Camera` / `Stop Virtual Camera` + compact square `Gear` button on the right
/// 5. `Studio Mode`
/// 6. `Settings`
/// 7. `Exit`
pub fn render(ui: &mut egui::Ui, runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let lang = active_language(ui.ctx());
    let snap = {
        let engine = runtime.engine.read();
        ControlsSnapshot {
            streaming: engine.streaming,
            recording: engine.recording,
            recording_paused: engine.recording_paused,
            replay_buffer_active: engine.replay_buffer_active,
            virtual_cam_active: engine.virtual_cam_active,
            studio_mode: engine.global.ui.studio_mode,
        }
    };

    egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("robs_controls_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = CONTROL_BUTTON_SPACING;
                    let full_width = (ui.available_width() - 2.0).max(60.0);
                    let gap = CONTROL_BUTTON_SPACING;

                    // 1. Start / Stop Streaming
                    if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, stream_button_label(snap.streaming)),
                        snap.streaming,
                    )
                    .clicked()
                    {
                        if snap.streaming {
                            runtime.stop_streaming();
                            ui_state.set_status(tr(lang, "Streaming stopped"));
                        } else {
                            match runtime.start_streaming() {
                                Ok(()) => ui_state.set_status(tr(lang, "Streaming started")),
                                Err(err) => ui_state.set_status(err),
                            }
                        }
                    }

                    // 2. Start / Stop Recording (+ compact Pause / Resume on right while recording)
                    let finalizing_recording = runtime.is_finalizing_recording();
                    if snap.recording {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            let max_pause = ((full_width - gap) * 0.45).max(36.0);
                            let pause_w = (full_width * 0.30).clamp(48.0, 74.0).min(max_pause);
                            let main_w = (full_width - pause_w - gap).max(20.0);

                            if render_control_button(
                                ui,
                                Vec2::new(main_w, CONTROL_BUTTON_HEIGHT),
                                tr(lang, record_button_label(true)),
                                true,
                            )
                            .clicked()
                            {
                                match runtime.stop_recording() {
                                    Ok(msg) => ui_state.set_status(msg),
                                    Err(err) => ui_state.set_status(err),
                                }
                            }

                            if render_control_button(
                                ui,
                                Vec2::new(pause_w, CONTROL_BUTTON_HEIGHT),
                                tr(lang, pause_button_label(snap.recording_paused)),
                                snap.recording_paused,
                            )
                            .clicked()
                            {
                                runtime.toggle_pause_recording();
                            }
                        });
                    } else if finalizing_recording {
                        let _ = render_control_button(
                            ui,
                            Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                            tr(lang, "Stopping Recording..."),
                            true,
                        );
                    } else if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, record_button_label(false)),
                        false,
                    )
                    .clicked()
                    {
                        match runtime.start_recording() {
                            Ok(path) => {
                                ui_state.set_status(if lang.is_zh() {
                                    format!("正在录制至 {}", path.display())
                                } else {
                                    format!("Recording to {}", path.display())
                                });
                            }
                            Err(err) => ui_state.set_status(err),
                        }
                    }

                    // 3. Start / Stop Replay Buffer (+ compact Save button while active)
                    if snap.replay_buffer_active {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            let max_save = ((full_width - gap) * 0.45).max(36.0);
                            let save_w = (full_width * 0.28).clamp(44.0, 68.0).min(max_save);
                            let main_w = (full_width - save_w - gap).max(20.0);

                            if render_control_button(
                                ui,
                                Vec2::new(main_w, CONTROL_BUTTON_HEIGHT),
                                tr(lang, replay_button_label(true)),
                                true,
                            )
                            .clicked()
                            {
                                runtime.toggle_replay_buffer();
                                ui_state.set_status(tr(lang, "Replay Buffer stopped"));
                            }

                            if render_control_button(
                                ui,
                                Vec2::new(save_w, CONTROL_BUTTON_HEIGHT),
                                tr(lang, "Save"),
                                false,
                            )
                            .on_hover_text(tr(lang, "Save Replay Buffer to Disk"))
                            .clicked()
                            {
                                match runtime.save_replay_buffer() {
                                    Ok(path) => {
                                        let fname = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("replay.mp4");
                                        ui_state.set_status(if runtime.is_finalizing_recording() {
                                            if lang.is_zh() {
                                                format!("正在后台保存回放：{fname}...")
                                            } else {
                                                format!("Saving replay clip: {fname}...")
                                            }
                                        } else if lang.is_zh() {
                                            format!("已保存回放：{}", path.display())
                                        } else {
                                            format!("Saved replay: {}", path.display())
                                        });
                                    }
                                    Err(err) => ui_state.set_status(err),
                                }
                            }
                        });
                    } else if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, replay_button_label(false)),
                        false,
                    )
                    .clicked()
                    {
                        runtime.toggle_replay_buffer();
                        ui_state.set_status(tr(lang, "Replay Buffer started"));
                    }

                    // 4. Start / Stop Virtual Camera + compact square Gear button on right (exact OBS row)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        let gear_w = CONTROL_BUTTON_HEIGHT;
                        let main_w = (full_width - gear_w - gap).max(28.0);

                        if render_control_button(
                            ui,
                            Vec2::new(main_w, CONTROL_BUTTON_HEIGHT),
                            tr(lang, virtual_cam_button_label(snap.virtual_cam_active)),
                            snap.virtual_cam_active,
                        )
                        .clicked()
                        {
                            runtime.toggle_virtual_camera();
                        }

                        if render_control_square_icon_button(
                            ui,
                            Vec2::new(gear_w, CONTROL_BUTTON_HEIGHT),
                            Icon::Gear,
                            tr(lang, "Virtual Camera Settings"),
                        )
                        .clicked()
                        {
                            ui_state.settings_tab = SettingsTab::Video;
                            ui_state.show_settings = true;
                        }
                    });

                    // 5. Studio Mode
                    if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, "Studio Mode"),
                        snap.studio_mode,
                    )
                    .clicked()
                    {
                        runtime.engine.write().set_studio_mode(!snap.studio_mode);
                    }

                    // 6. Settings
                    if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, "Settings"),
                        ui_state.show_settings,
                    )
                    .clicked()
                    {
                        ui_state.show_settings = true;
                    }

                    // 7. Exit
                    if render_control_button(
                        ui,
                        Vec2::new(full_width, CONTROL_BUTTON_HEIGHT),
                        tr(lang, "Exit"),
                        false,
                    )
                    .clicked()
                    {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_button_labels_reflect_active_and_paused_states() {
        assert_eq!(stream_button_label(false), "Start Streaming");
        assert_eq!(stream_button_label(true), "Stop Streaming");

        assert_eq!(record_button_label(false), "Start Recording");
        assert_eq!(record_button_label(true), "Stop Recording");

        assert_eq!(pause_button_label(false), "Pause");
        assert_eq!(pause_button_label(true), "Resume");

        assert_eq!(replay_button_label(false), "Start Replay Buffer");
        assert_eq!(replay_button_label(true), "Stop Replay Buffer");

        assert_eq!(virtual_cam_button_label(false), "Start Virtual Camera");
        assert_eq!(virtual_cam_button_label(true), "Stop Virtual Camera");
    }
}
