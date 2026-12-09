//! OBS-compatible Stats dock presenting real-time engine, resource, render/encode lag,
//! and Streaming/Recording output telemetry with color-coded health thresholds.

use egui::{Align, Button, Color32, Grid, Layout, RichText, ScrollArea};
use robs_core::OutputTelemetry;

use crate::i18n::{UiLanguage, active_language, tr};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme;

/// Warning threshold for free recording disk space (`5 GB` = `5120 MB`).
pub const DISK_WARNING_MB: f64 = 5_120.0;

/// Critical threshold for free recording disk space (`1 GB` = `1024 MB`).
pub const DISK_CRITICAL_MB: f64 = 1_024.0;

/// Warning threshold ratio of active FPS relative to target FPS (`< 95%`).
pub const FPS_WARNING_RATIO: f64 = 0.95;

/// Critical threshold ratio of active FPS relative to target FPS (`< 80%`).
pub const FPS_CRITICAL_RATIO: f64 = 0.80;

/// Health classification for telemetry metrics rendered in the Stats dock.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetricHealth {
    /// Metric is within nominal operating bounds.
    Normal,
    /// Metric is degraded and should draw user attention (rendered yellow).
    Warning,
    /// Metric is critically degraded (rendered red).
    Critical,
}

impl MetricHealth {
    /// Converts this health level into an optional override [`Color32`].
    #[must_use]
    pub const fn color(self) -> Option<Color32> {
        match self {
            Self::Normal => None,
            Self::Warning => Some(theme::YELLOW),
            Self::Critical => Some(theme::RED),
        }
    }
}

/// Evaluates available recording disk space health:
/// - `< 1 GB` (`1024 MB`) -> [`MetricHealth::Critical`] (red)
/// - `< 5 GB` (`5120 MB`) -> [`MetricHealth::Warning`] (yellow)
/// - `>= 5 GB` -> [`MetricHealth::Normal`]
#[must_use]
pub fn disk_space_health(available_disk_mb: f64) -> MetricHealth {
    if available_disk_mb < DISK_CRITICAL_MB {
        MetricHealth::Critical
    } else if available_disk_mb < DISK_WARNING_MB {
        MetricHealth::Warning
    } else {
        MetricHealth::Normal
    }
}

/// Evaluates active FPS health relative to `target_fps`:
/// - `< 80%` of target -> [`MetricHealth::Critical`] (red)
/// - `< 95%` of target -> [`MetricHealth::Warning`] (yellow)
/// - `>= 95%` (or non-positive target) -> [`MetricHealth::Normal`]
#[must_use]
pub fn fps_health(active_fps: f64, target_fps: f64) -> MetricHealth {
    if target_fps <= 0.0 || !target_fps.is_finite() {
        return MetricHealth::Normal;
    }
    if active_fps < target_fps * FPS_CRITICAL_RATIO {
        MetricHealth::Critical
    } else if active_fps < target_fps * FPS_WARNING_RATIO {
        MetricHealth::Warning
    } else {
        MetricHealth::Normal
    }
}

/// Evaluates missed/skipped/dropped frame lag percentage health:
/// - `>= 5%` -> [`MetricHealth::Critical`]
/// - `>= 1%` -> [`MetricHealth::Warning`]
/// - `< 1%` -> [`MetricHealth::Normal`]
#[must_use]
pub fn lag_health(percent: f64) -> MetricHealth {
    if percent >= 5.0 {
        MetricHealth::Critical
    } else if percent >= 1.0 {
        MetricHealth::Warning
    } else {
        MetricHealth::Normal
    }
}

/// Formats `available_disk_mb` as human-readable GB (for `>= 1024 MB`) or MB.
#[must_use]
pub fn format_disk_space(available_disk_mb: f64) -> String {
    let clamped = available_disk_mb.max(0.0);
    if clamped >= 1_024.0 {
        format!("{:.1} GB", clamped / 1_024.0)
    } else {
        format!("{:.0} MB", clamped)
    }
}

