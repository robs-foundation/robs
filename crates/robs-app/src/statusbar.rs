//! Bottom OBS Studio telemetry status bar.
//!
//! Renders a clean 28px OBS Yami strip at the bottom of the main window showing subtle status
//! notifications (or a compact `"WS :<port>"` badge when the WebSocket server is active) on the
//! left, and crisp right-aligned OBS telemetry (`LIVE: 00:00:00`, `REC: 00:00:00`,
//! `CPU: X.X%, XX.XX fps`, plus dropped frames and bitrate while streaming or recording).

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{ThemePalette, active_palette};
#[cfg(test)]
use crate::theme::{GREEN, RED, TEXT, YELLOW};

/// Fixed height (in logical pixels) of the OBS Studio bottom status bar.
pub const STATUS_BAR_HEIGHT: f32 = 28.0;

/// Muted neutral color used for idle status indicator icons and badges (default Yami).
#[cfg(test)]
const ICON_INACTIVE: egui::Color32 = egui::Color32::from_rgb(0x78, 0x7E, 0x8F);

/// Point-in-time snapshot of engine fields rendered by [`render_status_bar`].
#[derive(Clone, Copy, Debug)]
struct StatusSnapshot {
    streaming: bool,
    recording: bool,
    recording_paused: bool,
    cpu_usage_percent: f32,
    active_fps: f64,
    target_fps: f64,
    dropped_frames: u64,
    dropped_percent: f64,
    bitrate_kbps: f64,
}