/// Converts a byte count to mebibytes (`MiB`, base-2 `1024 * 1024`).
#[must_use]
pub fn bytes_to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Returns the OBS-style status label (`Inactive`, `Live`, `Recording`, `Paused`,
/// or `Reconnecting`) for a streaming or recording [`OutputTelemetry`] entry.
#[must_use]
pub const fn output_status_label(output: &OutputTelemetry, is_stream: bool) -> &'static str {
    if !output.active {
        "Inactive"
    } else if output.reconnecting {
        "Reconnecting"
    } else if output.paused {
        "Paused"
    } else if is_stream {
        "Live"
    } else {
        "Recording"
    }
}

/// Renders a value label tinted according to its [`MetricHealth`].
fn metric_value(ui: &mut egui::Ui, text: impl Into<String>, health: MetricHealth) {
    let mut rt = RichText::new(text.into()).monospace();
    if let Some(color) = health.color() {
        rt = rt.color(color).strong();
    }
    ui.label(rt);
}

/// Renders the OBS-style Stats dock reading live metrics from `runtime.engine.read().telemetry`.
///
/// Shows a 2-column system/render/encode metric grid, an output table covering
/// `Streaming` and `Recording`, and a `Reset` button wired to `runtime.reset_stats()`.
pub fn render(ui: &mut egui::Ui, runtime: &mut StudioRuntime, _ui_state: &mut UiState) {
    let lang = active_language(ui.ctx());
    let snap = runtime.engine.read().telemetry.clone();
    let mut reset_clicked = false;

    ScrollArea::vertical()
        .id_salt("robs_stats_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 2-column core metric grid
            Grid::new("robs_stats_metrics_grid")
                .num_columns(2)
                .striped(true)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    ui.label(tr(lang, "CPU Usage"));
                    metric_value(
                        ui,
                        format!("{:.1}%", snap.cpu_usage_percent),
                        MetricHealth::Normal,
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Memory Usage"));
                    metric_value(
                        ui,
                        format!("{:.1} MB", snap.memory_usage_mb),
                        MetricHealth::Normal,
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Disk Space Available"));
                    metric_value(
                        ui,
                        format_disk_space(snap.available_disk_mb),
                        disk_space_health(snap.available_disk_mb),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "FPS"));
                    metric_value(
                        ui,
                        format!("{:.2} / {:.2}", snap.active_fps, snap.target_fps),
                        fps_health(snap.active_fps, snap.target_fps),
                    );
                    ui.end_row();

                    ui.label(tr(lang, "Avg Render Time (ms)"));
                    metric_value(
                        ui,
                        format!("{:.2} ms", snap.average_frame_time_ms),
                        MetricHealth::Normal,
                    );
                    ui.end_row();

                    let render_pct = snap.render_missed_percent();
                    ui.label(tr(lang, "Missed Frames (Render Lag)"));
                    metric_value(
                        ui,
                        format!(
                            "{} / {} ({:.1}%)",
                            snap.render_missed_frames, snap.render_total_frames, render_pct
                        ),
                        lag_health(render_pct),
                    );
                    ui.end_row();

                    let encode_pct = snap.encode_skipped_percent();
                    ui.label(tr(lang, "Skipped Frames (Encode Lag)"));
                    metric_value(
                        ui,
                        format!(
                            "{} / {} ({:.1}%)",
                            snap.encode_skipped_frames, snap.encode_total_frames, encode_pct
                        ),
                        lag_health(encode_pct),
                    );
                    ui.end_row();
                });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);

            // Output table: Streaming & Recording
            Grid::new("robs_stats_outputs_grid")
                .num_columns(5)
                .striped(true)
                .spacing([10.0, 4.0])
                .show(ui, |ui| {
                    ui.label(RichText::new(tr(lang, "Output")).strong());
                    ui.label(RichText::new(tr(lang, "Status")).strong());
                    ui.label(RichText::new(tr(lang, "Dropped Frames")).strong());
                    ui.label(RichText::new(tr(lang, "Data Sent (MiB)")).strong());
                    ui.label(RichText::new(tr(lang, "Bitrate (kb/s)")).strong());
                    ui.end_row();

                    render_output_row(ui, lang, tr(lang, "Streaming"), &snap.stream, true);
                    render_output_row(ui, lang, tr(lang, "Recording"), &snap.record, false);
                });

            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(Button::new(tr(lang, "Reset"))).clicked() {
                    reset_clicked = true;
                }
            });
        });

    if reset_clicked {
        runtime.reset_stats();
    }
}