/// Renders the fixed-height OBS Studio status bar.
///
/// Layout:
/// - **Left**: subtle transient status text when active, otherwise a compact `"WS :<port>"`
///   badge when the embedded WebSocket v5 server is running.
/// - **Right** (separated by clean vertical dividers):
///   `[Broadcast icon] LIVE: 00:00:00` | `[Record icon] REC: 00:00:00` |
///   `CPU: X.X%, XX.XX fps` (with dropped frames and bitrate prepended only while streaming
///   or recording is active).
pub fn render_status_bar(ui: &mut egui::Ui, runtime: &StudioRuntime, ui_state: &UiState) {
    let snap = {
        let engine = runtime.engine.read();
        let t = &engine.telemetry;
        let active_bitrate = if engine.streaming {
            t.stream.bitrate_kbps
        } else if engine.recording {
            t.record.bitrate_kbps
        } else {
            0.0
        };
        StatusSnapshot {
            streaming: engine.streaming,
            recording: engine.recording,
            recording_paused: engine.recording_paused,
            cpu_usage_percent: t.cpu_usage_percent,
            active_fps: t.active_fps,
            target_fps: t.target_fps,
            dropped_frames: t.stream.dropped_frames,
            dropped_percent: t.stream.dropped_percent(),
            bitrate_kbps: active_bitrate,
        }
    };

    let live_hms = runtime.streaming_elapsed_hms();
    let rec_hms = runtime.recording_elapsed_hms();
    let status_text = ui_state.current_status_text();
    let ws_badge = runtime
        .websocket_running
        .then(|| format_ws_badge(runtime.websocket_addr.as_deref()));

    let pal = active_palette(ui.ctx());
    let lang = active_language(ui.ctx());

    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;

        // Left region: subtle status text or active WebSocket badge (zero idle clutter).
        if let Some(message) = status_text {
            ui.label(
                egui::RichText::new(message)
                    .color(pal.text_muted)
                    .size(12.0),
            );
        } else if let Some(badge) = ws_badge {
            paint_status_dot(ui, pal.green);
            ui.label(
                egui::RichText::new(badge)
                    .color(pal.text_muted)
                    .monospace()
                    .size(11.5),
            );
        }

        // Right-aligned OBS telemetry segments (emitted right-to-left).
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // 1. Combined OBS-style "CPU: X.X%, XX.XX fps" readout with per-metric health color.
            let fps_color = fps_health_color_for(&pal, snap.active_fps, snap.target_fps);
            let cpu_color = cpu_usage_color_for(&pal, snap.cpu_usage_percent);
            if fps_color == cpu_color {
                ui.label(
                    egui::RichText::new(format_cpu_fps(snap.cpu_usage_percent, snap.active_fps))
                        .color(cpu_color)
                        .size(12.0),
                );
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(
                        egui::RichText::new(format_fps_compact(snap.active_fps))
                            .color(fps_color)
                            .size(12.0),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "{}, ",
                            format_cpu_percent(snap.cpu_usage_percent)
                        ))
                        .color(cpu_color)
                        .size(12.0),
                    );
                });
            }

            ui.separator();

            // 2. [Record icon] REC: 00:00:00 (+ PAUSED tag when paused)
            if snap.recording && snap.recording_paused {
                ui.label(
                    egui::RichText::new(tr(lang, "(PAUSED)"))
                        .color(pal.yellow)
                        .strong()
                        .size(11.5),
                );
            }
            let rec_text_color = if snap.recording {
                pal.text
            } else {
                pal.text_muted
            };
            let rec_icon_color = if snap.recording {
                if snap.recording_paused {
                    pal.yellow
                } else {
                    pal.red
                }
            } else {
                pal.icon_inactive
            };
            let rec_prefix = lang.pick("REC:", "录制：");
            ui.label(
                egui::RichText::new(format!("{rec_prefix} {rec_hms}"))
                    .color(rec_text_color)
                    .size(12.0),
            );
            paint_status_icon(ui, Icon::Record, rec_icon_color);

            ui.separator();

            // 3. [Broadcast icon] LIVE: 00:00:00
            let live_text_color = if snap.streaming {
                pal.text
            } else {
                pal.text_muted
            };
            let live_icon_color = if snap.streaming {
                pal.red
            } else {
                pal.icon_inactive
            };
            let live_prefix = lang.pick("LIVE:", "直播：");
            ui.label(
                egui::RichText::new(format!("{live_prefix} {live_hms}"))
                    .color(live_text_color)
                    .size(12.0),
            );
            paint_status_icon(ui, Icon::Broadcast, live_icon_color);

            // 4. Bitrate + health indicator (only shown while streaming or recording is active).
            if snap.streaming || snap.recording {
                ui.separator();
                let bitrate_color = bitrate_health_color_for(
                    &pal,
                    snap.streaming,
                    snap.recording,
                    snap.dropped_percent,
                );
                ui.label(
                    egui::RichText::new(format_bitrate_kbps(snap.bitrate_kbps))
                        .color(pal.text)
                        .size(12.0),
                );
                paint_health_square(ui, bitrate_color);
            }

            // 5. Dropped frames (only shown while streaming is active).
            if snap.streaming {
                ui.separator();
                let drop_color = dropped_frames_color_for(&pal, snap.dropped_percent);
                let pct = if snap.dropped_percent.is_finite() {
                    snap.dropped_percent.clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let dropped_text = if lang.is_zh() {
                    format!("丢帧：{} ({pct:.1}%)", snap.dropped_frames)
                } else {
                    format_dropped_frames(snap.dropped_frames, snap.dropped_percent)
                };
                ui.label(
                    egui::RichText::new(dropped_text)
                        .color(drop_color)
                        .size(12.0),
                );
            }
        });
    });
}

/// Paints a crisp 13×13 vector [`Icon`] aligned vertically inside the status bar row.
fn paint_status_icon(ui: &mut egui::Ui, icon: Icon, color: egui::Color32) {
    let (rect, _resp) = ui.allocate_exact_size(egui::vec2(13.0, 13.0), egui::Sense::hover());
    paint_icon(ui.painter(), rect, icon, color);
}

/// Paints a compact circular status LED dot used next to the active WebSocket badge.
fn paint_status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _resp) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.2, color);
}

/// Paints the classic OBS square bitrate health indicator using vector primitives.
fn paint_health_square(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _resp) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 2.0, color);
    ui.painter().rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(0x00, 0x00, 0x00, 80),
        ),
        egui::StrokeKind::Inside,
    );
}

/// Formats a bitrate in kilobits per second as `"<N> kb/s"`.
#[must_use]
pub fn format_bitrate_kbps(kbps: f64) -> String {
    let clamped = if kbps.is_finite() && kbps > 0.0 {
        kbps.round() as u64
    } else {
        0
    };
    format!("{clamped} kb/s")
}

/// Formats CPU utilization percentage as `"CPU: X.X%"`.
#[must_use]
pub fn format_cpu_percent(cpu_percent: f32) -> String {
    let clamped = if cpu_percent.is_finite() {
        cpu_percent.clamp(0.0, 100.0)
    } else {
        0.0
    };
    format!("CPU: {clamped:.1}%")
}

/// Formats active FPS in compact OBS status bar style (`"XX.XX fps"`).
#[must_use]
pub fn format_fps_compact(active_fps: f64) -> String {
    let active = if active_fps.is_finite() && active_fps >= 0.0 {
        active_fps
    } else {
        0.0
    };
    format!("{active:.2} fps")
}

/// Formats combined OBS status bar telemetry as `"CPU: X.X%, XX.XX fps"` in a single allocation.
#[must_use]
pub fn format_cpu_fps(cpu_percent: f32, active_fps: f64) -> String {
    let cpu = if cpu_percent.is_finite() {
        cpu_percent.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let fps = if active_fps.is_finite() && active_fps >= 0.0 {
        active_fps
    } else {
        0.0
    };
    format!("CPU: {cpu:.1}%, {fps:.2} fps")
}

/// Formats active and target frame rates as `"XX.XX / XX.XX FPS"`.
#[must_use]
pub fn format_fps_pair(active_fps: f64, target_fps: f64) -> String {
    let active = if active_fps.is_finite() && active_fps >= 0.0 {
        active_fps
    } else {
        0.0
    };
    let target = if target_fps.is_finite() && target_fps > 0.0 {
        target_fps
    } else {
        60.0
    };
    format!("{active:.2} / {target:.2} FPS")
}

/// Formats dropped frame count and percentage as `"Dropped Frames: N (X.X%)"`.
#[must_use]
pub fn format_dropped_frames(dropped_frames: u64, dropped_percent: f64) -> String {
    let pct = if dropped_percent.is_finite() {
        dropped_percent.clamp(0.0, 100.0)
    } else {
        0.0
    };
    format!("Dropped Frames: {dropped_frames} ({pct:.1}%)")
}

/// Formats the compact WebSocket status badge (`"WS :4455"`) from a bind address string.
#[must_use]
pub fn format_ws_badge(addr: Option<&str>) -> String {
    if let Some(addr) = addr {
        if let Some((_, port)) = addr.rsplit_once(':') {
            if !port.is_empty() {
                return format!("WS :{port}");
            }
        }
    }
    "WS :4455".to_owned()
}

/// Returns the palette-aware status indicator color for output bitrate health.
#[must_use]
fn bitrate_health_color_for(
    palette: &ThemePalette,
    streaming: bool,
    recording: bool,
    dropped_percent: f64,
) -> egui::Color32 {
    if streaming {
        if dropped_percent >= 5.0 {
            palette.red
        } else if dropped_percent >= 1.0 {
            palette.yellow
        } else {
            palette.green
        }
    } else if recording {
        palette.green
    } else {
        palette.icon_inactive
    }
}

/// Returns the palette-aware highlight color for CPU usage percentages.
#[must_use]
fn cpu_usage_color_for(palette: &ThemePalette, cpu_percent: f32) -> egui::Color32 {
    if cpu_percent >= 85.0 {
        palette.red
    } else if cpu_percent >= 65.0 {
        palette.yellow
    } else {
        palette.text
    }
}

/// Returns the palette-aware highlight color for dropped frame readouts.
#[must_use]
fn dropped_frames_color_for(palette: &ThemePalette, dropped_percent: f64) -> egui::Color32 {
    if dropped_percent >= 5.0 {
        palette.red
    } else if dropped_percent >= 1.0 {
        palette.yellow
    } else {
        palette.text_muted
    }
}

/// Returns the palette-aware highlight color for active FPS relative to target FPS.
#[must_use]
fn fps_health_color_for(
    palette: &ThemePalette,
    active_fps: f64,
    target_fps: f64,
) -> egui::Color32 {
    if active_fps > 0.5 && target_fps > 0.0 && active_fps < target_fps * 0.85 {
        palette.yellow
    } else {
        palette.text
    }
}

/// Returns the status indicator color for output bitrate health.
#[must_use]
pub fn bitrate_health_color(
    streaming: bool,
    recording: bool,
    dropped_percent: f64,
) -> egui::Color32 {
    bitrate_health_color_for(
        &ThemePalette::yami_default(),
        streaming,
        recording,
        dropped_percent,
    )
}

/// Returns the highlight color for CPU usage percentages.
#[must_use]
pub fn cpu_usage_color(cpu_percent: f32) -> egui::Color32 {
    cpu_usage_color_for(&ThemePalette::yami_default(), cpu_percent)
}

/// Returns the highlight color for dropped frame readouts.
#[must_use]
pub fn dropped_frames_color(dropped_percent: f64) -> egui::Color32 {
    dropped_frames_color_for(&ThemePalette::yami_default(), dropped_percent)
}

/// Returns the highlight color for active FPS relative to target FPS.
#[must_use]
pub fn fps_health_color(active_fps: f64, target_fps: f64) -> egui::Color32 {
    fps_health_color_for(&ThemePalette::yami_default(), active_fps, target_fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_helpers_handle_normal_and_edge_values() {
        assert_eq!(format_bitrate_kbps(6000.4), "6000 kb/s");
        assert_eq!(format_bitrate_kbps(-10.0), "0 kb/s");
        assert_eq!(format_bitrate_kbps(f64::NAN), "0 kb/s");

        assert_eq!(format_cpu_percent(12.34), "CPU: 12.3%");
        assert_eq!(format_cpu_percent(150.0), "CPU: 100.0%");
        assert_eq!(format_cpu_percent(-5.0), "CPU: 0.0%");
        assert_eq!(format_cpu_percent(f32::NAN), "CPU: 0.0%");

        assert_eq!(format_fps_compact(59.94), "59.94 fps");
        assert_eq!(format_fps_compact(-3.0), "0.00 fps");
        assert_eq!(format_fps_compact(f64::NAN), "0.00 fps");
        assert_eq!(format_cpu_fps(1.24, 60.0), "CPU: 1.2%, 60.00 fps");

        assert_eq!(format_fps_pair(59.94, 60.0), "59.94 / 60.00 FPS");
        assert_eq!(format_fps_pair(-1.0, 0.0), "0.00 / 60.00 FPS");

        assert_eq!(
            format_dropped_frames(12, 2.345),
            "Dropped Frames: 12 (2.3%)"
        );
        assert_eq!(format_dropped_frames(0, f64::NAN), "Dropped Frames: 0 (0.0%)");
    }

    #[test]
    fn ws_badge_extracts_port_with_safe_fallback() {
        assert_eq!(format_ws_badge(Some("127.0.0.1:4455")), "WS :4455");
        assert_eq!(format_ws_badge(Some("0.0.0.0:49152")), "WS :49152");
        assert_eq!(format_ws_badge(Some("[::1]:4466")), "WS :4466");
        assert_eq!(format_ws_badge(Some("invalid")), "WS :4455");
        assert_eq!(format_ws_badge(None), "WS :4455");
    }

    #[test]
    fn health_colors_match_thresholds() {
        assert_eq!(bitrate_health_color(false, false, 0.0), ICON_INACTIVE);
        assert_eq!(bitrate_health_color(false, true, 0.0), GREEN);
        assert_eq!(bitrate_health_color(true, false, 0.0), GREEN);
        assert_eq!(bitrate_health_color(true, false, 1.5), YELLOW);
        assert_eq!(bitrate_health_color(true, false, 6.0), RED);

        assert_eq!(cpu_usage_color(20.0), TEXT);
        assert_eq!(cpu_usage_color(70.0), YELLOW);
        assert_eq!(cpu_usage_color(90.0), RED);

        assert_eq!(fps_health_color(60.0, 60.0), TEXT);
        assert_eq!(fps_health_color(40.0, 60.0), YELLOW);
        assert_eq!(fps_health_color(0.0, 60.0), TEXT);
    }
}