/// Renders one row (`Streaming` or `Recording`) in the Stats output table.
fn render_output_row(
    ui: &mut egui::Ui,
    lang: UiLanguage,
    label: &str,
    output: &OutputTelemetry,
    is_stream: bool,
) {
    ui.label(label);

    let raw_status = output_status_label(output, is_stream);
    let status = if lang.is_zh() && raw_status == "Recording" {
        "录制中"
    } else {
        tr(lang, raw_status)
    };
    let status_color = if !output.active {
        theme::TEXT_MUTED
    } else if output.reconnecting || output.paused {
        theme::YELLOW
    } else {
        theme::GREEN
    };
    ui.label(RichText::new(status).color(status_color).strong());

    let drop_pct = output.dropped_percent();
    metric_value(
        ui,
        format!(
            "{} / {} ({:.1}%)",
            output.dropped_frames, output.total_frames, drop_pct
        ),
        lag_health(drop_pct),
    );

    ui.label(RichText::new(format!("{:.1}", bytes_to_mib(output.total_bytes))).monospace());
    ui.label(RichText::new(format!("{:.0}", output.bitrate_kbps)).monospace());
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_health_thresholds() {
        assert_eq!(disk_space_health(500.0), MetricHealth::Critical);
        assert_eq!(disk_space_health(1_023.9), MetricHealth::Critical);
        assert_eq!(disk_space_health(1_024.0), MetricHealth::Warning);
        assert_eq!(disk_space_health(4_999.0), MetricHealth::Warning);
        assert_eq!(disk_space_health(5_120.0), MetricHealth::Normal);
        assert_eq!(disk_space_health(128_000.0), MetricHealth::Normal);
    }

    #[test]
    fn fps_health_thresholds() {
        // Target = 60 FPS -> 95% = 57.0, 80% = 48.0
        assert_eq!(fps_health(60.0, 60.0), MetricHealth::Normal);
        assert_eq!(fps_health(57.0, 60.0), MetricHealth::Normal);
        assert_eq!(fps_health(56.9, 60.0), MetricHealth::Warning);
        assert_eq!(fps_health(48.0, 60.0), MetricHealth::Warning);
        assert_eq!(fps_health(47.9, 60.0), MetricHealth::Critical);
        assert_eq!(fps_health(0.0, 0.0), MetricHealth::Normal);
    }

    #[test]
    fn output_status_labels_cover_all_states() {
        let inactive = OutputTelemetry::default();
        assert_eq!(output_status_label(&inactive, true), "Inactive");
        assert_eq!(output_status_label(&inactive, false), "Inactive");

        let live = OutputTelemetry {
            active: true,
            ..OutputTelemetry::default()
        };
        assert_eq!(output_status_label(&live, true), "Live");
        assert_eq!(output_status_label(&live, false), "Recording");

        let paused = OutputTelemetry {
            active: true,
            paused: true,
            ..OutputTelemetry::default()
        };
        assert_eq!(output_status_label(&paused, false), "Paused");

        let reconnecting = OutputTelemetry {
            active: true,
            reconnecting: true,
            ..OutputTelemetry::default()
        };
        assert_eq!(output_status_label(&reconnecting, true), "Reconnecting");
    }

    #[test]
    fn formatting_helpers_and_lag_thresholds() {
        assert_eq!(format_disk_space(512.0), "512 MB");
        assert_eq!(format_disk_space(2_048.0), "2.0 GB");
        assert!((bytes_to_mib(1024 * 1024 * 5) - 5.0).abs() < 1e-9);

        assert_eq!(lag_health(0.0), MetricHealth::Normal);
        assert_eq!(lag_health(0.99), MetricHealth::Normal);
        assert_eq!(lag_health(1.0), MetricHealth::Warning);
        assert_eq!(lag_health(4.99), MetricHealth::Warning);
        assert_eq!(lag_health(5.0), MetricHealth::Critical);
    }
}
