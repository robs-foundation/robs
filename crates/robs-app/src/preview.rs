//! Interactive OBS Preview Canvas, Studio Mode dual viewport + T-Bar, direct scene-item
//! manipulation, OBS overlay rendering with accessibility color overrides, Enable/Disable
//! Preview mode, full OBS 32 right-click context menu, mini zoom strip, and the complete
//! 11-type OBS 32.0.2 Source Context Bar.
//!
//! This module implements:
//! - [`render_preview_workspace`]: switches seamlessly between single-canvas Normal Mode (or
//!   the clean `"Preview is currently disabled"` overlay when `global.ui.preview_enabled` is
//!   `false`) and dual-viewport Studio Mode (Preview + Transition Controls / T-Bar + Program,
//!   in either side-by-side or portrait layout) above the sleek `22px` OBS 32.0.2 mini zoom
//!   strip and the `34px` [`render_context_bar`].
//! - [`render_interactive_canvas`]: bidirectional canvas/screen projection ([`CanvasViewport`]),
//!   pure `#000000` canvas inside `#1D1F26` surround, safe-area overlays, accessibility-tinted
//!   hover & selection bounds, green dashed crop edges, 8 square resize handles + rotation
//!   stem/handle, cyan snapping guides, pixel spacing helpers, marquee multi-selection,
//!   aspect-locked/unlocked scaling, `Alt`-edge cropping, center rotation with angle snapping,
//!   `Space`-drag panning, scroll zooming, keyboard arrow nudging, and the complete OBS 32
//!   right-click context menu (`Add`, clipboard Copy/Paste/Filters, `Transform`, `Order`,
//!   `Scale Filtering`, `Blending Mode`, `Blending Method`, `Deinterlacing`, `Group`/`Ungroup`,
//!   `Rename`, `Resize output (source size)`, `Screenshot (Preview/Source)`, `Enable Preview`,
//!   `Lock Preview`, `Preview Scaling`, `Filters`, `Properties`, `Remove`).
//! - [`render_context_bar`]: OBS 32.0.2 `34px` Source Context Bar displaying source icon/name
//!   (or muted `"No source selected"`), `[Icon::Gear] Properties` (disabled for Groups and
//!   Scenes), `[Icon::Filters] Filters`, all 11 OBS per-source inline quick controls
//!   (`game_capture`, `window_capture`, `display_capture`, `image_source`, `color_source`,
//!   `text_source`, `media_source`, `slideshow`, `audio_input_capture`/`audio_output_capture`,
//!   `process_audio_capture`, `browser_source`, and `camera_capture`), and subtle
//!   right-aligned canvas telemetry.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use glam::{Mat4, Vec2, Vec3};
use robs_capture::{CaptureKind, CaptureTarget};
use robs_core::{
    Aabb, AccessibilityConfig, AccessibilityPreset, BlendMethod, BlendMode, BoundsType,
    DeinterlaceMode, HandleKind, OrderMove, ScaleType, SceneId, SceneItem, SceneItemId,
    SnapConfig, SnapGuide, SourceCaps, SourceId, SourceKind, StudioEngine, TBarReleaseOutcome,
    Transform2D, compute_resize_snap, compute_snap,
};
use robs_sources::SourceRegistry;

use crate::dialogs::properties::{
    color_byte_order_for_source, default_settings_for_source_type, pack_color, unpack_color,
};
use crate::docks::sources::next_unique_source_name;
use crate::i18n::{UiLanguage, active_language, tr, tr_target_label};
use crate::icons::{Icon, icon_for_source_type, inline_icon_button, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::{PreviewDrag, PreviewScaleMode, PreviewState, UiState};
use crate::theme::{
    CROP_GREEN, HOVER_BLUE, SELECT_RED, SNAP_CYAN, ThemePalette, active_palette,
    preview_accessibility_override,
};
#[cfg(test)]
use crate::theme::{BG_BASE, BG_WINDOW, GREY5};

/// Minimum discrete preview zoom step (`8^(-32/32) = 0.125×`, i.e. 12.5%).
pub const MIN_ZOOM_LEVEL: i32 = -32;

/// Maximum discrete preview zoom step (`8^(+32/32) = 8.0×`, i.e. 800%).
pub const MAX_ZOOM_LEVEL: i32 = 32;

/// Default screen-space length of the rotation handle stem above `TopCenter`, in logical pixels.
const ROTATE_STEM_SCREEN_PX: f32 = 24.0;

/// Square side length of the 8 solid red `#FF0000` resize handles, in logical screen pixels.
const HANDLE_SIZE_SCREEN_PX: f32 = 7.0;

/// Radius of the circular rotation handle, in logical screen pixels.
const ROTATE_HANDLE_RADIUS_PX: f32 = 4.5;

/// Hit-test capture radius around manipulation handles, in logical screen pixels.
const HANDLE_HIT_RADIUS_SCREEN_PX: f32 = 10.0;

/// Broadcast safe-area overlay color (`0xFFD0D0D0` in OBS).
const SAFE_AREA_COLOR: egui::Color32 = egui::Color32::from_rgb(0xD0, 0xD0, 0xD0);

/// Letterbox margin inside the preview viewport when fitting to window.
const FIT_WINDOW_MARGIN_PX: f32 = 12.0;

/// Fixed logical height of the sleek OBS 32.0.2 mini zoom strip directly below the canvas.
const MINI_ZOOM_BAR_HEIGHT: f32 = 22.0;

/// Fixed logical height of the OBS Source Context Bar below the mini zoom strip.
const CONTEXT_BAR_HEIGHT: f32 = 34.0;

/// Discrete zoom exponent step applied by zoom buttons and context-menu `Zoom In / Out`.
const CONTEXT_MENU_ZOOM_STEP: i32 = 4;

/// Pure black preview canvas background (`#000000`, matching OBS 32.0.2).
const CANVAS_BLACK: egui::Color32 = egui::Color32::BLACK;

/// Subtle 1px outline around the 16:9 preview canvas (`#2E3240`).
const CANVAS_BORDER_COLOR: egui::Color32 = egui::Color32::from_rgb(0x2E, 0x32, 0x40);

/// Cache TTL for enumerated capture/audio target dropdowns in the Source Context Bar.
const TARGET_CACHE_TTL: Duration = Duration::from_millis(1200);

/// Capture and browser source entries offered in the Preview `Add ->` quick submenu.
const PREVIEW_ADD_CAPTURE_ENTRIES: [(&str, &str, SourceCaps); 8] = [
    (
        "display_capture",
        "Display Capture",
        SourceCaps::VIDEO.union(SourceCaps::ASYNC),
    ),
    (
        "window_capture",
        "Window Capture",
        SourceCaps::VIDEO.union(SourceCaps::ASYNC),
    ),
    (
        "game_capture",
        "Game Capture",
        SourceCaps::VIDEO.union(SourceCaps::ASYNC),
    ),
    (
        "camera_capture",
        "Video Capture Device",
        SourceCaps::VIDEO.union(SourceCaps::ASYNC),
    ),
    (
        "browser_source",
        "Browser",
        SourceCaps::VIDEO.union(SourceCaps::AUDIO),
    ),
    (
        "audio_input_capture",
        "Audio Input Capture",
        SourceCaps::AUDIO,
    ),
    (
        "audio_output_capture",
        "Audio Output Capture",
        SourceCaps::AUDIO,
    ),
    (
        "process_audio_capture",
        "Application Audio Capture",
        SourceCaps::AUDIO,
    ),
];

/// Resolved preview overlay border colors honoring [`AccessibilityConfig`] overrides when active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewOverlayColors {
    /// Selection bounding box, resize handles, rotation stem/handle, and spacing helpers color.
    pub select: egui::Color32,
    /// Dashed cropped-edge indicator color.
    pub crop: egui::Color32,
    /// Non-selected item hover outline and marquee selection box color.
    pub hover: egui::Color32,
}

/// Resolves preview selection, crop, and hover border colors from `accessibility`.
///
/// When `accessibility.override_colors` is `true` or `accessibility.preset != Default`, uses
/// `select_red`, `select_green`, and `select_blue`; otherwise returns the standard OBS Studio
/// palette constants ([`SELECT_RED`], [`CROP_GREEN`], [`HOVER_BLUE`]).
#[must_use]
pub const fn resolve_preview_overlay_colors(
    accessibility: &AccessibilityConfig,
) -> PreviewOverlayColors {
    if accessibility.override_colors
        || !matches!(accessibility.preset, AccessibilityPreset::Default)
    {
        PreviewOverlayColors {
            select: egui::Color32::from_rgb(
                accessibility.select_red[0],
                accessibility.select_red[1],
                accessibility.select_red[2],
            ),
            crop: egui::Color32::from_rgb(
                accessibility.select_green[0],
                accessibility.select_green[1],
                accessibility.select_green[2],
            ),
            hover: egui::Color32::from_rgb(
                accessibility.select_blue[0],
                accessibility.select_blue[1],
                accessibility.select_blue[2],
            ),
        }
    } else {
        PreviewOverlayColors {
            select: SELECT_RED,
            crop: CROP_GREEN,
            hover: HOVER_BLUE,
        }
    }
}

/// Formats a media playback duration or cursor timestamp in milliseconds as `MM:SS`
/// (or `H:MM:SS` when one hour or longer).
#[must_use]
pub fn format_media_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Normalizes either `u64` or `Option<u64>` media millisecond fields into `u64`.
trait IntoMsU64 {
    fn into_ms_u64(self) -> u64;
}

impl IntoMsU64 for u64 {
    #[inline]
    fn into_ms_u64(self) -> u64 {
        self
    }
}

impl IntoMsU64 for Option<u64> {
    #[inline]
    fn into_ms_u64(self) -> u64 {
        self.unwrap_or(0)
    }
}

/// Returns `true` when the selected item represents a `Group` or `Scene` container whose
/// `Properties` button should be disabled (matching OBS Studio 32.0.2).
#[must_use]
fn is_group_or_scene_source(item_is_group: bool, kind: SourceKind, type_id: &str) -> bool {
    item_is_group
        || matches!(kind, SourceKind::Group | SourceKind::Scene)
        || matches!(type_id, "group" | "scene")
}

/// Returns `true` when OBS's single-line inline `Text` field should be visible in the Source
/// Context Bar (hidden when reading from a file or when the text spans multiple lines).
#[must_use]
fn should_show_inline_text_input(read_from_file: bool, text: &str) -> bool {
    !read_from_file && !text.contains('\n')
}

/// Computes the exponential OBS preview zoom multiplier `8^(level / 32)` clamped to
/// [`MIN_ZOOM_LEVEL`]..=[`MAX_ZOOM_LEVEL`].
///
/// - `level = 0` yields `1.0` (100%).
/// - `level = 32` yields `8.0` (800%).
/// - `level = -32` yields `0.125` (12.5%).
#[must_use]
pub fn zoom_factor(zoom_level: i32) -> f32 {
    let clamped = zoom_level.clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL);
    8.0_f32.powf(clamped as f32 / 32.0)
}

/// Bidirectional coordinate projection between logical OBS canvas pixels and screen-space
/// `egui` logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasViewport {
    /// Screen-space rectangle occupied by the rendered canvas surface.
    pub canvas_rect: egui::Rect,
    /// Logical base canvas dimensions `(width, height)` in pixels.
    pub canvas_size: Vec2,
    /// Uniform scale factor mapping canvas pixels to screen points (`screen_pt / canvas_px`).
    pub scale: f32,
}

impl CanvasViewport {
    /// Computes the screen-space canvas placement inside `viewport_rect` for the given
    /// `canvas_size`, `output_size`, [`PreviewScaleMode`], discrete `zoom_level`, and
    /// screen-space `pan_offset`.
    #[must_use]
    pub fn compute(
        viewport_rect: egui::Rect,
        canvas_size: Vec2,
        output_size: Vec2,
        scale_mode: PreviewScaleMode,
        zoom_level: i32,
        pan_offset: egui::Vec2,
    ) -> Self {
        let safe_canvas = Vec2::new(
            if canvas_size.x.is_finite() {
                canvas_size.x.max(1.0)
            } else {
                1920.0
            },
            if canvas_size.y.is_finite() {
                canvas_size.y.max(1.0)
            } else {
                1080.0
            },
        );
        let safe_output = Vec2::new(
            if output_size.x.is_finite() {
                output_size.x.max(1.0)
            } else {
                safe_canvas.x
            },
            if output_size.y.is_finite() {
                output_size.y.max(1.0)
            } else {
                safe_canvas.y
            },
        );

        let zoom = zoom_factor(zoom_level);
        let base_scale = match scale_mode {
            PreviewScaleMode::ScaleToWindow => {
                let margin = if viewport_rect.width() > 64.0 && viewport_rect.height() > 64.0 {
                    FIT_WINDOW_MARGIN_PX
                } else {
                    0.0
                };
                let avail_w = (viewport_rect.width() - margin * 2.0).max(1.0);
                let avail_h = (viewport_rect.height() - margin * 2.0).max(1.0);
                (avail_w / safe_canvas.x).min(avail_h / safe_canvas.y)
            }
            PreviewScaleMode::Canvas => 1.0,
            PreviewScaleMode::Output => {
                (safe_output.x / safe_canvas.x).min(safe_output.y / safe_canvas.y)
            }
        };

        let scale = (base_scale * zoom).max(1e-4);
        let screen_size = egui::vec2(safe_canvas.x * scale, safe_canvas.y * scale);
        let center = viewport_rect.center() + pan_offset;
        let canvas_rect = egui::Rect::from_center_size(center, screen_size);

        Self {
            canvas_rect,
            canvas_size: safe_canvas,
            scale,
        }
    }

    /// Maps a point in canvas pixel coordinates to screen-space `egui` coordinates.
    #[must_use]
    pub fn canvas_to_screen(&self, canvas_pt: Vec2) -> egui::Pos2 {
        egui::pos2(
            self.canvas_rect.min.x + canvas_pt.x * self.scale,
            self.canvas_rect.min.y + canvas_pt.y * self.scale,
        )
    }

    /// Maps a screen-space `egui` point back into logical canvas pixel coordinates.
    #[must_use]
    pub fn screen_to_canvas(&self, screen_pt: egui::Pos2) -> Vec2 {
        let inv = 1.0 / self.scale.max(1e-6);
        Vec2::new(
            (screen_pt.x - self.canvas_rect.min.x) * inv,
            (screen_pt.y - self.canvas_rect.min.y) * inv,
        )
    }

    /// Maps a canvas-space [`Aabb`] into a screen-space [`egui::Rect`].
    #[must_use]
    pub fn aabb_to_screen(&self, aabb: Aabb) -> egui::Rect {
        egui::Rect::from_min_max(
            self.canvas_to_screen(aabb.min),
            self.canvas_to_screen(aabb.max),
        )
    }
}

/// Maps a point from canvas pixel space to screen space using `viewport`.
#[must_use]
pub fn canvas_to_screen(viewport: &CanvasViewport, canvas_pt: Vec2) -> egui::Pos2 {
    viewport.canvas_to_screen(canvas_pt)
}

/// Maps a point from screen space to canvas pixel space using `viewport`.
#[must_use]
pub fn screen_to_canvas(viewport: &CanvasViewport, screen_pt: egui::Pos2) -> Vec2 {
    viewport.screen_to_canvas(screen_pt)
}

/// Normalizes an angle in degrees into `[0.0, 360.0)`.
#[must_use]
pub fn normalize_angle_deg(deg: f32) -> f32 {
    let mut a = deg % 360.0;
    if a < 0.0 {
        a += 360.0;
    }
    if (a - 360.0).abs() < 1e-4 || a.abs() < 1e-6 {
        0.0
    } else {
        a
    }
}

/// Applies configurable angle-grid rotation snapping to `raw_deg`, returning
/// `(snapped_deg, did_snap)`.
///
/// - When `shift` is held, snaps unconditionally to the nearest `step_deg` increment (falling
///   back to `15°` if `step_deg <= 0`).
/// - Otherwise, when `snap_enabled` is `true` and `step_deg > 0`, magnetically snaps to any
///   multiple of `step_deg` within `3.5°` (or `5.0°` for cardinal/diagonal `45°` multiples).
#[must_use]
pub fn snap_rotation_deg_with_step(
    raw_deg: f32,
    step_deg: f32,
    shift: bool,
    snap_enabled: bool,
) -> (f32, bool) {
    let norm = normalize_angle_deg(raw_deg);
    let step = if step_deg.is_finite() && step_deg > 0.0 {
        step_deg.clamp(1.0, 90.0)
    } else {
        0.0
    };
    if shift {
        let lock_step = if step > 0.0 { step } else { 15.0 };
        return (normalize_angle_deg((norm / lock_step).round() * lock_step), true);
    }
    if snap_enabled && step > 0.0 {
        let nearest = (norm / step).round() * step;
        let err = (norm - nearest).abs();
        let is_major = (nearest % 45.0).abs() < 1e-3 || (45.0 - (nearest % 45.0)).abs() < 1e-3;
        let tol = if is_major {
            5.0_f32.min(step * 0.45)
        } else {
            3.5_f32.min(step * 0.35)
        };
        if err <= tol {
            return (normalize_angle_deg(nearest), true);
        }
    }
    (norm, false)
}

/// Applies OBS-compatible rotation snapping to `raw_deg` using the default `15°` angle grid.
///
/// - When `shift` is held, snaps unconditionally to the nearest `15°` increment.
/// - Otherwise, when `snap_enabled` is `true`, magnetically snaps to `15°` increments
///   (with a wider `5°` detent on `45°` / `90°` multiples).
#[must_use]
pub fn snap_rotation_deg(raw_deg: f32, shift: bool, snap_enabled: bool) -> f32 {
    snap_rotation_deg_with_step(raw_deg, 15.0, shift, snap_enabled).0
}

/// Unpacks an OBS `0xAABBGGRR` packed color integer into an [`egui::Color32`].
#[must_use]
pub fn unpack_abgr_to_color32(packed_abgr: u32) -> egui::Color32 {
    let r = (packed_abgr & 0xFF) as u8;
    let g = ((packed_abgr >> 8) & 0xFF) as u8;
    let b = ((packed_abgr >> 16) & 0xFF) as u8;
    let a = ((packed_abgr >> 24) & 0xFF) as u8;
    egui::Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Packs an [`egui::Color32`] into OBS's `0xAABBGGRR` color format (used by `color_source`).
#[must_use]
pub fn pack_color32_to_abgr(color: egui::Color32) -> u32 {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16) | (u32::from(a) << 24)
}

/// Renders the complete preview workspace (Normal Mode or Studio Mode dual viewport + T-Bar),
/// the sleek `22px` OBS 32.0.2 mini zoom strip, and the `34px` Source Context Bar beneath it.
pub fn render_preview_workspace(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (studio_mode, portrait, show_context_bar, preview_enabled) = {
        let eng = runtime.engine.read();
        (
            eng.global.ui.studio_mode,
            eng.global.ui.studio_portrait_layout,
            eng.global.ui.show_context_bar,
            eng.global.ui.preview_enabled,
        )
    };

    if show_context_bar {
        egui::Panel::bottom("robs_preview_context_bar")
            .exact_size(CONTEXT_BAR_HEIGHT)
            .resizable(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                render_context_bar(ui, runtime, ui_state);
            });
    }

    egui::Panel::bottom("robs_preview_mini_zoom_bar")
        .exact_size(MINI_ZOOM_BAR_HEIGHT)
        .resizable(false)
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            render_mini_zoom_bar(ui, runtime, ui_state);
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            if studio_mode {
                render_studio_mode_viewports(ui, runtime, ui_state, portrait);
            } else if !preview_enabled {
                render_disabled_preview_overlay(ui, runtime, ui_state);
            } else {
                let scene_id = runtime.engine.read().active_edit_scene_id();
                let tex_id = runtime.program_tex_id.or(runtime.preview_tex_id);
                render_interactive_canvas(
                    ui,
                    runtime,
                    ui_state,
                    scene_id,
                    tex_id,
                    egui::Id::unique("normal_preview_canvas"),
                );
            }
        });
}

/// Renders OBS 32's clean dark `"Preview is currently disabled"` overlay with an
/// `"Enable Preview"` button and a right-click `"Enable Preview"` context menu toggle.
fn render_disabled_preview_overlay(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let avail = ui.available_size();
    let (viewport_rect, _) = ui.allocate_exact_size(
        egui::vec2(avail.x.max(16.0), avail.y.max(16.0)),
        egui::Sense::hover(),
    );

    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    let painter = ui.painter().with_clip_rect(viewport_rect);
    painter.rect_filled(viewport_rect, egui::CornerRadius::ZERO, pal.bg_preview);

    let bg_resp = ui.interact(
        viewport_rect,
        egui::Id::unique("robs_disabled_preview_overlay_bg"),
        egui::Sense::click(),
    );
    bg_resp.context_menu(|ui| {
        let mut enabled = runtime.engine.read().global.ui.preview_enabled;
        if ui
            .checkbox(&mut enabled, tr(lang, "Enable Preview"))
            .changed()
        {
            runtime.engine.write().global.ui.preview_enabled = enabled;
            ui_state.set_status(if enabled {
                tr(lang, "Preview enabled")
            } else {
                tr(lang, "Preview disabled")
            });
            ui.close();
        }
    });

    let center_rect = egui::Rect::from_center_size(
        viewport_rect.center(),
        egui::vec2(viewport_rect.width().min(320.0), 76.0),
    );
    let mut center_ui = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("robs_disabled_preview_center")
            .max_rect(center_rect),
    );
    center_ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(tr(lang, "Preview is currently disabled"))
                .color(pal.text_muted)
                .size(14.0),
        );
        ui.add_space(10.0);
        let enable_btn = egui::Button::new(
            egui::RichText::new(tr(lang, "Enable Preview"))
                .color(pal.text_on_primary)
                .strong(),
        )
        .fill(pal.primary)
        .min_size(egui::vec2(132.0, 28.0));
        if ui.add(enable_btn).clicked() {
            runtime.engine.write().global.ui.preview_enabled = true;
            ui_state.set_status(tr(lang, "Preview enabled"));
        }
    });
}

/// Renders the Studio Mode dual-viewport layout (Preview Pane, Center Transition Controls +
/// T-Bar, and read-only Program Pane) in either side-by-side or portrait orientation.
fn render_studio_mode_viewports(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    portrait: bool,
) {
    let lang = active_language(ui.ctx());
    let (preview_scene_id, program_scene_id, preview_name, program_name, is_live) = {
        let eng = runtime.engine.read();
        let prev_id = eng
            .collection
            .current_preview_scene
            .or(eng.collection.current_scene);
        let prog_id = eng.collection.current_scene;
        let prev_name = prev_id
            .and_then(|id| eng.get_scene(id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| tr(lang, "None").to_owned());
        let prog_name = prog_id
            .and_then(|id| eng.get_scene(id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| tr(lang, "None").to_owned());
        let live = eng.streaming || eng.recording;
        (prev_id, prog_id, prev_name, prog_name, live)
    };
    let preview_title = if lang.is_zh() {
        format!("预览：{preview_name}")
    } else {
        format!("Preview: {preview_name}")
    };
    let program_title = if lang.is_zh() {
        format!("节目：{program_name}")
    } else {
        format!("Program: {program_name}")
    };

    let preview_tex = runtime.preview_tex_id;
    let program_tex = runtime.program_tex_id;

    let avail = ui.available_size();
    let header_h = 22.0;

    if portrait {
        let spacing_y = ui.spacing().item_spacing.y;
        let controls_h = 64.0_f32.min((avail.y * 0.22).max(40.0));
        let pane_h = ((avail.y - controls_h - spacing_y * 2.0) * 0.5).max(32.0);

        ui.vertical(|ui| {
            // Top: Preview Pane.
            ui.allocate_ui(egui::vec2(avail.x, pane_h), |ui| {
                render_pane_header(ui, &preview_title, false, header_h);
                render_interactive_canvas(
                    ui,
                    runtime,
                    ui_state,
                    preview_scene_id,
                    preview_tex,
                    egui::Id::unique("studio_preview_canvas"),
                );
            });

            // Middle: Transition Controls + T-Bar (horizontal).
            ui.allocate_ui(egui::vec2(avail.x, controls_h), |ui| {
                render_studio_transition_controls(ui, runtime, ui_state, true);
            });

            // Bottom: Program Pane (read-only).
            ui.allocate_ui(egui::vec2(avail.x, pane_h), |ui| {
                render_pane_header(ui, &program_title, is_live, header_h);
                render_readonly_program_canvas(ui, runtime, program_scene_id, program_tex);
            });
        });
    } else {
        let spacing_x = ui.spacing().item_spacing.x;
        let controls_w = 152.0_f32.min((avail.x * 0.24).max(96.0));
        let pane_w = ((avail.x - controls_w - spacing_x * 2.0) * 0.5).max(32.0);
        let pane_h = avail.y.max(32.0);

        ui.horizontal_top(|ui| {
            // Left: Preview Pane.
            ui.allocate_ui_with_layout(
                egui::vec2(pane_w, pane_h),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_size(egui::vec2(pane_w, pane_h));
                    ui.set_max_size(egui::vec2(pane_w, pane_h));
                    render_pane_header(ui, &preview_title, false, header_h);
                    render_interactive_canvas(
                        ui,
                        runtime,
                        ui_state,
                        preview_scene_id,
                        preview_tex,
                        egui::Id::unique("studio_preview_canvas"),
                    );
                },
            );

            // Center: Transition Controls + T-Bar.
            ui.allocate_ui_with_layout(
                egui::vec2(controls_w, pane_h),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.set_min_size(egui::vec2(controls_w, pane_h));
                    ui.set_max_size(egui::vec2(controls_w, pane_h));
                    render_studio_transition_controls(ui, runtime, ui_state, false);
                },
            );

            // Right: Program Pane (read-only).
            ui.allocate_ui_with_layout(
                egui::vec2(pane_w, pane_h),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_size(egui::vec2(pane_w, pane_h));
                    ui.set_max_size(egui::vec2(pane_w, pane_h));
                    render_pane_header(ui, &program_title, is_live, header_h);
                    render_readonly_program_canvas(ui, runtime, program_scene_id, program_tex);
                },
            );
        });
    }
}

/// Renders a compact OBS Studio Mode viewport header strip (`Preview: ...` or `Program: ...`).
fn render_pane_header(ui: &mut egui::Ui, title: &str, live_dot: bool, height: f32) {
    let pal = active_palette(ui.ctx());
    let strip_w = ui.available_width().max(16.0);
    let strip_h = height.max(18.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(strip_w, strip_h), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, egui::CornerRadius::ZERO, pal.bg_base);
        painter.hline(
            rect.min.x..=rect.max.x,
            rect.max.y - 0.5,
            egui::Stroke::new(1.0, pal.grey5),
        );
        let mut x = rect.min.x + 8.0;
        let cy = rect.center().y;
        if live_dot {
            painter.circle_filled(egui::pos2(x + 4.0, cy), 4.0, pal.red);
            x += 14.0;
        }
        painter.text(
            egui::pos2(x, cy),
            egui::Align2::LEFT_CENTER,
            title,
            egui::FontId::proportional(12.0),
            pal.text,
        );
    }
}

/// Renders the Studio Mode center Transition Controls panel: `Transition` button,
/// `Swap Scenes` checkbox, `Quick Transitions` buttons, and interactive T-Bar slider.
fn render_studio_transition_controls(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    horizontal_strip: bool,
) {
    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    let tbar_mem_id = egui::Id::unique("robs_studio_tbar_value");
    let (active_progress, has_manual_tbar) = {
        let eng = runtime.engine.read();
        match eng.active_transition.as_ref().filter(|t| t.manual) {
            Some(t) => (t.tbar.progress, true),
            None => (0.0, false),
        }
    };
    let mut tbar_value = if has_manual_tbar {
        ui.ctx()
            .data(|d| d.get_temp::<f32>(tbar_mem_id))
            .unwrap_or(active_progress)
    } else {
        ui.ctx().data_mut(|d| d.insert_temp(tbar_mem_id, 0.0_f32));
        0.0
    };

    egui::Frame::new()
        .fill(pal.bg_base)
        .stroke(egui::Stroke::new(1.0, pal.grey5))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            if horizontal_strip {
                ui.horizontal_centered(|ui| {
                    let tr_btn = egui::Button::new(
                        egui::RichText::new(tr(lang, "Transition"))
                            .color(pal.text_on_primary)
                            .strong(),
                    )
                    .fill(pal.primary);
                    if ui.add(tr_btn).clicked() {
                        trigger_transition_with_swap(runtime, ui_state.studio_swap_scenes);
                    }

                    ui.checkbox(&mut ui_state.studio_swap_scenes, tr(lang, "Swap Scenes"));

                    let quick_list = ui_state.quick_transitions.clone();
                    for (name, type_id, duration_ms) in &quick_list {
                        if ui.button(tr(lang, name)).clicked() {
                            trigger_quick_transition(
                                runtime,
                                type_id,
                                *duration_ms,
                                ui_state.studio_swap_scenes,
                            );
                        }
                    }

                    ui.separator();
                    ui.label(
                        egui::RichText::new(tr(lang, "T-Bar"))
                            .color(pal.text_muted)
                            .size(11.0),
                    );
                    render_tbar_slider(ui, runtime, ui_state, &mut tbar_value, tbar_mem_id, false);
                });
            } else {
                ui.vertical_centered_justified(|ui| {
                    ui.add_space(4.0);
                    let tr_btn = egui::Button::new(
                        egui::RichText::new(tr(lang, "Transition"))
                            .color(pal.text_on_primary)
                            .strong(),
                    )
                    .fill(pal.primary)
                    .min_size(egui::vec2(ui.available_width(), 28.0));
                    if ui.add(tr_btn).clicked() {
                        trigger_transition_with_swap(runtime, ui_state.studio_swap_scenes);
                    }

                    ui.add_space(4.0);
                    ui.checkbox(&mut ui_state.studio_swap_scenes, tr(lang, "Swap Scenes"));

                    if !ui_state.quick_transitions.is_empty() {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.label(
                            egui::RichText::new(tr(lang, "Quick Transitions"))
                                .color(pal.text_muted)
                                .size(11.0),
                        );
                        let quick_list = ui_state.quick_transitions.clone();
                        for (name, type_id, duration_ms) in &quick_list {
                            let disp_name = tr(lang, name);
                            let label = if *duration_ms > 0 {
                                format!("{disp_name} ({duration_ms}ms)")
                            } else {
                                disp_name.to_owned()
                            };
                            if ui.button(label).clicked() {
                                trigger_quick_transition(
                                    runtime,
                                    type_id,
                                    *duration_ms,
                                    ui_state.studio_swap_scenes,
                                );
                            }
                        }
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    let display_progress = if has_manual_tbar {
                        active_progress
                    } else {
                        tbar_value
                    };
                    let pct = (display_progress * 100.0).round() as i32;
                    ui.label(
                        egui::RichText::new(format!("{} ({pct}%)", tr(lang, "T-Bar")))
                            .color(pal.text_muted)
                            .size(11.0),
                    );
                    render_tbar_slider(ui, runtime, ui_state, &mut tbar_value, tbar_mem_id, false);
                });
            }
        });
}

/// Renders the interactive Studio Mode T-Bar slider (`0.0..=1.0`) wired to
/// `StudioEngine::set_tbar_position` during drag and `StudioEngine::release_tbar` on release.
fn render_tbar_slider(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    tbar_value: &mut f32,
    tbar_mem_id: egui::Id,
    vertical: bool,
) {
    let mut slider = egui::Slider::new(tbar_value, 0.0..=1.0)
        .show_value(false)
        .trailing_fill(true);
    if vertical {
        slider = slider.vertical();
    }

    let resp = ui.add(slider);
    if resp.dragged() || resp.changed() {
        ui.ctx()
            .data_mut(|d| d.insert_temp(tbar_mem_id, *tbar_value));
        let _ = runtime.engine.write().set_tbar_position(*tbar_value);
    }
    if resp.drag_stopped() {
        let next_value = {
            let mut eng = runtime.engine.write();
            let prev_program = eng.active_transition.as_ref().map(|t| t.from_scene);
            match eng.release_tbar() {
                Some(TBarReleaseOutcome::Commit) => {
                    if ui_state.studio_swap_scenes {
                        if let Some(old_prog) = prev_program {
                            let _ = eng.set_preview_scene(old_prog);
                        }
                    }
                    0.0
                }
                Some(TBarReleaseOutcome::Cancel) | None => 0.0,
                Some(TBarReleaseOutcome::Hold) => eng
                    .active_transition
                    .as_ref()
                    .map_or(0.0, |active| active.tbar.target),
            }
        };
        *tbar_value = next_value;
        ui.ctx()
            .data_mut(|d| d.insert_temp(tbar_mem_id, next_value));
    }
}

/// Triggers the active Studio Mode transition on an already-locked [`StudioEngine`] and
/// optionally swaps Preview to the outgoing Program scene.
fn trigger_transition_with_swap_locked(eng: &mut StudioEngine, swap_scenes: bool) {
    let prev_program = eng.collection.current_scene;
    if eng.trigger_studio_transition().is_ok() && swap_scenes {
        if let Some(old_prog) = prev_program {
            let _ = eng.set_preview_scene(old_prog);
        }
    }
}

/// Triggers the active Studio Mode transition and optionally swaps Preview to the outgoing
/// Program scene.
fn trigger_transition_with_swap(runtime: &mut StudioRuntime, swap_scenes: bool) {
    let mut eng = runtime.engine.write();
    trigger_transition_with_swap_locked(&mut eng, swap_scenes);
}

/// Temporarily applies a Quick Transition preset + duration, triggers the Studio Mode
/// transition, restores the default transition selection, and optionally swaps scenes.
fn trigger_quick_transition(
    runtime: &mut StudioRuntime,
    transition_type_id: &str,
    duration_ms: u32,
    swap_scenes: bool,
) {
    let mut eng = runtime.engine.write();
    let target_tr_id = eng
        .collection
        .transitions
        .iter()
        .find(|t| t.type_id == transition_type_id)
        .or_else(|| {
            eng.collection
                .transitions
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(transition_type_id))
        })
        .map(|t| t.id);

    let prev_tr = eng.collection.current_transition;
    let prev_dur = eng.collection.transition_duration_ms;

    if let Some(tr_id) = target_tr_id {
        let _ = eng.set_current_transition(tr_id);
    }
    eng.set_transition_duration(duration_ms);
    trigger_transition_with_swap_locked(&mut eng, swap_scenes);

    if let Some(orig_id) = prev_tr {
        let _ = eng.set_current_transition(orig_id);
    }
    eng.set_transition_duration(prev_dur);
}

/// Renders the read-only live Program viewport used on the right/bottom side of Studio Mode.
fn render_readonly_program_canvas(
    ui: &mut egui::Ui,
    runtime: &StudioRuntime,
    program_scene_id: Option<SceneId>,
    tex_id: Option<egui::TextureId>,
) {
    let avail = ui.available_size();
    let (viewport_rect, _resp) = ui.allocate_exact_size(
        egui::vec2(avail.x.max(16.0), avail.y.max(16.0)),
        egui::Sense::hover(),
    );

    let eng = runtime.engine.read();
    let canvas_size = Vec2::new(
        eng.profile.video.base_width.max(1) as f32,
        eng.profile.video.base_height.max(1) as f32,
    );
    let output_size = Vec2::new(
        eng.profile.video.output_width.max(1) as f32,
        eng.profile.video.output_height.max(1) as f32,
    );
    let vp = CanvasViewport::compute(
        viewport_rect,
        canvas_size,
        output_size,
        PreviewScaleMode::ScaleToWindow,
        0,
        egui::Vec2::ZERO,
    );

    let pal = active_palette(ui.ctx());
    let painter = ui.painter().with_clip_rect(viewport_rect);
    painter.rect_filled(viewport_rect, egui::CornerRadius::ZERO, pal.bg_preview);
    draw_canvas_surface(&painter, &eng, program_scene_id, &vp, tex_id);

    if eng.global.ui.show_safe_areas {
        draw_safe_areas(&painter, &vp);
    }
}

/// Temp-memory key storing multi-item initial transforms during a canvas body drag.
fn multi_move_mem_id(canvas_id: egui::Id) -> egui::Id {
    canvas_id.with("robs_multi_move_snapshot")
}

/// Persists initial `(item_id, transform, source_size)` snapshots for a multi-item drag.
fn store_multi_move_snapshot(
    ctx: &egui::Context,
    canvas_id: egui::Id,
    items: Vec<(SceneItemId, Transform2D, Vec2)>,
) {
    ctx.data_mut(|d| d.insert_temp(multi_move_mem_id(canvas_id), items));
}

/// Loads stored multi-item drag snapshots, if present.
fn load_multi_move_snapshot(
    ctx: &egui::Context,
    canvas_id: egui::Id,
) -> Option<Vec<(SceneItemId, Transform2D, Vec2)>> {
    ctx.data(|d| d.get_temp(multi_move_mem_id(canvas_id)))
}

/// Clears any stored multi-item drag snapshots.
fn clear_multi_move_snapshot(ctx: &egui::Context, canvas_id: egui::Id) {
    ctx.data_mut(|d| {
        d.remove_temp::<Vec<(SceneItemId, Transform2D, Vec2)>>(multi_move_mem_id(canvas_id));
    });
}

/// Renders the interactive OBS Preview Canvas with full direct manipulation, overlays,
/// keyboard arrow nudging, pan/zoom controls, and right-click OBS context menu.
pub fn render_interactive_canvas(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    scene_id: Option<SceneId>,
    tex_id: Option<egui::TextureId>,
    canvas_id: egui::Id,
) {
    let avail = ui.available_size();
    let (viewport_rect, _) = ui.allocate_exact_size(
        egui::vec2(avail.x.max(16.0), avail.y.max(16.0)),
        egui::Sense::hover(),
    );
    let response = ui.interact(viewport_rect, canvas_id, egui::Sense::click_and_drag());

    let (canvas_size, output_size, preview_locked) = {
        let eng = runtime.engine.read();
        (
            Vec2::new(
                eng.profile.video.base_width.max(1) as f32,
                eng.profile.video.base_height.max(1) as f32,
            ),
            Vec2::new(
                eng.profile.video.output_width.max(1) as f32,
                eng.profile.video.output_height.max(1) as f32,
            ),
            eng.global.ui.preview_locked,
        )
    };

    let vp = CanvasViewport::compute(
        viewport_rect,
        canvas_size,
        output_size,
        ui_state.preview.scale_mode,
        ui_state.preview.zoom_level,
        ui_state.preview.pan_offset,
    );
    ui_state.preview.last_canvas_rect = Some(vp.canvas_rect);

    // Handle scroll zoom and Space/Middle-button panning before item interactions.
    let (shift, ctrl, alt, space_down, scroll_y) = ui.input(|i| {
        (
            i.modifiers.shift,
            i.modifiers.ctrl || i.modifiers.command,
            i.modifiers.alt,
            i.key_down(egui::Key::Space),
            i.smooth_scroll_delta.y,
        )
    });

    if response.hovered()
        && scroll_y.abs() > 0.0
        && (ctrl || ui_state.preview.scale_mode != PreviewScaleMode::ScaleToWindow)
    {
        let step = if scroll_y > 0.0 { 2 } else { -2 };
        ui_state.preview.zoom_level = (ui_state.preview.zoom_level + step)
            .clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL);
    }

    let is_panning = response.dragged_by(egui::PointerButton::Middle)
        || (space_down && response.dragged_by(egui::PointerButton::Primary));
    if is_panning {
        ui_state.preview.pan_offset += response.drag_delta();
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if space_down && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    // Handle direct scene-item manipulation when unlocked and not panning.
    if let Some(sid) = scene_id {
        if !preview_locked && !is_panning && !space_down {
            handle_canvas_interaction(
                ui,
                &response,
                runtime,
                &mut ui_state.preview,
                sid,
                canvas_id,
                &vp,
                canvas_size,
                shift,
                ctrl,
                alt,
            );
        } else if preview_locked {
            ui_state.preview.hovered_item = None;
            ui_state.preview.drag = None;
            ui_state.preview.marquee_start = None;
            ui_state.preview.marquee_current = None;
            ui_state.preview.active_guides.clear();
            ui_state.preview.active_rotation_overlay = None;
            clear_multi_move_snapshot(ui.ctx(), canvas_id);
        }

        // Right-click selection: if secondary-clicking an unselected item, select it before
        // opening the context menu (matches OBS Studio).
        if response.secondary_clicked() && !preview_locked {
            if let Some(pos_screen) = response.interact_pointer_pos() {
                let pos_canvas = vp.screen_to_canvas(pos_screen);
                let mut eng = runtime.engine.write();
                if let Some(hit_id) = hit_test_top_item(&eng, sid, pos_canvas, canvas_size) {
                    let already_selected = eng
                        .get_scene(sid)
                        .and_then(|s| s.get_item(hit_id))
                        .is_some_and(|it| it.selected);
                    if !already_selected {
                        if let Some(scene) = eng.get_scene_mut(sid) {
                            scene.select_item(hit_id, false);
                        }
                    }
                }
            }
        }

        // Attach the OBS right-click context menu.
        response.context_menu(|ui| {
            render_canvas_context_menu(ui, runtime, ui_state, sid, canvas_size);
        });
    }

    // Recompute viewport in case scroll/pan changed during this frame.
    let vp = CanvasViewport::compute(
        viewport_rect,
        canvas_size,
        output_size,
        ui_state.preview.scale_mode,
        ui_state.preview.zoom_level,
        ui_state.preview.pan_offset,
    );
    ui_state.preview.last_canvas_rect = Some(vp.canvas_rect);

    // Draw themed preview surround, pure #000000 canvas surface, and all OBS overlays.
    let pal = active_palette(ui.ctx());
    let acc_override = preview_accessibility_override(ui.ctx());
    let painter = ui.painter().with_clip_rect(viewport_rect);
    painter.rect_filled(viewport_rect, egui::CornerRadius::ZERO, pal.bg_preview);
    let (overlay_colors, angle_snap_deg) = {
        let eng = runtime.engine.read();
        let active_acc = acc_override
            .as_ref()
            .unwrap_or(&eng.global.accessibility);
        let colors = resolve_preview_overlay_colors(active_acc);
        draw_canvas_surface(&painter, &eng, scene_id, &vp, tex_id);

        if eng.global.ui.snap.show_grid {
            draw_canvas_grid(&painter, &vp, eng.global.ui.snap.grid_divisions, &pal);
        }

        if eng.global.ui.show_safe_areas {
            draw_safe_areas(&painter, &vp);
        }

        if let Some(sid) = scene_id {
            draw_item_overlays(
                &painter,
                &eng,
                &ui_state.preview,
                sid,
                &vp,
                canvas_size,
                colors,
                &pal,
            );
        }
        (colors, eng.global.ui.snap.angle_snap_deg)
    };

    draw_snap_guides(&painter, &ui_state.preview.active_guides, &vp);
    if let Some((center_canvas, angle_deg, snapped)) = ui_state.preview.active_rotation_overlay {
        draw_rotation_angle_grid(
            &painter,
            center_canvas,
            angle_deg,
            snapped,
            angle_snap_deg,
            &vp,
            overlay_colors.select,
            &pal,
        );
    }

    if let (Some(start), Some(current)) = (
        ui_state.preview.marquee_start,
        ui_state.preview.marquee_current,
    ) {
        let marquee_rect = egui::Rect::from_two_pos(start, current);
        let fill = egui::Color32::from_rgba_unmultiplied(
            overlay_colors.hover.r(),
            overlay_colors.hover.g(),
            overlay_colors.hover.b(),
            44,
        );
        painter.rect_filled(marquee_rect, egui::CornerRadius::ZERO, fill);
        painter.rect_stroke(
            marquee_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.5, overlay_colors.hover),
            egui::StrokeKind::Inside,
        );
    }
}

/// Processes hover, click selection, drag move/resize/crop/rotate/marquee, and keyboard
/// arrow nudging on the interactive preview canvas.
#[allow(clippy::too_many_arguments)]
fn handle_canvas_interaction(
    ui: &egui::Ui,
    response: &egui::Response,
    runtime: &mut StudioRuntime,
    preview: &mut PreviewState,
    scene_id: SceneId,
    canvas_id: egui::Id,
    vp: &CanvasViewport,
    canvas_size: Vec2,
    shift: bool,
    ctrl: bool,
    alt: bool,
) {
    let handle_radius_canvas = HANDLE_HIT_RADIUS_SCREEN_PX / vp.scale.max(1e-4);
    let rotate_stem_canvas = ROTATE_STEM_SCREEN_PX / vp.scale.max(1e-4);

    // 1. Hover feedback and cursor icon when idle.
    if preview.drag.is_none() && preview.marquee_start.is_none() {
        if let Some(hover_screen) = response.hover_pos() {
            let hover_canvas = vp.screen_to_canvas(hover_screen);
            let eng = runtime.engine.read();
            if let Some((_, handle)) = hit_test_selected_handles(
                &eng,
                scene_id,
                hover_canvas,
                canvas_size,
                handle_radius_canvas,
                rotate_stem_canvas,
            ) {
                preview.hovered_item = None;
                ui.ctx().set_cursor_icon(cursor_for_handle(handle));
            } else {
                preview.hovered_item =
                    hit_test_top_item(&eng, scene_id, hover_canvas, canvas_size);
            }
        } else {
            preview.hovered_item = None;
        }
    }

    // 2. Primary click (without drag): single or additive toggle selection.
    if response.clicked_by(egui::PointerButton::Primary) {
        response.request_focus();
        if let Some(click_screen) = response.interact_pointer_pos() {
            let click_canvas = vp.screen_to_canvas(click_screen);
            let mut eng = runtime.engine.write();
            let hit = hit_test_top_item(&eng, scene_id, click_canvas, canvas_size);
            if let Some(scene) = eng.get_scene_mut(scene_id) {
                if let Some(hit_id) = hit {
                    if shift {
                        if let Some(item) = scene.get_item_mut(hit_id) {
                            item.selected = !item.selected;
                        }
                    } else {
                        scene.select_item(hit_id, false);
                    }
                } else if !shift {
                    scene.clear_selection();
                }
            }
        }
    }

    // 3. Drag start: handles -> item body -> marquee box.
    if response.drag_started_by(egui::PointerButton::Primary) {
        response.request_focus();
        if let Some(start_screen) = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
        {
            let start_canvas = vp.screen_to_canvas(start_screen);
            let mut eng = runtime.engine.write();
            if let Some((item_id, handle)) = hit_test_selected_handles(
                &eng,
                scene_id,
                start_canvas,
                canvas_size,
                handle_radius_canvas,
                rotate_stem_canvas,
            ) {
                let item_info = eng.get_scene(scene_id).and_then(|s| {
                    let it = s.get_item(item_id)?;
                    let src_size = resolve_item_source_size(&eng, it, canvas_size);
                    Some((it.transform.clone(), src_size))
                });
                if let Some((initial_transform, source_size)) = item_info {
                    let undo_label = if handle == HandleKind::Rotate {
                        "Rotate Scene Item"
                    } else if alt {
                        "Crop Scene Item"
                    } else {
                        "Resize Scene Item"
                    };
                    eng.push_undo(undo_label);
                    preview.drag = Some(PreviewDrag {
                        item_id,
                        handle: Some(handle),
                        start_pointer_canvas: start_canvas,
                        initial_transform,
                        source_size,
                    });
                    preview.marquee_start = None;
                    preview.marquee_current = None;
                    clear_multi_move_snapshot(ui.ctx(), canvas_id);
                }
            } else if let Some(hit_id) =
                hit_test_top_item(&eng, scene_id, start_canvas, canvas_size)
            {
                let already_selected = eng
                    .get_scene(scene_id)
                    .and_then(|s| s.get_item(hit_id))
                    .is_some_and(|it| it.selected);
                if !already_selected {
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        scene.select_item(hit_id, shift);
                    }
                }

                let initial_items: Vec<(SceneItemId, Transform2D, Vec2)> = eng
                    .get_scene(scene_id)
                    .map(|s| {
                        s.items
                            .iter()
                            .filter(|it| it.selected && it.visible && !it.locked)
                            .map(|it| {
                                let sz = resolve_item_source_size(&eng, it, canvas_size);
                                (it.id, it.transform.clone(), sz)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                if !initial_items.is_empty() {
                    eng.push_undo("Move Scene Item");
                    let (primary_id, primary_tf, primary_sz) = initial_items
                        .iter()
                        .find(|(id, _, _)| *id == hit_id)
                        .cloned()
                        .unwrap_or_else(|| initial_items[0].clone());
                    preview.drag = Some(PreviewDrag {
                        item_id: primary_id,
                        handle: None,
                        start_pointer_canvas: start_canvas,
                        initial_transform: primary_tf,
                        source_size: primary_sz,
                    });
                    store_multi_move_snapshot(ui.ctx(), canvas_id, initial_items);
                    preview.marquee_start = None;
                    preview.marquee_current = None;
                }
            } else {
                if !shift {
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        scene.clear_selection();
                    }
                }
                preview.drag = None;
                clear_multi_move_snapshot(ui.ctx(), canvas_id);
                preview.marquee_start = Some(start_screen);
                preview.marquee_current = Some(start_screen);
            }
        }
    }

    // 4. Active drag update.
    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some(cur_screen) = ui.input(|i| i.pointer.interact_pos()) {
            let cur_canvas = vp.screen_to_canvas(cur_screen);
            if let Some(drag) = preview.drag.clone() {
                match drag.handle {
                    None => {
                        let initial_items = load_multi_move_snapshot(ui.ctx(), canvas_id)
                            .unwrap_or_else(|| {
                                vec![(
                                    drag.item_id,
                                    drag.initial_transform.clone(),
                                    drag.source_size,
                                )]
                            });
                        let raw_delta = cur_canvas - drag.start_pointer_canvas;

                        // Compute union AABB of all dragged items at the tentative position.
                        let mut corners_acc = Vec::with_capacity(initial_items.len() * 2);
                        for (_, init_tf, src_sz) in &initial_items {
                            let mut tf = init_tf.clone();
                            tf.pos += raw_delta;
                            let comp = tf.compute(*src_sz);
                            corners_acc.push(comp.aabb.min);
                            corners_acc.push(comp.aabb.max);
                        }
                        let tentative_aabb = Aabb::from_points(&corners_acc);

                        let dragged_ids: Vec<SceneItemId> =
                            initial_items.iter().map(|(id, _, _)| *id).collect();
                        let mut eng = runtime.engine.write();
                        let other_aabbs: Vec<Aabb> = eng
                            .get_scene(scene_id)
                            .map(|s| {
                                s.items
                                    .iter()
                                    .filter(|it| {
                                        it.visible
                                            && !dragged_ids.contains(&it.id)
                                            && item_has_video(&eng, it)
                                    })
                                    .map(|it| {
                                        let sz = resolve_item_source_size(&eng, it, canvas_size);
                                        it.transform.compute(sz).aabb
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let mut snap_cfg = eng.global.ui.snap.clone();
                        if ctrl {
                            snap_cfg.enabled = false;
                        }
                        let snap =
                            compute_snap(tentative_aabb, canvas_size, &other_aabbs, &snap_cfg);
                        preview.active_guides = snap.guides;
                        let final_delta = raw_delta + snap.delta;

                        if let Some(scene) = eng.get_scene_mut(scene_id) {
                            for (item_id, init_tf, _) in &initial_items {
                                if let Some(item) = scene.get_item_mut(*item_id) {
                                    item.transform.pos = init_tf.pos + final_delta;
                                }
                            }
                        }
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
                    }
                    Some(HandleKind::Rotate) => {
                        preview.active_guides.clear();
                        let center = drag.initial_transform.compute(drag.source_size).aabb.center();
                        let start_angle_rad = (drag.start_pointer_canvas.y - center.y)
                            .atan2(drag.start_pointer_canvas.x - center.x);
                        let cur_angle = (cur_canvas.y - center.y).atan2(cur_canvas.x - center.x);
                        let delta_deg = (cur_angle - start_angle_rad).to_degrees();

                        let mut eng = runtime.engine.write();
                        let snap_enabled = eng.global.ui.snap.enabled && !ctrl;
                        let step_deg = eng.global.ui.snap.angle_snap_deg;
                        let (snapped_deg, did_snap) = snap_rotation_deg_with_step(
                            drag.initial_transform.rot_deg + delta_deg,
                            step_deg,
                            shift,
                            snap_enabled,
                        );
                        preview.active_rotation_overlay = Some((center, snapped_deg, did_snap));

                        let mut updated = drag.initial_transform.clone();
                        updated.rot_deg = snapped_deg;
                        let after = updated.compute(drag.source_size);
                        updated.pos += center - after.aabb.center();

                        if let Some(scene) = eng.get_scene_mut(scene_id) {
                            if let Some(item) = scene.get_item_mut(drag.item_id) {
                                item.transform = updated;
                            }
                        }
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    Some(handle) => {
                        preview.active_rotation_overlay = None;
                        let mut eng = runtime.engine.write();
                        let other_aabbs: Vec<Aabb> = eng
                            .get_scene(scene_id)
                            .map(|s| {
                                s.items
                                    .iter()
                                    .filter(|it| it.visible && it.id != drag.item_id)
                                    .map(|it| {
                                        let sz = resolve_item_source_size(&eng, it, canvas_size);
                                        it.transform.compute(sz).aabb
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let mut snap_cfg = eng.global.ui.snap.clone();
                        if ctrl {
                            snap_cfg.enabled = false;
                        }

                        let (updated, guides) = if alt {
                            apply_handle_crop_snapped(
                                &drag.initial_transform,
                                drag.source_size,
                                handle,
                                drag.start_pointer_canvas,
                                cur_canvas,
                                canvas_size,
                                &other_aabbs,
                                &snap_cfg,
                            )
                        } else {
                            apply_handle_resize_snapped(
                                &drag.initial_transform,
                                drag.source_size,
                                handle,
                                cur_canvas,
                                shift,
                                canvas_size,
                                &other_aabbs,
                                &snap_cfg,
                            )
                        };
                        preview.active_guides = guides;
                        if let Some(scene) = eng.get_scene_mut(scene_id) {
                            if let Some(item) = scene.get_item_mut(drag.item_id) {
                                item.transform = updated;
                            }
                        }
                        ui.ctx().set_cursor_icon(cursor_for_handle(handle));
                    }
                }
            } else if let Some(start_screen) = preview.marquee_start {
                preview.marquee_current = Some(cur_screen);
                preview.active_guides.clear();
                let start_canvas = vp.screen_to_canvas(start_screen);
                let marquee_aabb = Aabb::from_points(&[start_canvas, cur_canvas]);

                let mut eng = runtime.engine.write();
                let item_aabbs: Vec<(SceneItemId, bool)> = eng
                    .get_scene(scene_id)
                    .map(|s| {
                        s.items
                            .iter()
                            .map(|it| {
                                if !it.visible || it.locked || !item_has_video(&eng, it) {
                                    return (it.id, false);
                                }
                                let sz = resolve_item_source_size(&eng, it, canvas_size);
                                let hit = it.transform.compute(sz).aabb.intersects(&marquee_aabb);
                                (it.id, hit)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                if let Some(scene) = eng.get_scene_mut(scene_id) {
                    for (id, sel) in item_aabbs {
                        if let Some(item) = scene.get_item_mut(id) {
                            item.selected = sel;
                        }
                    }
                }
            }
        }
    }

    // 5. Drag stop: clear drag state & guides.
    if response.drag_stopped() {
        preview.drag = None;
        preview.marquee_start = None;
        preview.marquee_current = None;
        preview.active_guides.clear();
        preview.active_rotation_overlay = None;
        clear_multi_move_snapshot(ui.ctx(), canvas_id);
    }

    // 6. Keyboard arrow nudging (1px default, 10px with Shift) when preview has focus.
    if response.has_focus() && !ui.ctx().text_edit_focused() {
        let step = if shift { 10.0 } else { 1.0 };
        let nudge = ui.input(|i| {
            let mut d = Vec2::ZERO;
            if i.key_pressed(egui::Key::ArrowLeft) {
                d.x -= step;
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                d.x += step;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                d.y -= step;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                d.y += step;
            }
            d
        });

        if nudge != Vec2::ZERO {
            let mut eng = runtime.engine.write();
            let nudge_ids: Vec<SceneItemId> = eng
                .get_scene(scene_id)
                .map(|s| {
                    s.items
                        .iter()
                        .filter(|it| {
                            it.selected && it.visible && !it.locked && item_has_video(&eng, it)
                        })
                        .map(|it| it.id)
                        .collect()
                })
                .unwrap_or_default();
            if !nudge_ids.is_empty() {
                eng.push_undo("Nudge Scene Item");
                if let Some(scene) = eng.get_scene_mut(scene_id) {
                    for id in nudge_ids {
                        if let Some(item) = scene.get_item_mut(id) {
                            item.transform.pos += nudge;
                        }
                    }
                }
            }
        }
    }
}

/// Snapshot of the currently selected scene item needed by the Preview right-click context menu.
struct SelectedMenuInfo {
    item_id: SceneItemId,
    source_id: SourceId,
    item_name: String,
    scale_filter: ScaleType,
    blend_mode: BlendMode,
    blend_method: BlendMethod,
    deinterlace: DeinterlaceMode,
    is_group: bool,
    is_group_or_scene: bool,
    src_size: Vec2,
}

/// Creates a new source from the Preview right-click `Add ->` submenu, selects its item in
/// `scene_id`, and opens the Properties dialog for immediate configuration.
fn add_source_from_preview_menu(
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    scene_id: SceneId,
    type_id: &str,
    display_name: &str,
    fallback_caps: SourceCaps,
) {
    let created_id = runtime.create_and_add_source(type_id, display_name).or_else(|| {
        let id = {
            let mut eng = runtime.engine.write();
            let existing: Vec<String> = eng
                .collection
                .sources
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let unique_name = next_unique_source_name(&existing, display_name);
            let id = eng
                .create_source(type_id, unique_name, SourceKind::Input, fallback_caps)
                .ok()?;
            if let Some(defaults) = default_settings_for_source_type(type_id) {
                if let Some(rec) = eng.get_source_mut(id) {
                    rec.settings = defaults;
                }
            }
            let _ = eng.add_source_to_scene(scene_id, id);
            id
        };
        runtime.sync_source_settings(id);
        if fallback_caps.contains(SourceCaps::AUDIO) {
            runtime.sync_source_audio(id);
            runtime.sync_source_filters(id);
        }
        Some(id)
    });

    if let Some(source_id) = created_id {
        let lang = {
            let mut eng = runtime.engine.write();
            if let Some(scene) = eng.get_scene_mut(scene_id) {
                if let Some(last_id) = scene.items.last().map(|it| it.id) {
                    scene.select_item(last_id, false);
                }
            }
            UiLanguage::from_code(&eng.global.language)
        };
        ui_state.properties_source = Some(source_id);
        ui_state.set_status(if lang.is_zh() {
            format!("已添加来源：{display_name}")
        } else {
            format!("Added source: {display_name}")
        });
    }
}

/// Renders the complete OBS 32 right-click context menu for the interactive preview canvas.
fn render_canvas_context_menu(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    scene_id: SceneId,
    canvas_size: Vec2,
) {
    let (
        selected_info,
        can_group_selected,
        mut preview_enabled,
        mut preview_locked,
        base_w,
        base_h,
        out_w,
        out_h,
    ) = {
        let eng = runtime.engine.read();
        let (sel, can_group) = if let Some(scene) = eng.get_scene(scene_id) {
            let selected_items = scene.selected_items();
            let can_grp = !selected_items.is_empty()
                && !selected_items.iter().any(|it| it.is_group());
            let info = selected_items.into_iter().last().map(|it| {
                let sz = resolve_item_source_size(&eng, it, canvas_size);
                let src = eng.get_source(it.source_id);
                let deinterlace = src.map_or(DeinterlaceMode::Disable, |s| s.deinterlace);
                let kind = src.map_or(SourceKind::Input, |s| s.kind);
                let type_id = src.map_or("", |s| s.type_id.as_str());
                SelectedMenuInfo {
                    item_id: it.id,
                    source_id: it.source_id,
                    item_name: it.name.clone(),
                    scale_filter: it.scale_filter,
                    blend_mode: it.blend_mode,
                    blend_method: it.blend_method,
                    deinterlace,
                    is_group: it.is_group(),
                    is_group_or_scene: is_group_or_scene_source(it.is_group(), kind, type_id),
                    src_size: sz,
                }
            });
            (info, can_grp)
        } else {
            (None, false)
        };
        (
            sel,
            can_group,
            eng.global.ui.preview_enabled,
            eng.global.ui.preview_locked,
            eng.profile.video.base_width,
            eng.profile.video.base_height,
            eng.profile.video.output_width,
            eng.profile.video.output_height,
        )
    };

    let lang = active_language(ui.ctx());
    // 1. Add -> quick Add Source submenu.
    ui.menu_button(tr(lang, "Add"), |ui| {
        for desc in SourceRegistry::descriptors() {
            let disp = tr(lang, desc.display_name);
            if ui.button(disp).clicked() {
                add_source_from_preview_menu(
                    runtime,
                    ui_state,
                    scene_id,
                    desc.type_id,
                    disp,
                    desc.caps,
                );
                ui.close();
            }
        }
        ui.separator();
        for &(type_id, display_name, caps) in &PREVIEW_ADD_CAPTURE_ENTRIES {
            let disp = tr(lang, display_name);
            if ui.button(disp).clicked() {
                add_source_from_preview_menu(
                    runtime,
                    ui_state,
                    scene_id,
                    type_id,
                    disp,
                    caps,
                );
                ui.close();
            }
        }
    });

    ui.separator();

    // 2. Clipboard: Copy, Paste (Reference), Paste (Duplicate), Copy Filters, Paste Filters.
    let has_selection = selected_info.is_some();
    if ui
        .add_enabled(has_selection, egui::Button::new(tr(lang, "Copy")))
        .clicked()
    {
        crate::menubar::copy_selected_items(runtime, ui_state);
        ui.close();
    }
    if ui.button(tr(lang, "Paste (Reference)")).clicked() {
        crate::menubar::paste_items_reference(runtime, ui_state);
        ui.close();
    }
    if ui.button(tr(lang, "Paste (Duplicate)")).clicked() {
        crate::menubar::paste_items_duplicate(runtime, ui_state);
        ui.close();
    }
    if let Some(ref sel) = selected_info {
        if ui.button(tr(lang, "Copy Filters")).clicked() {
            crate::menubar::copy_source_filters(runtime, ui_state, sel.source_id);
            ui.close();
        }
        if ui.button(tr(lang, "Paste Filters")).clicked() {
            crate::menubar::paste_source_filters(runtime, ui_state, sel.source_id);
            ui.close();
        }
    } else {
        let _ = ui.add_enabled(false, egui::Button::new(tr(lang, "Copy Filters")));
        let _ = ui.add_enabled(false, egui::Button::new(tr(lang, "Paste Filters")));
    }

    ui.separator();

    // 3. Selected-item operations: Transform, Order, Scale Filtering, Blending Mode,
    //    Blending Method, Deinterlacing, Group/Ungroup, Rename, Resize output.
    if let Some(ref sel) = selected_info {
        let item_id = sel.item_id;
        let source_id = sel.source_id;
        let src_size = sel.src_size;

        ui.menu_button(tr(lang, "Transform"), |ui| {
            if ui.button(tr(lang, "Edit Transform...")).clicked() {
                ui_state.show_transform_dialog = true;
                ui.close();
            }
            if ui.button(tr(lang, "Copy Transform")).clicked() {
                crate::menubar::copy_selected_transform(runtime, ui_state);
                ui.close();
            }
            if ui.button(tr(lang, "Paste Transform")).clicked() {
                crate::menubar::paste_transform_to_selected(runtime, ui_state);
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Reset Transform")).clicked() {
                apply_transform_action(runtime, scene_id, item_id, "Reset Transform", |tf| {
                    tf.reset();
                });
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Rotate 90 degrees CW")).clicked() {
                apply_transform_around_center(
                    runtime,
                    scene_id,
                    item_id,
                    src_size,
                    "Rotate 90 deg CW",
                    |tf| tf.rotate_by(90.0),
                );
                ui.close();
            }
            if ui.button(tr(lang, "Rotate 90 degrees CCW")).clicked() {
                apply_transform_around_center(
                    runtime,
                    scene_id,
                    item_id,
                    src_size,
                    "Rotate 90 deg CCW",
                    |tf| tf.rotate_by(-90.0),
                );
                ui.close();
            }
            if ui.button(tr(lang, "Rotate 180 degrees")).clicked() {
                apply_transform_around_center(
                    runtime,
                    scene_id,
                    item_id,
                    src_size,
                    "Rotate 180 deg",
                    |tf| tf.rotate_by(180.0),
                );
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Flip Horizontal")).clicked() {
                apply_transform_around_center(
                    runtime,
                    scene_id,
                    item_id,
                    src_size,
                    "Flip Horizontal",
                    |tf| tf.flip_horizontal(),
                );
                ui.close();
            }
            if ui.button(tr(lang, "Flip Vertical")).clicked() {
                apply_transform_around_center(
                    runtime,
                    scene_id,
                    item_id,
                    src_size,
                    "Flip Vertical",
                    |tf| tf.flip_vertical(),
                );
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Fit to screen")).clicked() {
                apply_transform_action(runtime, scene_id, item_id, "Fit to Screen", |tf| {
                    tf.fit_to_screen(src_size, canvas_size);
                });
                ui.close();
            }
            if ui.button(tr(lang, "Stretch to screen")).clicked() {
                apply_transform_action(runtime, scene_id, item_id, "Stretch to Screen", |tf| {
                    tf.stretch_to_screen(src_size, canvas_size);
                });
                ui.close();
            }
            if ui.button(tr(lang, "Center to screen")).clicked() {
                apply_transform_action(runtime, scene_id, item_id, "Center to Screen", |tf| {
                    tf.center_to_screen(src_size, canvas_size);
                });
                ui.close();
            }
            if ui.button(tr(lang, "Center Horizontally")).clicked() {
                apply_transform_action(
                    runtime,
                    scene_id,
                    item_id,
                    "Center Horizontally",
                    |tf| tf.center_horizontally(src_size, canvas_size),
                );
                ui.close();
            }
            if ui.button(tr(lang, "Center Vertically")).clicked() {
                apply_transform_action(runtime, scene_id, item_id, "Center Vertically", |tf| {
                    tf.center_vertically(src_size, canvas_size);
                });
                ui.close();
            }
        });

        ui.menu_button(tr(lang, "Order"), |ui| {
            if ui.button(tr(lang, "Move Up")).clicked() {
                let _ = runtime
                    .engine
                    .write()
                    .reorder_scene_item(scene_id, item_id, OrderMove::Up);
                ui.close();
            }
            if ui.button(tr(lang, "Move Down")).clicked() {
                let _ = runtime
                    .engine
                    .write()
                    .reorder_scene_item(scene_id, item_id, OrderMove::Down);
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Move to Top")).clicked() {
                let _ = runtime
                    .engine
                    .write()
                    .reorder_scene_item(scene_id, item_id, OrderMove::Top);
                ui.close();
            }
            if ui.button(tr(lang, "Move to Bottom")).clicked() {
                let _ = runtime
                    .engine
                    .write()
                    .reorder_scene_item(scene_id, item_id, OrderMove::Bottom);
                ui.close();
            }
        });

        ui.menu_button(tr(lang, "Scale Filtering"), |ui| {
            let filters = [
                ("Disable", ScaleType::Disable),
                ("Point", ScaleType::Point),
                ("Bilinear", ScaleType::Bilinear),
                ("Bicubic", ScaleType::Bicubic),
                ("Lanczos", ScaleType::Lanczos),
                ("Area", ScaleType::Area),
            ];
            for (label, mode) in filters {
                if ui
                    .selectable_label(sel.scale_filter == mode, tr(lang, label))
                    .clicked()
                {
                    let mut eng = runtime.engine.write();
                    eng.push_undo("Set Scale Filtering");
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        if let Some(item) = scene.get_item_mut(item_id) {
                            item.scale_filter = mode;
                        }
                    }
                    ui.close();
                }
            }
        });

        ui.menu_button(tr(lang, "Blending Mode"), |ui| {
            let modes = [
                ("Normal", BlendMode::Normal),
                ("Additive", BlendMode::Additive),
                ("Subtract", BlendMode::Subtract),
                ("Screen", BlendMode::Screen),
                ("Multiply", BlendMode::Multiply),
                ("Lighten", BlendMode::Lighten),
                ("Darken", BlendMode::Darken),
            ];
            for (label, mode) in modes {
                if ui
                    .selectable_label(sel.blend_mode == mode, tr(lang, label))
                    .clicked()
                {
                    let mut eng = runtime.engine.write();
                    eng.push_undo("Set Blending Mode");
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        if let Some(item) = scene.get_item_mut(item_id) {
                            item.blend_mode = mode;
                        }
                    }
                    ui.close();
                }
            }
        });

        ui.menu_button(tr(lang, "Blending Method"), |ui| {
            for (label, method) in [
                ("Default", BlendMethod::Default),
                ("SRGB Off", BlendMethod::SrgbOff),
            ] {
                if ui
                    .selectable_label(sel.blend_method == method, tr(lang, label))
                    .clicked()
                {
                    let mut eng = runtime.engine.write();
                    eng.push_undo("Set Blending Method");
                    if let Some(scene) = eng.get_scene_mut(scene_id) {
                        if let Some(item) = scene.get_item_mut(item_id) {
                            item.blend_method = method;
                        }
                    }
                    ui.close();
                }
            }
        });

        ui.menu_button(tr(lang, "Deinterlacing"), |ui| {
            let modes = [
                ("Disable", DeinterlaceMode::Disable),
                ("Discard", DeinterlaceMode::Discard),
                ("Retro", DeinterlaceMode::Retro),
                ("Blend", DeinterlaceMode::Blend),
                ("Blend 2x", DeinterlaceMode::Blend2x),
                ("Linear", DeinterlaceMode::Linear),
                ("Linear 2x", DeinterlaceMode::Linear2x),
                ("Yadif", DeinterlaceMode::Yadif),
                ("Yadif 2x", DeinterlaceMode::Yadif2x),
            ];
            for (label, mode) in modes {
                if ui
                    .selectable_label(sel.deinterlace == mode, tr(lang, label))
                    .clicked()
                {
                    let mut eng = runtime.engine.write();
                    eng.push_undo("Set Deinterlacing");
                    if let Some(src) = eng.get_source_mut(source_id) {
                        src.deinterlace = mode;
                    }
                    ui.close();
                }
            }
        });

        ui.separator();

        if sel.is_group {
            if ui.button(tr(lang, "Ungroup")).clicked() {
                let mut eng = runtime.engine.write();
                eng.push_undo("Ungroup Items");
                if let Some(scene) = eng.get_scene_mut(scene_id) {
                    let _ = scene.ungroup_item(item_id);
                }
                ui_state.set_status(tr(lang, "Ungrouped items"));
                ui.close();
            }
        } else if ui
            .add_enabled(
                can_group_selected,
                egui::Button::new(tr(lang, "Group Selected Items")),
            )
            .clicked()
        {
            let mut eng = runtime.engine.write();
            let existing: Vec<String> = eng
                .collection
                .sources
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let group_name = next_unique_source_name(&existing, tr(lang, "Group"));
            if let Ok(group_src_id) =
                eng.create_source("group", &group_name, SourceKind::Group, SourceCaps::VIDEO)
            {
                let sizes: HashMap<SourceId, (u32, u32)> = eng
                    .collection
                    .sources
                    .iter()
                    .map(|s| (s.id, (s.width, s.height)))
                    .collect();
                eng.push_undo(format!("Group Selected into '{group_name}'"));
                if let Some(scene) = eng.get_scene_mut(scene_id) {
                    let _ = scene.group_selected_items(group_name.clone(), group_src_id, &sizes);
                }
                ui_state.set_status(if lang.is_zh() {
                    format!("已将选中项编组为“{group_name}”")
                } else {
                    format!("Grouped selected items into '{group_name}'")
                });
            }
            ui.close();
        }

        if ui.button(tr(lang, "Rename")).clicked() {
            ui_state.rename_item_target = Some((item_id, sel.item_name.clone()));
            ui_state.set_status(if lang.is_zh() {
                format!("正在来源停靠窗口中重命名“{}”", sel.item_name)
            } else {
                format!("Renaming '{}' in Sources dock", sel.item_name)
            });
            ui.close();
        }

        if ui.button(tr(lang, "Resize output (source size)")).clicked() {
            let new_w = src_size.x.round().max(1.0) as u32;
            let new_h = src_size.y.round().max(1.0) as u32;
            {
                let mut eng = runtime.engine.write();
                eng.profile.video.base_width = new_w;
                eng.profile.video.base_height = new_h;
                eng.profile.video.output_width = new_w;
                eng.profile.video.output_height = new_h;
                eng.collection.resolution = (new_w, new_h);
            }
            ui_state.set_status(if lang.is_zh() {
                format!("已将画布和输出大小调整为 {new_w}x{new_h}")
            } else {
                format!("Resized canvas & output to {new_w}x{new_h}")
            });
            ui.close();
        }

        ui.separator();
    }

    // 4. Screenshot actions.
    if ui.button(tr(lang, "Screenshot (Preview)")).clicked() {
        match runtime.save_preview_screenshot() {
            Ok(path) => ui_state.set_status(if lang.is_zh() {
                format!("已保存截图：{}", path.display())
            } else {
                format!("Saved screenshot: {}", path.display())
            }),
            Err(err) => ui_state.set_status(if lang.is_zh() {
                format!("截图失败：{err}")
            } else {
                format!("Screenshot failed: {err}")
            }),
        }
        ui.close();
    }
    if let Some(ref sel) = selected_info {
        if ui.button(tr(lang, "Screenshot (Source)")).clicked() {
            match runtime.save_source_screenshot(sel.source_id) {
                Ok(path) => {
                    ui_state.set_status(if lang.is_zh() {
                        format!("已保存来源截图：{}", path.display())
                    } else {
                        format!("Saved source screenshot: {}", path.display())
                    });
                }
                Err(err) => ui_state.set_status(if lang.is_zh() {
                    format!("来源截图失败：{err}")
                } else {
                    format!("Source screenshot failed: {err}")
                }),
            }
            ui.close();
        }
    }

    ui.separator();

    // 5. Canvas-wide preview toggles, scaling modes, and zoom actions.
    if ui
        .checkbox(&mut preview_enabled, tr(lang, "Enable Preview"))
        .changed()
    {
        runtime.engine.write().global.ui.preview_enabled = preview_enabled;
        ui_state.set_status(if preview_enabled {
            tr(lang, "Preview enabled")
        } else {
            tr(lang, "Preview disabled")
        });
        ui.close();
    }

    if ui
        .checkbox(&mut preview_locked, tr(lang, "Lock Preview"))
        .changed()
    {
        runtime.engine.write().global.ui.preview_locked = preview_locked;
    }

    ui.menu_button(tr(lang, "Grid & Snapping"), |ui| {
        let mut snap = runtime.engine.read().global.ui.snap.clone();
        let mut changed = false;
        changed |= ui
            .checkbox(&mut snap.enabled, tr(lang, "Enable Snapping"))
            .changed();
        ui.separator();
        if ui
            .checkbox(&mut snap.show_grid, tr(lang, "Show Alignment Grid"))
            .changed()
        {
            if snap.show_grid {
                snap.snap_grid = true;
            }
            changed = true;
        }
        changed |= ui
            .checkbox(&mut snap.snap_grid, tr(lang, "Snap to Grid"))
            .changed();
        changed |= ui
            .checkbox(&mut snap.snap_screen_edges, tr(lang, "Snap to Canvas Edges"))
            .changed();
        changed |= ui
            .checkbox(&mut snap.snap_center, tr(lang, "Snap to Canvas Middle"))
            .changed();
        changed |= ui
            .checkbox(&mut snap.snap_sources, tr(lang, "Snap to Other Sources"))
            .changed();
        ui.separator();
        ui.menu_button(
            format!(
                "{} ({1}x{1})",
                tr(lang, "Grid Divisions"),
                snap.grid_divisions.clamp(2, 32)
            ),
            |ui| {
                for &(divs, label) in &[
                    (2, "2x2 (Halves)"),
                    (3, "3x3 (Thirds)"),
                    (4, "4x4 (Quarters)"),
                    (6, "6x6"),
                    (8, "8x8"),
                    (12, "12x12"),
                    (16, "16x16"),
                ] {
                    if ui
                        .selectable_label(snap.grid_divisions == divs, tr(lang, label))
                        .clicked()
                    {
                        snap.grid_divisions = divs;
                        snap.show_grid = true;
                        snap.snap_grid = true;
                        changed = true;
                        ui.close();
                    }
                }
            },
        );
        let angle_lbl = if snap.angle_snap_deg <= 0.0 {
            format!("{} ({})", tr(lang, "Angle Snap"), tr(lang, "Off"))
        } else {
            format!("{} ({:.0} deg)", tr(lang, "Angle Snap"), snap.angle_snap_deg)
        };
        ui.menu_button(angle_lbl, |ui| {
            for &(deg, label) in &[
                (0.0_f32, "Off"),
                (5.0, "5 deg"),
                (15.0, "15 deg (Default)"),
                (30.0, "30 deg"),
                (45.0, "45 deg"),
                (90.0, "90 deg"),
            ] {
                if ui
                    .selectable_label((snap.angle_snap_deg - deg).abs() < 0.1, tr(lang, label))
                    .clicked()
                {
                    snap.angle_snap_deg = deg;
                    changed = true;
                    ui.close();
                }
            }
        });
        if changed {
            runtime.engine.write().global.ui.snap = snap;
        }
    });

    ui.menu_button(tr(lang, "Preview Scaling"), |ui| {
        if ui
            .selectable_label(
                ui_state.preview.scale_mode == PreviewScaleMode::ScaleToWindow,
                tr(lang, "Scale to Window"),
            )
            .clicked()
        {
            ui_state.preview.scale_mode = PreviewScaleMode::ScaleToWindow;
            ui_state.preview.zoom_level = 0;
            ui_state.preview.pan_offset = egui::Vec2::ZERO;
            ui.close();
        }
        if ui
            .selectable_label(
                ui_state.preview.scale_mode == PreviewScaleMode::Canvas,
                if lang.is_zh() {
                    format!("画布 (1:1) — {base_w}x{base_h}")
                } else {
                    format!("Canvas (1:1) — {base_w}x{base_h}")
                },
            )
            .clicked()
        {
            ui_state.preview.scale_mode = PreviewScaleMode::Canvas;
            ui.close();
        }
        if ui
            .selectable_label(
                ui_state.preview.scale_mode == PreviewScaleMode::Output,
                if lang.is_zh() {
                    format!("输出 ({out_w}x{out_h})")
                } else {
                    format!("Output ({out_w}x{out_h})")
                },
            )
            .clicked()
        {
            ui_state.preview.scale_mode = PreviewScaleMode::Output;
            ui.close();
        }

        ui.separator();

        let can_zoom_in = ui_state.preview.zoom_level < MAX_ZOOM_LEVEL;
        if ui
            .add_enabled(can_zoom_in, egui::Button::new(tr(lang, "Zoom In")))
            .clicked()
        {
            ui_state.preview.zoom_level =
                (ui_state.preview.zoom_level + CONTEXT_MENU_ZOOM_STEP).min(MAX_ZOOM_LEVEL);
            ui.close();
        }
        let can_zoom_out = ui_state.preview.zoom_level > MIN_ZOOM_LEVEL;
        if ui
            .add_enabled(can_zoom_out, egui::Button::new(tr(lang, "Zoom Out")))
            .clicked()
        {
            ui_state.preview.zoom_level =
                (ui_state.preview.zoom_level - CONTEXT_MENU_ZOOM_STEP).max(MIN_ZOOM_LEVEL);
            ui.close();
        }
        let pct = (zoom_factor(ui_state.preview.zoom_level) * 100.0).round() as i32;
        if ui
            .button(if lang.is_zh() {
                format!("重置缩放 ({pct}%)")
            } else {
                format!("Reset Zoom ({pct}%)")
            })
            .clicked()
        {
            ui_state.preview.zoom_level = 0;
            ui_state.preview.pan_offset = egui::Vec2::ZERO;
            ui.close();
        }
    });

    // 6. Selected source quick dialogs and Remove action.
    if let Some(sel) = selected_info {
        ui.separator();
        if ui.button(tr(lang, "Filters")).clicked() {
            ui_state.filters_source = Some(sel.source_id);
            ui.close();
        }
        if ui
            .add_enabled(
                !sel.is_group_or_scene,
                egui::Button::new(tr(lang, "Properties")),
            )
            .clicked()
        {
            ui_state.properties_source = Some(sel.source_id);
            ui.close();
        }
        ui.separator();
        if ui
            .button(egui::RichText::new(tr(lang, "Remove")).color(SELECT_RED))
            .clicked()
        {
            let mut eng = runtime.engine.write();
            let to_remove: Vec<SceneItemId> = eng
                .get_scene(scene_id)
                .map(|s| {
                    let ids: Vec<SceneItemId> = s
                        .items
                        .iter()
                        .filter(|it| it.selected)
                        .map(|it| it.id)
                        .collect();
                    if ids.is_empty() {
                        vec![sel.item_id]
                    } else {
                        ids
                    }
                })
                .unwrap_or_else(|| vec![sel.item_id]);
            for id in to_remove {
                let _ = eng.remove_scene_item(scene_id, id);
                if ui_state
                    .rename_item_target
                    .as_ref()
                    .is_some_and(|(target_id, _)| *target_id == id)
                {
                    ui_state.rename_item_target = None;
                }
            }
            ui.close();
        }
    }
}

/// Computes the displayed preview scale percentage (e.g. `55` for 55%) matching OBS 32.0.2.
///
/// Uses the actual rendered canvas width ratio `last_canvas_rect.width() / base_width` when
/// available, falling back to `zoom_factor(zoom_level) * 100%`.
#[must_use]
fn effective_preview_zoom_percent(
    last_canvas_rect: Option<egui::Rect>,
    base_width: u32,
    zoom_level: i32,
) -> i32 {
    if let (Some(rect), true) = (last_canvas_rect, base_width > 0) {
        let ratio = rect.width() / base_width as f32;
        if ratio.is_finite() && ratio > 0.0 {
            return (ratio * 100.0).round().max(1.0) as i32;
        }
    }
    (zoom_factor(zoom_level) * 100.0).round().max(1.0) as i32
}

/// Renders the sleek `22px` OBS 32.0.2 mini zoom strip directly beneath the preview canvas
/// (`-  55%  +  [Scale to Window v]`) with flat borderless `-`/`+` buttons, tiny muted
/// scale readout, and compact flat scaling-mode dropdown.
fn render_mini_zoom_bar(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (base_w, base_h, out_w, out_h) = {
        let eng = runtime.engine.read();
        (
            eng.profile.video.base_width,
            eng.profile.video.base_height,
            eng.profile.video.output_width,
            eng.profile.video.output_height,
        )
    };

    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    egui::Frame::new()
        .fill(pal.bg_window)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height((MINI_ZOOM_BAR_HEIGHT - 2.0).max(16.0));
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().button_padding = egui::vec2(6.0, 1.0);
            ui.spacing_mut().interact_size.y = 18.0;

            ui.horizontal_centered(|ui| {
                let btn_size = egui::vec2(18.0, 18.0);
                if inline_icon_button(
                    ui,
                    btn_size,
                    Icon::Minus,
                    pal.text_muted,
                    tr(lang, "Zoom Out"),
                )
                .clicked()
                {
                    ui_state.preview.zoom_level =
                        (ui_state.preview.zoom_level - CONTEXT_MENU_ZOOM_STEP).max(MIN_ZOOM_LEVEL);
                }

                let pct = effective_preview_zoom_percent(
                    ui_state.preview.last_canvas_rect,
                    base_w,
                    ui_state.preview.zoom_level,
                );
                let pct_resp = ui
                    .add(
                        egui::Label::new(
                            egui::RichText::new(format!("{pct}%"))
                                .color(pal.text_muted)
                                .size(11.0),
                        )
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(tr(lang, "Click to reset zoom"));
                if pct_resp.clicked() {
                    ui_state.preview.zoom_level = 0;
                    ui_state.preview.pan_offset = egui::Vec2::ZERO;
                }

                if inline_icon_button(
                    ui,
                    btn_size,
                    Icon::Plus,
                    pal.text_muted,
                    tr(lang, "Zoom In"),
                )
                .clicked()
                {
                    ui_state.preview.zoom_level =
                        (ui_state.preview.zoom_level + CONTEXT_MENU_ZOOM_STEP).min(MAX_ZOOM_LEVEL);
                }

                ui.add_space(4.0);

                // Compact flat scaling-mode dropdown (no bulky resting border).
                ui.scope(|ui| {
                    let visuals = ui.visuals_mut();
                    visuals.widgets.inactive.bg_fill = pal.bg_window;
                    visuals.widgets.inactive.weak_bg_fill = pal.bg_window;
                    visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
                    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, pal.text_muted);
                    visuals.widgets.hovered.bg_fill = pal.button_hover;
                    visuals.widgets.hovered.weak_bg_fill = pal.button_hover;
                    visuals.widgets.hovered.bg_stroke = egui::Stroke::NONE;
                    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, pal.text);
                    visuals.widgets.active.bg_fill = pal.input_bg;
                    visuals.widgets.active.weak_bg_fill = pal.input_bg;
                    visuals.widgets.active.bg_stroke = egui::Stroke::NONE;
                    visuals.widgets.open.bg_fill = pal.input_bg;
                    visuals.widgets.open.weak_bg_fill = pal.input_bg;
                    visuals.widgets.open.bg_stroke = egui::Stroke::NONE;

                    let current_label = match ui_state.preview.scale_mode {
                        PreviewScaleMode::ScaleToWindow => tr(lang, "Scale to Window").to_owned(),
                        PreviewScaleMode::Canvas => {
                            if lang.is_zh() {
                                format!("画布 ({base_w}x{base_h})")
                            } else {
                                format!("Canvas ({base_w}x{base_h})")
                            }
                        }
                        PreviewScaleMode::Output => {
                            if lang.is_zh() {
                                format!("输出 ({out_w}x{out_h})")
                            } else {
                                format!("Output ({out_w}x{out_h})")
                            }
                        }
                    };

                    egui::ComboBox::from_id_salt("robs_mini_preview_scale_combo")
                        .selected_text(
                            egui::RichText::new(current_label)
                                .size(11.0)
                                .color(pal.text_muted),
                        )
                        .width(126.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(
                                    &mut ui_state.preview.scale_mode,
                                    PreviewScaleMode::ScaleToWindow,
                                    tr(lang, "Scale to Window"),
                                )
                                .clicked()
                            {
                                ui_state.preview.zoom_level = 0;
                                ui_state.preview.pan_offset = egui::Vec2::ZERO;
                            }
                            ui.selectable_value(
                                &mut ui_state.preview.scale_mode,
                                PreviewScaleMode::Canvas,
                                if lang.is_zh() {
                                    format!("画布 (1:1) — {base_w}x{base_h}")
                                } else {
                                    format!("Canvas (1:1) — {base_w}x{base_h}")
                                },
                            );
                            ui.selectable_value(
                                &mut ui_state.preview.scale_mode,
                                PreviewScaleMode::Output,
                                if lang.is_zh() {
                                    format!("输出 ({out_w}x{out_h})")
                                } else {
                                    format!("Output ({out_w}x{out_h})")
                                },
                            );
                        });
                });

                ui.add_space(6.0);

                // Quick Alignment Grid & Angle Snap controls right in the preview strip.
                let (show_grid, snap_enabled, grid_divs, angle_deg) = {
                    let eng = runtime.engine.read();
                    let s = &eng.global.ui.snap;
                    (s.show_grid, s.enabled, s.grid_divisions.clamp(2, 32), s.angle_snap_deg)
                };
                let grid_btn_text = if show_grid {
                    format!("Grid {grid_divs}x{grid_divs}")
                } else {
                    "Grid".to_owned()
                };
                let grid_btn = egui::Button::new(
                    egui::RichText::new(grid_btn_text)
                        .size(11.0)
                        .color(if show_grid { pal.text_on_primary } else { pal.text_muted }),
                )
                .fill(if show_grid { pal.primary } else { pal.bg_window })
                .stroke(egui::Stroke::NONE);
                if ui
                    .add(grid_btn)
                    .on_hover_text("Toggle canvas alignment grid & grid snapping")
                    .clicked()
                {
                    let mut eng = runtime.engine.write();
                    let next = !eng.global.ui.snap.show_grid;
                    eng.global.ui.snap.show_grid = next;
                    eng.global.ui.snap.snap_grid = next;
                }

                let snap_label = if !snap_enabled {
                    "Snap: Off".to_owned()
                } else if angle_deg > 0.0 {
                    format!("Snap: {:.0} deg", angle_deg)
                } else {
                    "Snap: On".to_owned()
                };
                let snap_btn = egui::Button::new(
                    egui::RichText::new(snap_label)
                        .size(11.0)
                        .color(if snap_enabled { pal.primary_lighter } else { pal.text_muted }),
                )
                .fill(pal.bg_window)
                .stroke(egui::Stroke::NONE);
                let snap_resp = ui
                    .add(snap_btn)
                    .on_hover_text("Click to toggle snapping (Ctrl disables while dragging, Shift locks angle grid)");
                if snap_resp.clicked() {
                    let mut eng = runtime.engine.write();
                    eng.global.ui.snap.enabled = !eng.global.ui.snap.enabled;
                }
            });
        });
}

/// Renders a compact OBS Yami Source Context Bar button with an optional crisp `14×14`
/// vector [`Icon`] and text label, cleanly supporting disabled states.
fn context_bar_button(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    enabled: bool,
) -> egui::Response {
    let pal = active_palette(ui.ctx());
    let effective_enabled = enabled && ui.is_enabled();
    let base_fg = if effective_enabled {
        pal.text
    } else {
        egui::Color32::from_rgba_unmultiplied(
            pal.text_muted.r(),
            pal.text_muted.g(),
            pal.text_muted.b(),
            145,
        )
    };

    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_id, base_fg);

    let icon_side = 14.0;
    let icon_gap = 5.0;
    let pad_x = 8.0;
    let content_w = if icon.is_some() {
        icon_side + icon_gap + galley.size().x
    } else {
        galley.size().x
    };
    let size = egui::vec2(content_w + pad_x * 2.0, (galley.size().y + 6.0).max(24.0));

    let sense = if effective_enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    if ui.is_rect_visible(rect) {
        let is_pressed = effective_enabled && response.is_pointer_button_down_on();
        let (fill, border) = if !effective_enabled {
            (
                egui::Color32::from_rgba_unmultiplied(
                    pal.input_bg.r(),
                    pal.input_bg.g(),
                    pal.input_bg.b(),
                    110,
                ),
                egui::Color32::from_rgba_unmultiplied(
                    pal.grey5.r(),
                    pal.grey5.g(),
                    pal.grey5.b(),
                    190,
                ),
            )
        } else if is_pressed {
            (pal.primary, pal.primary_lighter)
        } else if response.hovered() || response.has_focus() {
            (pal.button_hover, pal.primary_light)
        } else {
            (pal.input_bg, pal.input_border)
        };
        let fg_color = if is_pressed {
            pal.text_on_primary
        } else {
            base_fg
        };

        let rounding = egui::CornerRadius::same(4);
        ui.painter().rect_filled(rect, rounding, fill);
        ui.painter().rect_stroke(
            rect,
            rounding,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );

        let mut cursor_x = rect.min.x + pad_x;
        let center_y = rect.center().y;

        if let Some(ic) = icon {
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(cursor_x + icon_side * 0.5, center_y),
                egui::vec2(icon_side, icon_side),
            );
            paint_icon(ui.painter(), icon_rect, ic, fg_color);
            cursor_x += icon_side + icon_gap;
        }

        let text_pos = egui::pos2(
            cursor_x.round(),
            (center_y - galley.size().y * 0.5).round(),
        );
        ui.painter().galley(text_pos, galley, fg_color);
    }

    response
}

/// Short-TTL cached capture-target enumeration stored in `egui` temp memory so OS target
/// enumeration (`EnumWindows` / WASAPI / DXGI) never blocks every UI frame.
#[derive(Clone)]
struct CachedTargetList {
    refreshed_at: Instant,
    targets: std::sync::Arc<Vec<CaptureTarget>>,
}

/// Returns a cached list of [`CaptureTarget`]s for `kind`, refreshing from `runtime` when empty
/// or older than [`TARGET_CACHE_TTL`] with O(1) `Arc` sharing on cache hits.
fn cached_capture_targets(
    ctx: &egui::Context,
    runtime: &StudioRuntime,
    kind: CaptureKind,
    force_refresh_if_stale: bool,
) -> std::sync::Arc<Vec<CaptureTarget>> {
    let key = egui::Id::unique(("robs_context_bar_targets_cache", kind));
    let existing = ctx.data(|d| d.get_temp::<CachedTargetList>(key));
    let should_refresh = match &existing {
        None => true,
        Some(entry) => force_refresh_if_stale && entry.refreshed_at.elapsed() >= TARGET_CACHE_TTL,
    };
    if should_refresh {
        let targets = std::sync::Arc::new(runtime.list_capture_targets(kind));
        ctx.data_mut(|d| {
            d.insert_temp(
                key,
                CachedTargetList {
                    refreshed_at: Instant::now(),
                    targets: std::sync::Arc::clone(&targets),
                },
            );
        });
        targets
    } else {
        existing
            .map(|e| e.targets)
            .unwrap_or_else(|| std::sync::Arc::new(Vec::new()))
    }
}

/// Reads a string setting under `primary_key`, falling back to `fallback_key` if empty.
#[must_use]
fn read_setting_with_fallback(
    runtime: &StudioRuntime,
    source_id: SourceId,
    primary_key: &str,
    fallback_key: Option<&str>,
) -> String {
    let eng = runtime.engine.read();
    let Some(src) = eng.get_source(source_id) else {
        return String::new();
    };
    let primary = src.settings.get_str(primary_key);
    if !primary.is_empty() {
        return primary.to_owned();
    }
    if let Some(fb) = fallback_key {
        let fallback = src.settings.get_str(fb);
        if !fallback.is_empty() {
            return fallback.to_owned();
        }
    }
    String::new()
}

/// Renders a compact capture-target or audio-device ComboBox in the Source Context Bar,
/// preserving any saved/offline selection and syncing immediately on change.
#[allow(clippy::too_many_arguments)]
fn render_context_target_combo(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    source_id: SourceId,
    combo_salt: &str,
    label: &str,
    kind: CaptureKind,
    primary_key: &str,
    compat_key: Option<&str>,
    include_default_option: bool,
    empty_label: &str,
    width: f32,
) {
    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    ui.label(egui::RichText::new(tr(lang, label)).color(pal.text_muted));
    let mut current_val =
        read_setting_with_fallback(runtime, source_id, primary_key, compat_key);
    if include_default_option && current_val.is_empty() {
        current_val = "default".to_owned();
    }

    let targets = cached_capture_targets(ui.ctx(), runtime, kind, false);
    let selected_text = if include_default_option && current_val.eq_ignore_ascii_case("default") {
        tr(lang, "Default").to_owned()
    } else if let Some(found) = targets.iter().find(|t| t.id.as_str() == current_val) {
        tr_target_label(lang, &found.display_name)
    } else if !current_val.is_empty() {
        if lang.is_zh() {
            format!("[已保存] {current_val}")
        } else {
            format!("[Saved] {current_val}")
        }
    } else {
        tr(lang, empty_label).to_owned()
    };

    let mut chosen: Option<String> = None;
    egui::ComboBox::from_id_salt((combo_salt, source_id))
        .selected_text(selected_text)
        .width(width)
        .show_ui(ui, |ui| {
            let live_targets = cached_capture_targets(ui.ctx(), runtime, kind, true);
            if include_default_option {
                let is_def = current_val.eq_ignore_ascii_case("default");
                if ui.selectable_label(is_def, tr(lang, "Default")).clicked() && !is_def {
                    chosen = Some("default".to_owned());
                }
            }

            let saved_in_live = live_targets.iter().any(|t| t.id.as_str() == current_val);
            if !current_val.is_empty()
                && !(include_default_option && current_val.eq_ignore_ascii_case("default"))
                && !saved_in_live
            {
                let saved_lbl = if lang.is_zh() {
                    format!("[已保存] {current_val}")
                } else {
                    format!("[Saved] {current_val}")
                };
                let _ = ui.selectable_label(true, saved_lbl);
            }

            for target in live_targets.iter() {
                let is_sel = target.id.as_str() == current_val;
                if ui
                    .selectable_label(is_sel, tr_target_label(lang, &target.display_name))
                    .clicked()
                    && !is_sel
                {
                    chosen = Some(target.id.as_str().to_owned());
                }
            }

            if live_targets.is_empty() && !include_default_option && current_val.is_empty() {
                ui.label(egui::RichText::new(tr(lang, empty_label)).color(pal.text_muted));
            }
        });

    if let Some(new_val) = chosen {
        {
            let mut eng = runtime.engine.write();
            if let Some(src) = eng.get_source_mut(source_id) {
                src.settings.set_str(primary_key, new_val.clone());
                if let Some(compat) = compat_key {
                    src.settings.set_str(compat, new_val);
                }
            }
        }
        runtime.sync_source_settings(source_id);
    }
}

/// Renders the OBS 32.0.2 Yami Source Context Bar directly below the preview canvas.
///
/// - When no source is selected: shows muted `"No source selected"` alongside disabled
///   `[Icon::Gear] Properties` and `[Icon::Filters] Filters` buttons.
/// - When a source is selected: shows its `14×14` vector icon and bold name,
///   `[Icon::Gear] Properties` (disabled for `Group` and `Scene` items),
///   `[Icon::Filters] Filters`, and all 11 OBS 32 per-source inline quick controls
///   (`game_capture`, `window_capture`, `display_capture`, `image_source`, `color_source`,
///   `text_source`, `media_source`, `slideshow`, `audio_input_capture`/`audio_output_capture`,
///   `process_audio_capture`, `browser_source`, and `camera_capture`).
/// - Right-aligns subtle canvas telemetry (`{W}x{H} @ {fps:.2} fps`) when horizontal space
///   permits.
pub fn render_context_bar(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (selected, base_w, base_h, fps, preview_locked) = {
        let eng = runtime.engine.read();
        let sel = eng.active_edit_scene_id().and_then(|sid| {
            let scene = eng.get_scene(sid)?;
            let item = scene.selected_items().into_iter().last()?;
            let source = eng.get_source(item.source_id)?;
            Some((
                source.id,
                source.type_id.clone(),
                source.name.clone(),
                is_group_or_scene_source(item.is_group(), source.kind, &source.type_id),
                source.enabled,
            ))
        });
        (
            sel,
            eng.profile.video.base_width,
            eng.profile.video.base_height,
            eng.profile.video.fps(),
            eng.global.ui.preview_locked,
        )
    };

    let lang = active_language(ui.ctx());
    let pal = active_palette(ui.ctx());
    let frame_resp = egui::Frame::new()
        .fill(pal.bg_window)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height((CONTEXT_BAR_HEIGHT - 8.0).max(20.0));
            ui.horizontal_centered(|ui| {
                if let Some((source_id, type_id, source_name, is_group_or_scene, source_enabled)) =
                    selected
                {
                    // Crisp 14x14 source-type vector icon + bold display name.
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    paint_icon(
                        ui.painter(),
                        icon_rect,
                        if is_group_or_scene && type_id == "group" {
                            Icon::GroupFolder
                        } else {
                            icon_for_source_type(&type_id)
                        },
                        pal.text,
                    );
                    ui.label(egui::RichText::new(&source_name).color(pal.text).strong());
                    ui.separator();

                    if context_bar_button(
                        ui,
                        Some(Icon::Gear),
                        tr(lang, "Properties"),
                        !is_group_or_scene,
                    )
                    .clicked()
                    {
                        ui_state.properties_source = Some(source_id);
                    }
                    if context_bar_button(ui, Some(Icon::Filters), tr(lang, "Filters"), true)
                        .clicked()
                    {
                        ui_state.filters_source = Some(source_id);
                    }

                    // All 11 OBS 32 per-source inline quick controls.
                    match type_id.as_str() {
                        // 1. Game Capture: Mode dropdown + conditional Window dropdown.
                        "game_capture" => {
                            ui.separator();
                            ui.label(egui::RichText::new(tr(lang, "Mode:")).color(pal.text_muted));
                            let cur_mode = {
                                let eng = runtime.engine.read();
                                let m = eng
                                    .get_source(source_id)
                                    .map(|s| s.settings.get_string("capture_mode"))
                                    .unwrap_or_default();
                                if m.is_empty() {
                                    "any_fullscreen".to_owned()
                                } else {
                                    m
                                }
                            };
                            let modes = [
                                ("any_fullscreen", "Capture any fullscreen application"),
                                ("window", "Capture specific window"),
                                ("hotkey", "Capture foreground window with hotkey"),
                            ];
                            let cur_mode_label = modes
                                .iter()
                                .find(|(val, _)| *val == cur_mode)
                                .map_or("Capture any fullscreen application", |(_, lbl)| *lbl);
                            let mut next_mode: Option<&'static str> = None;
                            egui::ComboBox::from_id_salt(("ctx_game_mode", source_id))
                                .selected_text(tr(lang, cur_mode_label))
                                .width(175.0)
                                .show_ui(ui, |ui| {
                                    for (val, lbl) in modes {
                                        if ui
                                            .selectable_label(cur_mode == val, tr(lang, lbl))
                                            .clicked()
                                            && cur_mode != val
                                        {
                                            next_mode = Some(val);
                                        }
                                    }
                                });
                            if let Some(m) = next_mode {
                                {
                                    let mut eng = runtime.engine.write();
                                    if let Some(src) = eng.get_source_mut(source_id) {
                                        src.settings.set_str("capture_mode", m);
                                    }
                                }
                                runtime.sync_source_settings(source_id);
                            }

                            let effective_mode = next_mode.unwrap_or(cur_mode.as_str());
                            if effective_mode == "window" {
                                render_context_target_combo(
                                    ui,
                                    runtime,
                                    source_id,
                                    "ctx_game_window",
                                    "Window:",
                                    CaptureKind::Window,
                                    "window",
                                    Some("target_id"),
                                    false,
                                    "(No capturable windows)",
                                    160.0,
                                );
                            }
                        }
                        // 2. Window Capture: Window dropdown ("window" with "target_id" fallback).
                        "window_capture"
                        | "xcomposite_input"
                        | "pipewire-window-capture-source" => {
                            ui.separator();
                            render_context_target_combo(
                                ui,
                                runtime,
                                source_id,
                                "ctx_win_target",
                                "Window:",
                                CaptureKind::Window,
                                "window",
                                Some("target_id"),
                                false,
                                "(No capturable windows)",
                                180.0,
                            );
                        }
                        // 3. Display Capture: Display dropdown ("monitor_id" with "target_id" fallback).
                        "display_capture"
                        | "monitor_capture"
                        | "xshm_input"
                        | "screen_capture"
                        | "pipewire-desktop-capture-source" => {
                            ui.separator();
                            render_context_target_combo(
                                ui,
                                runtime,
                                source_id,
                                "ctx_disp_target",
                                "Display:",
                                CaptureKind::Display,
                                "monitor_id",
                                Some("target_id"),
                                false,
                                "Primary Display",
                                180.0,
                            );
                        }
                        // 4. Image Source: compact 160px read-only path box + Browse button.
                        "image_source" => {
                            ui.separator();
                            ui.label(
                                egui::RichText::new(tr(lang, "Image File:")).color(pal.text_muted),
                            );
                            let mut file_path = {
                                let eng = runtime.engine.read();
                                eng.get_source(source_id)
                                    .map(|s| s.settings.get_string("file"))
                                    .unwrap_or_default()
                            };
                            let full_tip = file_path.clone();
                            let edit_resp = ui.add(
                                egui::TextEdit::singleline(&mut file_path)
                                    .desired_width(160.0)
                                    .interactive(false)
                                    .hint_text(tr(lang, "No image selected")),
                            );
                            if !full_tip.is_empty() {
                                edit_resp.on_hover_text(full_tip);
                            }
                            if context_bar_button(ui, None, tr(lang, "Browse"), true).clicked() {
                                if let Some(picked) = rfd::FileDialog::new()
                                    .set_title(tr(lang, "Select Image File"))
                                    .add_filter(
                                        tr(lang, "Image Files"),
                                        &["png", "jpg", "jpeg", "bmp", "tga", "gif", "webp"],
                                    )
                                    .pick_file()
                                {
                                    let path_str = picked.display().to_string();
                                    {
                                        let mut eng = runtime.engine.write();
                                        if let Some(src) = eng.get_source_mut(source_id) {
                                            src.settings.set_str("file", path_str.clone());
                                        }
                                    }
                                    runtime.sync_source_settings(source_id);
                                    ui_state.set_status(if lang.is_zh() {
                                        format!("已更新图像：{path_str}")
                                    } else {
                                        format!("Updated image: {path_str}")
                                    });
                                }
                            }
                        }
                        // 5. Color Source: compact #RRGGBB swatch + live sRGBA color picker.
                        "color_source" | "color_source_v3" => {
                            ui.separator();
                            let packed = {
                                let eng = runtime.engine.read();
                                eng.get_source(source_id)
                                    .map(|s| {
                                        if s.settings.contains_key("color") {
                                            s.settings.get_color("color")
                                        } else {
                                            0xFFD1_D1D1
                                        }
                                    })
                                    .unwrap_or(0xFFD1_D1D1)
                            };
                            let mut color32 = unpack_abgr_to_color32(packed);
                            let hex_label = format!(
                                "#{:02X}{:02X}{:02X}",
                                color32.r(),
                                color32.g(),
                                color32.b()
                            );
                            ui.label(
                                egui::RichText::new(hex_label)
                                    .monospace()
                                    .color(pal.text_muted)
                                    .size(11.5),
                            );
                            if ui.color_edit_button_srgba(&mut color32).changed() {
                                let new_packed = pack_color32_to_abgr(color32);
                                {
                                    let mut eng = runtime.engine.write();
                                    if let Some(src) = eng.get_source_mut(source_id) {
                                        src.settings.set_color("color", new_packed);
                                    }
                                }
                                runtime.sync_source_settings(source_id);
                            }
                        }
                        // 6. Text Source: Select Color swatch + single-line Text input
                        //    (hidden when read_from_file == true or multiline).
                        "text_source"
                        | "text_gdiplus"
                        | "text_gdiplus_v2"
                        | "text_gdiplus_v3"
                        | "text_ft2_source"
                        | "text_ft2_source_v2"
                        | "text_pango_source" => {
                            ui.separator();
                            let (packed_color, read_from_file, mut text) = {
                                let eng = runtime.engine.read();
                                eng.get_source(source_id)
                                    .map(|s| {
                                        let col = if s.settings.contains_key("color") {
                                            s.settings.get_color("color")
                                        } else {
                                            0xFFFF_FFFF
                                        };
                                        (
                                            col,
                                            s.settings.get_bool("read_from_file"),
                                            s.settings.get_string("text"),
                                        )
                                    })
                                    .unwrap_or((0xFFFF_FFFF, false, String::new()))
                            };
                            let color_order = color_byte_order_for_source(&type_id);
                            let rgba = unpack_color(packed_color, color_order);
                            let mut color32 = egui::Color32::from_rgba_unmultiplied(
                                rgba[0], rgba[1], rgba[2], rgba[3],
                            );
                            ui.label(
                                egui::RichText::new(tr(lang, "Select Color")).color(pal.text_muted),
                            );
                            if ui.color_edit_button_srgba(&mut color32).changed() {
                                let new_packed =
                                    pack_color(color32.to_srgba_unmultiplied(), color_order);
                                {
                                    let mut eng = runtime.engine.write();
                                    if let Some(src) = eng.get_source_mut(source_id) {
                                        src.settings.set_color("color", new_packed);
                                    }
                                }
                                runtime.sync_source_settings(source_id);
                            }

                            if should_show_inline_text_input(read_from_file, &text) {
                                ui.separator();
                                ui.label(
                                    egui::RichText::new(tr(lang, "Text:")).color(pal.text_muted),
                                );
                                let edit = egui::TextEdit::singleline(&mut text)
                                    .desired_width(170.0)
                                    .hint_text(tr(lang, "Enter text..."));
                                if ui.add(edit).changed() {
                                    {
                                        let mut eng = runtime.engine.write();
                                        if let Some(src) = eng.get_source_mut(source_id) {
                                            src.settings.set_str("text", text);
                                        }
                                    }
                                    runtime.sync_source_settings(source_id);
                                }
                            }
                        }
                        // 7. Media Source: Play/Pause + Restart + Stop + Scrub Slider + MM:SS / MM:SS.
                        "media_source" | "ffmpeg_source" | "vlc_source" => {
                            ui.separator();
                            let status = runtime.media_status(source_id);
                            let cursor_ms = status.cursor_ms.into_ms_u64();
                            let duration_ms = status.duration_ms.into_ms_u64();

                            let (toggle_icon, toggle_label) = if status.is_playing {
                                (Icon::Pause, tr(lang, "Pause"))
                            } else {
                                (Icon::MediaSource, tr(lang, "Play"))
                            };
                            if context_bar_button(ui, Some(toggle_icon), toggle_label, true)
                                .clicked()
                            {
                                if status.is_playing {
                                    runtime.media_pause(source_id);
                                    ui_state.set_status(if lang.is_zh() {
                                        format!("已暂停“{source_name}”")
                                    } else {
                                        format!("Paused '{source_name}'")
                                    });
                                } else {
                                    runtime.media_play(source_id);
                                    ui_state.set_status(if lang.is_zh() {
                                        format!("正在播放“{source_name}”")
                                    } else {
                                        format!("Playing '{source_name}'")
                                    });
                                }
                            }
                            if context_bar_button(ui, Some(Icon::Replay), tr(lang, "Restart"), true)
                                .clicked()
                            {
                                runtime.media_restart(source_id);
                                ui_state.set_status(if lang.is_zh() {
                                    format!("已重新播放“{source_name}”")
                                } else {
                                    format!("Restarted '{source_name}'")
                                });
                            }
                            if context_bar_button(ui, None, tr(lang, "Stop"), true).clicked() {
                                runtime.media_stop(source_id);
                                ui_state.set_status(if lang.is_zh() {
                                    format!("已停止“{source_name}”")
                                } else {
                                    format!("Stopped '{source_name}'")
                                });
                            }

                            let max_ms = duration_ms.max(1);
                            let mut seek_ms = cursor_ms.min(max_ms);
                            ui.scope(|ui| {
                                ui.spacing_mut().slider_width = 120.0;
                                let slider = egui::Slider::new(&mut seek_ms, 0..=max_ms)
                                    .show_value(false)
                                    .trailing_fill(true);
                                let resp = ui.add_enabled(duration_ms > 0, slider);
                                if resp.dragged() || resp.changed() {
                                    runtime.media_seek_ms(source_id, seek_ms);
                                }
                            });

                            ui.label(
                                egui::RichText::new(format!(
                                    "{} / {}",
                                    format_media_time_ms(cursor_ms),
                                    format_media_time_ms(duration_ms),
                                ))
                                .monospace()
                                .color(pal.text_muted)
                                .size(11.5),
                            );
                        }
                        // 8. Slideshow: Play/Pause, Prev, Stop, Next + slide / total readout.
                        "slideshow" | "slideshow_v2" => {
                            ui.separator();
                            let status = runtime.media_status(source_id);
                            let (toggle_icon, toggle_label) = if status.is_playing {
                                (Icon::Pause, tr(lang, "Pause"))
                            } else {
                                (Icon::MediaSource, tr(lang, "Play"))
                            };
                            if context_bar_button(ui, Some(toggle_icon), toggle_label, true)
                                .clicked()
                            {
                                if status.is_playing {
                                    runtime.media_pause(source_id);
                                } else {
                                    runtime.media_play(source_id);
                                }
                            }
                            if context_bar_button(ui, None, tr(lang, "Prev"), true).clicked() {
                                runtime.media_previous(source_id);
                            }
                            if context_bar_button(ui, None, tr(lang, "Stop"), true).clicked() {
                                runtime.media_stop(source_id);
                            }
                            if context_bar_button(ui, None, lang.pick("Next", "下一张"), true)
                                .clicked()
                            {
                                runtime.media_next(source_id);
                            }
                            let slide_readout = match status.slide_status {
                                Some((idx, total)) if total > 0 => {
                                    format!("{} / {}", (idx + 1).min(total), total)
                                }
                                _ => "0 / 0".to_owned(),
                            };
                            ui.label(
                                egui::RichText::new(slide_readout)
                                    .monospace()
                                    .color(pal.text_muted)
                                    .size(11.5),
                            );
                        }
                        // 9. Audio Input / Output Capture: Device dropdown + "Default".
                        "audio_input_capture"
                        | "wasapi_input_capture"
                        | "pulse_input_capture"
                        | "coreaudio_input_capture"
                        | "alsa_input_capture" => {
                            ui.separator();
                            render_context_target_combo(
                                ui,
                                runtime,
                                source_id,
                                "ctx_audio_in_dev",
                                "Device:",
                                CaptureKind::AudioInput,
                                "device_id",
                                None,
                                true,
                                "Default",
                                180.0,
                            );
                        }
                        "audio_output_capture"
                        | "wasapi_output_capture"
                        | "pulse_output_capture"
                        | "coreaudio_output_capture" => {
                            ui.separator();
                            render_context_target_combo(
                                ui,
                                runtime,
                                source_id,
                                "ctx_audio_out_dev",
                                "Device:",
                                CaptureKind::AudioOutput,
                                "device_id",
                                None,
                                true,
                                "Default",
                                180.0,
                            );
                        }
                        // 10. Process / Application Audio Capture: Window dropdown.
                        "process_audio_capture" | "wasapi_process_output_capture" => {
                            ui.separator();
                            render_context_target_combo(
                                ui,
                                runtime,
                                source_id,
                                "ctx_proc_audio_win",
                                "Window:",
                                CaptureKind::Window,
                                "window",
                                Some("target_id"),
                                false,
                                "(No active windows)",
                                180.0,
                            );
                        }
                        // 11. Browser Source: Refresh button + URL quick preview.
                        "browser_source" => {
                            ui.separator();
                            if context_bar_button(ui, Some(Icon::Replay), tr(lang, "Refresh"), true)
                                .clicked()
                            {
                                runtime.sync_source_settings(source_id);
                                ui_state.set_status(if lang.is_zh() {
                                    format!("已刷新“{source_name}”")
                                } else {
                                    format!("Refreshed '{source_name}'")
                                });
                            }
                            let url_preview = {
                                let eng = runtime.engine.read();
                                eng.get_source(source_id)
                                    .map(|s| {
                                        if s.settings.get_bool("is_local_file") {
                                            s.settings.get_string("local_file")
                                        } else {
                                            s.settings.get_string("url")
                                        }
                                    })
                                    .unwrap_or_default()
                            };
                            if !url_preview.is_empty() {
                                let mut display_url = url_preview.clone();
                                ui.label(egui::RichText::new("URL:").color(pal.text_muted));
                                ui.add(
                                    egui::TextEdit::singleline(&mut display_url)
                                        .desired_width(180.0)
                                        .interactive(false),
                                )
                                .on_hover_text(url_preview);
                            }
                        }
                        // 12. Camera / Video Capture Device: Activate / Deactivate toggle.
                        "camera_capture"
                        | "dshow_input"
                        | "v4l2_input"
                        | "av_capture_input"
                        | "av_capture_input_v2"
                        | "video_capture" => {
                            ui.separator();
                            let toggle_label = if source_enabled {
                                tr(lang, "Deactivate")
                            } else {
                                tr(lang, "Activate")
                            };
                            if context_bar_button(ui, Some(Icon::Camera), toggle_label, true)
                                .clicked()
                            {
                                let next_enabled = !source_enabled;
                                {
                                    let mut eng = runtime.engine.write();
                                    if let Some(rec) = eng.get_source_mut(source_id) {
                                        rec.enabled = next_enabled;
                                    }
                                }
                                runtime.sync_source_settings(source_id);
                                ui_state.set_status(if next_enabled {
                                    if lang.is_zh() {
                                        format!("已激活“{source_name}”")
                                    } else {
                                        format!("Activated '{source_name}'")
                                    }
                                } else if lang.is_zh() {
                                    format!("已停用“{source_name}”")
                                } else {
                                    format!("Deactivated '{source_name}'")
                                });
                            }
                        }
                        _ => {}
                    }
                } else {
                    ui.label(
                        egui::RichText::new(tr(lang, "No source selected")).color(pal.text_muted),
                    );
                    ui.separator();
                    let _ =
                        context_bar_button(ui, Some(Icon::Gear), tr(lang, "Properties"), false);
                    let _ =
                        context_bar_button(ui, Some(Icon::Filters), tr(lang, "Filters"), false);
                }

                // Subtle right-aligned canvas info (omitted when narrow to avoid clutter).
                if ui.available_width() >= 150.0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let zoom_suffix = if ui_state.preview.zoom_level != 0 {
                            format!(
                                "  ·  {:.0}%",
                                zoom_factor(ui_state.preview.zoom_level) * 100.0
                            )
                        } else {
                            String::new()
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{base_w}x{base_h} @ {fps:.2} fps{zoom_suffix}"
                            ))
                            .color(pal.text_muted)
                            .size(11.0),
                        );

                        if preview_locked && ui.available_width() >= 72.0 {
                            ui.label(
                                egui::RichText::new(tr(lang, "LOCKED"))
                                    .color(pal.red)
                                    .strong()
                                    .size(11.0),
                            );
                            let (lock_rect, _) = ui.allocate_exact_size(
                                egui::vec2(12.0, 12.0),
                                egui::Sense::hover(),
                            );
                            paint_icon(ui.painter(), lock_rect, Icon::LockClosed, pal.red);
                        }
                    });
                }
            });
        });

    // Crisp 1px themed top & bottom horizontal dividers framing the Source Context Bar.
    let rect = frame_resp.response.rect;
    let divider = egui::Stroke::new(1.0, pal.grey5);
    let painter = ui.painter();
    painter.line_segment(
        [
            egui::pos2(rect.min.x, rect.min.y + 0.5),
            egui::pos2(rect.max.x, rect.min.y + 0.5),
        ],
        divider,
    );
    painter.line_segment(
        [
            egui::pos2(rect.min.x, rect.max.y - 0.5),
            egui::pos2(rect.max.x, rect.max.y - 0.5),
        ],
        divider,
    );
}

// -----------------------------------------------------------------------------
// Canvas Drawing Helpers
// -----------------------------------------------------------------------------

/// Draws the pure `#000000` canvas surface with either the live GPU compositor texture or a
/// lightweight software item fallback inside `vp.canvas_rect`, framed by a subtle 1px
/// `#2E3240` border.
fn draw_canvas_surface(
    painter: &egui::Painter,
    engine: &StudioEngine,
    scene_id: Option<SceneId>,
    vp: &CanvasViewport,
    tex_id: Option<egui::TextureId>,
) {
    painter.rect_filled(vp.canvas_rect, egui::CornerRadius::ZERO, CANVAS_BLACK);

    if let Some(id) = tex_id {
        painter.image(
            id,
            vp.canvas_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else if let Some(sid) = scene_id {
        // Draw lightweight item preview rectangles when GPU rendering is unavailable.
        if let Some(scene) = engine.get_scene(sid) {
            for item in &scene.items {
                if !item.visible {
                    continue;
                }
                let src_has_pixels = engine
                    .get_source(item.source_id)
                    .is_some_and(|s| s.width > 0 && s.height > 0 || s.type_id == "color_source");
                if !src_has_pixels {
                    continue;
                }
                let src_sz = resolve_item_source_size(engine, item, vp.canvas_size);
                let comp = item.transform.compute(src_sz);
                let pts: Vec<egui::Pos2> = comp
                    .corners
                    .iter()
                    .map(|&c| vp.canvas_to_screen(c))
                    .collect();
                let fill = engine
                    .get_source(item.source_id)
                    .filter(|s| s.type_id == "color_source" && s.settings.contains_key("color"))
                    .map(|s| unpack_abgr_to_color32(s.settings.get_color("color")))
                    .unwrap_or(egui::Color32::from_rgba_unmultiplied(64, 72, 92, 180));
                painter.add(egui::Shape::convex_polygon(
                    pts,
                    fill,
                    egui::Stroke::new(1.0, CANVAS_BORDER_COLOR),
                ));
            }
        }
    }

    painter.rect_stroke(
        vp.canvas_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, CANVAS_BORDER_COLOR),
        egui::StrokeKind::Outside,
    );
}

/// Draws broadcast safe-area guides (Action Safe 3.5%, Graphics Safe 5.0%, 4:3 Safe
/// 16.25% H / 5.0% V, and center + edge tick marks) in OBS `0xFFD0D0D0`.
fn draw_safe_areas(painter: &egui::Painter, vp: &CanvasViewport) {
    let stroke = egui::Stroke::new(1.0, SAFE_AREA_COLOR);
    let r = vp.canvas_rect;
    let w = r.width();
    let h = r.height();

    let inset_rect = |hx: f32, hy: f32| -> egui::Rect {
        egui::Rect::from_min_max(
            egui::pos2(r.min.x + w * hx, r.min.y + h * hy),
            egui::pos2(r.max.x - w * hx, r.max.y - h * hy),
        )
    };

    // Action Safe (3.5% margin).
    painter.rect_stroke(
        inset_rect(0.035, 0.035),
        egui::CornerRadius::ZERO,
        stroke,
        egui::StrokeKind::Inside,
    );

    // Graphics / Title Safe (5.0% margin).
    let graphics_rect = inset_rect(0.05, 0.05);
    painter.rect_stroke(
        graphics_rect,
        egui::CornerRadius::ZERO,
        stroke,
        egui::StrokeKind::Inside,
    );

    // 4:3 Safe Area (16.25% horizontal, 5.0% vertical).
    painter.rect_stroke(
        inset_rect(0.1625, 0.05),
        egui::CornerRadius::ZERO,
        stroke,
        egui::StrokeKind::Inside,
    );

    // Center crosshair ticks.
    let c = r.center();
    let cross = (w.min(h) * 0.025).clamp(6.0, 18.0);
    painter.line_segment(
        [egui::pos2(c.x - cross, c.y), egui::pos2(c.x + cross, c.y)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(c.x, c.y - cross), egui::pos2(c.x, c.y + cross)],
        stroke,
    );

    // Midpoint ticks along the outer action/graphics safe margins.
    let tick = (w.min(h) * 0.02).clamp(4.0, 14.0);
    painter.line_segment(
        [egui::pos2(c.x, r.min.y), egui::pos2(c.x, r.min.y + tick)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(c.x, r.max.y - tick), egui::pos2(c.x, r.max.y)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(r.min.x, c.y), egui::pos2(r.min.x + tick, c.y)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(r.max.x - tick, c.y), egui::pos2(r.max.x, c.y)],
        stroke,
    );
}

/// Draws hover outline, selection boxes, green dashed crop edges, 8 square resize handles,
/// rotation stem + circle handle, and optional spacing helpers, honoring
/// [`AccessibilityConfig`] color overrides when enabled.
#[allow(clippy::too_many_arguments)]
fn draw_item_overlays(
    painter: &egui::Painter,
    engine: &StudioEngine,
    preview: &PreviewState,
    scene_id: SceneId,
    vp: &CanvasViewport,
    canvas_size: Vec2,
    colors: PreviewOverlayColors,
    palette: &ThemePalette,
) {
    let Some(scene) = engine.get_scene(scene_id) else {
        return;
    };
    let preview_locked = engine.global.ui.preview_locked;

    // 1. Hover outline on non-selected hovered item.
    if let Some(hovered_id) = preview.hovered_item {
        if let Some(item) = scene.get_item(hovered_id) {
            if item.visible && !item.selected && item_has_video(engine, item) {
                let src_sz = resolve_item_source_size(engine, item, canvas_size);
                let comp = item.transform.compute(src_sz);
                let sc: [egui::Pos2; 4] = [
                    vp.canvas_to_screen(comp.corners[0]),
                    vp.canvas_to_screen(comp.corners[1]),
                    vp.canvas_to_screen(comp.corners[2]),
                    vp.canvas_to_screen(comp.corners[3]),
                ];
                let hover_stroke = egui::Stroke::new(1.5, colors.hover);
                for i in 0..4 {
                    painter.line_segment([sc[i], sc[(i + 1) % 4]], hover_stroke);
                }
            }
        }
    }

    // 2. Selected items: crisp 2px bounding box, dashed crop edges,
    //    8 solid square resize handles, and rotation stem + circle handle.
    let mut single_selected_aabb: Option<Aabb> = None;
    let mut selected_visible_count = 0usize;

    let rotate_stem_canvas = ROTATE_STEM_SCREEN_PX / vp.scale.max(1e-4);
    let sel_stroke = egui::Stroke::new(2.0, colors.select);
    let crop_stroke = egui::Stroke::new(2.0, colors.crop);

    for item in &scene.items {
        if !item.selected || !item.visible || !item_has_video(engine, item) {
            continue;
        }
        selected_visible_count += 1;

        let src_sz = resolve_item_source_size(engine, item, canvas_size);
        let comp = item.transform.compute(src_sz);
        single_selected_aabb = Some(comp.aabb);

        let sc: [egui::Pos2; 4] = [
            vp.canvas_to_screen(comp.corners[0]),
            vp.canvas_to_screen(comp.corners[1]),
            vp.canvas_to_screen(comp.corners[2]),
            vp.canvas_to_screen(comp.corners[3]),
        ];

        // Edge order matches ComputedTransform::corners: [TL, TR, BR, BL].
        let edge_cropped = [
            comp.effective_crop.top > 0,
            comp.effective_crop.right > 0,
            comp.effective_crop.bottom > 0,
            comp.effective_crop.left > 0,
        ];
        for i in 0..4 {
            let p0 = sc[i];
            let p1 = sc[(i + 1) % 4];
            if edge_cropped[i] {
                draw_dashed_line(painter, p0, p1, 6.0, 4.0, crop_stroke);
            } else {
                painter.line_segment([p0, p1], sel_stroke);
            }
        }

        if !item.locked && !preview_locked {
            let handles = comp.handle_positions(rotate_stem_canvas);
            let tc_screen = vp.canvas_to_screen(handles[1].1);
            let rot_screen = vp.canvas_to_screen(handles[8].1);

            // Perpendicular stem from TopCenter to Rotation handle.
            painter.line_segment([tc_screen, rot_screen], egui::Stroke::new(1.5, colors.select));

            // 8 solid square resize handles (7x7px fill, matching OBS 32.0.2).
            let handle_size = egui::vec2(HANDLE_SIZE_SCREEN_PX, HANDLE_SIZE_SCREEN_PX);
            for &(kind, canvas_pos) in &handles[..8] {
                debug_assert_ne!(kind, HandleKind::Rotate);
                let sp = vp.canvas_to_screen(canvas_pos);
                let hrect = egui::Rect::from_center_size(sp, handle_size);
                painter.rect_filled(hrect, egui::CornerRadius::ZERO, colors.select);
            }

            // Solid circular rotation handle.
            painter.circle_filled(rot_screen, ROTATE_HANDLE_RADIUS_PX, colors.select);
        }
    }

    // 3. Pixel spacing helpers when enabled and exactly 1 visible item is selected.
    if engine.global.ui.show_spacing_helpers && selected_visible_count == 1 {
        if let Some(aabb) = single_selected_aabb {
            draw_spacing_helpers(painter, aabb, canvas_size, vp, colors.select, palette);
        }
    }
}

/// Draws edge-to-canvas distance lines with `"{N} px"` badges for a single selected item.
fn draw_spacing_helpers(
    painter: &egui::Painter,
    aabb: Aabb,
    canvas_size: Vec2,
    vp: &CanvasViewport,
    accent_color: egui::Color32,
    palette: &ThemePalette,
) {
    let line_stroke = egui::Stroke::new(1.0, accent_color);
    let mid_x = aabb.center().x.clamp(0.0, canvas_size.x);
    let mid_y = aabb.center().y.clamp(0.0, canvas_size.y);

    let segments = [
        // Left margin.
        (
            aabb.min.x,
            Vec2::new(0.0, mid_y),
            Vec2::new(aabb.min.x, mid_y),
        ),
        // Right margin.
        (
            canvas_size.x - aabb.max.x,
            Vec2::new(aabb.max.x, mid_y),
            Vec2::new(canvas_size.x, mid_y),
        ),
        // Top margin.
        (
            aabb.min.y,
            Vec2::new(mid_x, 0.0),
            Vec2::new(mid_x, aabb.min.y),
        ),
        // Bottom margin.
        (
            canvas_size.y - aabb.max.y,
            Vec2::new(mid_x, aabb.max.y),
            Vec2::new(mid_x, canvas_size.y),
        ),
    ];

    for (dist_px, c0, c1) in segments {
        if dist_px <= 1.0 {
            continue;
        }
        let p0 = vp.canvas_to_screen(c0);
        let p1 = vp.canvas_to_screen(c1);
        painter.line_segment([p0, p1], line_stroke);

        let mid = egui::pos2((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
        let label = format!("{} px", dist_px.round() as i32);
        let font = egui::FontId::proportional(10.5);
        let galley = painter.layout_no_wrap(label, font, palette.text);
        let bg_rect = egui::Rect::from_center_size(
            mid,
            galley.size() + egui::vec2(8.0, 4.0),
        );
        painter.rect_filled(bg_rect, egui::CornerRadius::same(3), palette.input_bg);
        painter.rect_stroke(
            bg_rect,
            egui::CornerRadius::same(3),
            line_stroke,
            egui::StrokeKind::Inside,
        );
        painter.galley(
            egui::pos2(
                (bg_rect.center().x - galley.size().x * 0.5).round(),
                (bg_rect.center().y - galley.size().y * 0.5).round(),
            ),
            galley,
            palette.text,
        );
    }
}

/// Draws the configurable alignment grid over the preview canvas with subtle division lines
/// and a slightly brighter horizontal + vertical center crosshair.
fn draw_canvas_grid(
    painter: &egui::Painter,
    vp: &CanvasViewport,
    divisions: u32,
    palette: &ThemePalette,
) {
    let divs = divisions.clamp(2, 32);
    let r = vp.canvas_rect;
    let minor_color = egui::Color32::from_rgba_unmultiplied(
        palette.text.r(),
        palette.text.g(),
        palette.text.b(),
        42,
    );
    let center_color = egui::Color32::from_rgba_unmultiplied(
        SNAP_CYAN.r(),
        SNAP_CYAN.g(),
        SNAP_CYAN.b(),
        90,
    );
    let minor_stroke = egui::Stroke::new(1.0, minor_color);
    let center_stroke = egui::Stroke::new(1.0, center_color);

    for i in 1..divs {
        let t = i as f32 / divs as f32;
        let is_center = divs % 2 == 0 && i == divs / 2;
        let stroke = if is_center { center_stroke } else { minor_stroke };

        let sx = (r.min.x + r.width() * t).round() + 0.5;
        painter.line_segment([egui::pos2(sx, r.min.y), egui::pos2(sx, r.max.y)], stroke);

        let sy = (r.min.y + r.height() * t).round() + 0.5;
        painter.line_segment([egui::pos2(r.min.x, sy), egui::pos2(r.max.x, sy)], stroke);
    }

    // Always draw crisp center crosshair even for odd division counts (e.g. 3x3 rule of thirds).
    if divs % 2 == 1 {
        let cx = r.center().x.round() + 0.5;
        let cy = r.center().y.round() + 0.5;
        draw_dashed_line(
            painter,
            egui::pos2(cx, r.min.y),
            egui::pos2(cx, r.max.y),
            5.0,
            5.0,
            center_stroke,
        );
        draw_dashed_line(
            painter,
            egui::pos2(r.min.x, cy),
            egui::pos2(r.max.x, cy),
            5.0,
            5.0,
            center_stroke,
        );
    }
}

/// Draws a crisp radial angle-grid protractor and live degree pill badge while rotating a source.
#[allow(clippy::too_many_arguments)]
fn draw_rotation_angle_grid(
    painter: &egui::Painter,
    center_canvas: Vec2,
    angle_deg: f32,
    snapped: bool,
    step_deg: f32,
    vp: &CanvasViewport,
    accent_color: egui::Color32,
    palette: &ThemePalette,
) {
    let center = vp.canvas_to_screen(center_canvas);
    let radius = (vp.canvas_rect.width().min(vp.canvas_rect.height()) * 0.14).clamp(48.0, 110.0);
    let ring_color = egui::Color32::from_rgba_unmultiplied(
        palette.text.r(),
        palette.text.g(),
        palette.text.b(),
        72,
    );
    painter.circle_stroke(center, radius, egui::Stroke::new(1.0, ring_color));

    let tick_step = if step_deg.is_finite() && step_deg > 0.0 {
        step_deg.clamp(5.0, 90.0)
    } else {
        15.0
    };
    let mut deg = 0.0_f32;
    while deg < 360.0 - 0.1 {
        let is_cardinal = (deg % 90.0).abs() < 0.1;
        let is_diag = !is_cardinal && (deg % 45.0).abs() < 0.1;
        let rad = (deg - 90.0).to_radians();
        let dir = egui::vec2(rad.cos(), rad.sin());
        let inner = if is_cardinal {
            radius - 10.0
        } else if is_diag {
            radius - 7.0
        } else {
            radius - 4.0
        };
        let tick_color = if is_cardinal {
            egui::Color32::from_rgba_unmultiplied(SNAP_CYAN.r(), SNAP_CYAN.g(), SNAP_CYAN.b(), 150)
        } else {
            ring_color
        };
        painter.line_segment(
            [center + dir * inner, center + dir * (radius + 2.0)],
            egui::Stroke::new(if is_cardinal { 1.5 } else { 1.0 }, tick_color),
        );
        deg += tick_step;
    }

    // Active rotation angle ray (0 deg points straight up to match the OBS rotation handle).
    let active_rad = (angle_deg - 90.0).to_radians();
    let active_dir = egui::vec2(active_rad.cos(), active_rad.sin());
    let ray_color = if snapped { SNAP_CYAN } else { accent_color };
    painter.line_segment(
        [center, center + active_dir * (radius + 10.0)],
        egui::Stroke::new(2.0, ray_color),
    );
    painter.circle_filled(center, 3.0, ray_color);

    // Floating crisp degree readout pill above the protractor ring.
    let badge_text = if (angle_deg - angle_deg.round()).abs() < 0.05 {
        format!("{:.0} deg", angle_deg.round())
    } else {
        format!("{angle_deg:.1} deg")
    };
    let galley = painter.layout_no_wrap(
        badge_text,
        egui::FontId::proportional(11.0),
        if snapped { SNAP_CYAN } else { palette.text },
    );
    let pill_center = egui::pos2(center.x, (center.y - radius - 18.0).max(vp.canvas_rect.min.y + 14.0));
    let pill_rect = egui::Rect::from_center_size(pill_center, galley.size() + egui::vec2(10.0, 5.0));
    painter.rect_filled(pill_rect, egui::CornerRadius::same(4), palette.bg_window);
    painter.rect_stroke(
        pill_rect,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0, ray_color),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(
            (pill_rect.center().x - galley.size().x * 0.5).round(),
            (pill_rect.center().y - galley.size().y * 0.5).round(),
        ),
        galley,
        if snapped { SNAP_CYAN } else { palette.text },
    );
}

/// Draws active cyan snap guides across the canvas.
fn draw_snap_guides(painter: &egui::Painter, guides: &[SnapGuide], vp: &CanvasViewport) {
    let stroke = egui::Stroke::new(1.5, SNAP_CYAN);
    for &guide in guides {
        match guide {
            SnapGuide::Vertical(cx) => {
                let sx = vp.canvas_to_screen(Vec2::new(cx, 0.0)).x;
                painter.line_segment(
                    [
                        egui::pos2(sx, vp.canvas_rect.min.y),
                        egui::pos2(sx, vp.canvas_rect.max.y),
                    ],
                    stroke,
                );
            }
            SnapGuide::Horizontal(cy) => {
                let sy = vp.canvas_to_screen(Vec2::new(0.0, cy)).y;
                painter.line_segment(
                    [
                        egui::pos2(vp.canvas_rect.min.x, sy),
                        egui::pos2(vp.canvas_rect.max.x, sy),
                    ],
                    stroke,
                );
            }
        }
    }
}

/// Draws a dashed line segment between `start` and `end`.
fn draw_dashed_line(
    painter: &egui::Painter,
    start: egui::Pos2,
    end: egui::Pos2,
    dash_len: f32,
    gap_len: f32,
    stroke: egui::Stroke,
) {
    let delta = end - start;
    let total_len = delta.length();
    if total_len <= 1e-3 || dash_len <= 0.0 {
        return;
    }
    let dir = delta / total_len;
    let stride = (dash_len + gap_len).max(1.0);
    let mut dist = 0.0;
    while dist < total_len {
        let seg_end = (dist + dash_len).min(total_len);
        painter.line_segment([start + dir * dist, start + dir * seg_end], stroke);
        dist += stride;
    }
}

// -----------------------------------------------------------------------------
// Hit-Testing & Direct Manipulation Transform Math
// -----------------------------------------------------------------------------

/// Resolves the effective intrinsic dimensions `(width, height)` for a [`SceneItem`].
///
/// Order of precedence (matching OBS 32.0.2):
/// 1. Live source frame dimensions (`src.width > 0 && src.height > 0`).
/// 2. Explicit non-zero bounding box (`item.transform.bounds_type != BoundsType::None` and
///    `bounds.x > 0 && bounds.y > 0`) when the source is idle (`width == 0 || height == 0`),
///    so idle capture sources cleanly wrap `item.transform.bounds` aligned at
///    `item.transform.pos` according to `item.transform.alignment`.
/// 3. Configured source settings `"width"` / `"height"` when positive.
/// 4. Base `canvas_size` fallback.
fn resolve_item_source_size(
    engine: &StudioEngine,
    item: &SceneItem,
    canvas_size: Vec2,
) -> Vec2 {
    if let Some(src) = engine.get_source(item.source_id) {
        if src.width > 0 && src.height > 0 {
            return Vec2::new(src.width as f32, src.height as f32);
        }
        if item.transform.bounds_type != BoundsType::None
            && item.transform.bounds.x > 0.0
            && item.transform.bounds.y > 0.0
        {
            return item.transform.bounds;
        }
        let sw = src.settings.get_i64("width");
        let sh = src.settings.get_i64("height");
        if sw > 0 && sh > 0 {
            return Vec2::new(sw as f32, sh as f32);
        }
    } else if item.transform.bounds_type != BoundsType::None
        && item.transform.bounds.x > 0.0
        && item.transform.bounds.y > 0.0
    {
        return item.transform.bounds;
    }
    canvas_size
}

/// Returns `true` if `item`'s backing source has video output capabilities.
///
/// Audio-only sources (e.g. `audio_input_capture`, `audio_output_capture`,
/// `process_audio_capture`) have no video frame and therefore must not show
/// preview bounding boxes, resize handles, or participate in canvas hit-testing.
fn item_has_video(engine: &StudioEngine, item: &SceneItem) -> bool {
    engine
        .get_source(item.source_id)
        .is_some_and(robs_core::SourceRecord::has_video)
}

/// Hit-tests manipulation handles of all visible, unlocked selected items top-to-bottom.
fn hit_test_selected_handles(
    engine: &StudioEngine,
    scene_id: SceneId,
    canvas_pt: Vec2,
    canvas_size: Vec2,
    radius_canvas_px: f32,
    rotate_stem_canvas_px: f32,
) -> Option<(SceneItemId, HandleKind)> {
    let scene = engine.get_scene(scene_id)?;
    for item in scene.items.iter().rev() {
        if !item.selected || !item.visible || item.locked || !item_has_video(engine, item) {
            continue;
        }
        let src_sz = resolve_item_source_size(engine, item, canvas_size);
        let comp = item.transform.compute(src_sz);
        if let Some(handle) =
            comp.hit_test_handle(canvas_pt, radius_canvas_px, rotate_stem_canvas_px)
        {
            return Some((item.id, handle));
        }
    }
    None
}

/// Hit-tests visible, unlocked scene items in top-to-bottom z-order.
fn hit_test_top_item(
    engine: &StudioEngine,
    scene_id: SceneId,
    canvas_pt: Vec2,
    canvas_size: Vec2,
) -> Option<SceneItemId> {
    let scene = engine.get_scene(scene_id)?;
    for item in scene.items.iter().rev() {
        if !item.visible || item.locked || !item_has_video(engine, item) {
            continue;
        }
        let src_sz = resolve_item_source_size(engine, item, canvas_size);
        let comp = item.transform.compute(src_sz);
        if comp.contains_point(canvas_pt) {
            return Some(item.id);
        }
    }
    None
}

/// Maps a [`HandleKind`] to its opposite unit-box anchor `(u, v)` and drag axis signs
/// `(sign_x, sign_y)` where `-1` = min edge, `+1` = max edge, `0` = unaffected axis.
#[inline]
const fn handle_anchor_and_signs(handle: HandleKind) -> (f32, f32, f32, f32) {
    match handle {
        HandleKind::TopLeft => (1.0, 1.0, -1.0, -1.0),
        HandleKind::TopCenter => (0.5, 1.0, 0.0, -1.0),
        HandleKind::TopRight => (0.0, 1.0, 1.0, -1.0),
        HandleKind::CenterLeft => (1.0, 0.5, -1.0, 0.0),
        HandleKind::CenterRight => (0.0, 0.5, 1.0, 0.0),
        HandleKind::BottomLeft => (1.0, 0.0, -1.0, 1.0),
        HandleKind::BottomCenter => (0.5, 0.0, 0.0, 1.0),
        HandleKind::BottomRight => (0.0, 0.0, 1.0, 1.0),
        HandleKind::Rotate => (0.5, 0.5, 0.0, 0.0),
    }
}

/// Transforms a unit-box coordinate `(u, v)` in `[0, 1]^2` through `box_matrix`.
#[inline]
fn map_box_unit(box_matrix: Mat4, u: f32, v: f32) -> Vec2 {
    box_matrix
        .transform_point3(Vec3::new(u, v, 0.0))
        .truncate()
}

/// Evaluates an interactive handle resize from `initial` to pointer position `cur_canvas`,
/// keeping the opposite handle anchor pinned in canvas space.
///
/// Corner handles preserve aspect ratio by default; pass `unlock_aspect = true` (`Shift`)
/// to scale width and height independently.
#[must_use]
pub fn apply_handle_resize(
    initial: &Transform2D,
    source_size: Vec2,
    handle: HandleKind,
    cur_canvas: Vec2,
    unlock_aspect: bool,
) -> Transform2D {
    if handle == HandleKind::Rotate {
        return initial.clone();
    }

    let init_comp = initial.compute(source_size);
    let (anchor_u, anchor_v, sign_x, sign_y) = handle_anchor_and_signs(handle);
    let anchor_canvas = map_box_unit(init_comp.box_matrix, anchor_u, anchor_v);

    let box_origin = map_box_unit(init_comp.box_matrix, 0.0, 0.0);
    let vec_x = map_box_unit(init_comp.box_matrix, 1.0, 0.0) - box_origin;
    let vec_y = map_box_unit(init_comp.box_matrix, 0.0, 1.0) - box_origin;
    let init_w = vec_x.length().max(1.0);
    let init_h = vec_y.length().max(1.0);
    let dir_x = vec_x / init_w;
    let dir_y = vec_y / init_h;

    let rel = cur_canvas - anchor_canvas;
    let is_corner = sign_x != 0.0 && sign_y != 0.0;

    let (rx, ry) = if is_corner && !unlock_aspect {
        let drag_u = if sign_x > 0.0 { 1.0 } else { 0.0 };
        let drag_v = if sign_y > 0.0 { 1.0 } else { 0.0 };
        let init_handle = map_box_unit(init_comp.box_matrix, drag_u, drag_v);
        let diag = init_handle - anchor_canvas;
        let diag_len_sq = diag.length_squared().max(1e-4);
        let min_ratio = 1.0 / init_w.min(init_h);
        let uniform = (rel.dot(diag) / diag_len_sq).max(min_ratio);
        (uniform, uniform)
    } else {
        let new_w = if sign_x != 0.0 {
            (rel.dot(dir_x) * sign_x).max(1.0)
        } else {
            init_w
        };
        let new_h = if sign_y != 0.0 {
            (rel.dot(dir_y) * sign_y).max(1.0)
        } else {
            init_h
        };
        (new_w / init_w, new_h / init_h)
    };

    let mut out = initial.clone();
    if out.bounds_type != BoundsType::None {
        out.bounds.x = (initial.bounds.x.max(1.0) * rx).max(1.0);
        out.bounds.y = (initial.bounds.y.max(1.0) * ry).max(1.0);
    } else {
        let base_sx = if initial.scale.x.abs() < 1e-4 {
            1e-4_f32.copysign(initial.scale.x)
        } else {
            initial.scale.x
        };
        let base_sy = if initial.scale.y.abs() < 1e-4 {
            1e-4_f32.copysign(initial.scale.y)
        } else {
            initial.scale.y
        };
        out.scale.x = base_sx * rx;
        out.scale.y = base_sy * ry;
    }

    let after = out.compute(source_size);
    let anchor_after = map_box_unit(after.box_matrix, anchor_u, anchor_v);
    out.pos += anchor_canvas - anchor_after;
    out
}

/// Evaluates an interactive handle resize with snapping against canvas edges, canvas middle,
/// optional alignment grid divisions, and other scene items' edges & centers.
///
/// Returns `(updated_transform, active_snap_guides)`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn apply_handle_resize_snapped(
    initial: &Transform2D,
    source_size: Vec2,
    handle: HandleKind,
    cur_canvas: Vec2,
    unlock_aspect: bool,
    canvas_size: Vec2,
    other_aabbs: &[Aabb],
    snap_cfg: &SnapConfig,
) -> (Transform2D, Vec<SnapGuide>) {
    let tentative = apply_handle_resize(initial, source_size, handle, cur_canvas, unlock_aspect);
    if handle == HandleKind::Rotate
        || !snap_cfg.enabled
        || snap_cfg.distance_px <= 0.0
        || !snap_cfg.distance_px.is_finite()
    {
        return (tentative, Vec::new());
    }

    let init_comp = initial.compute(source_size);
    let tent_comp = tentative.compute(source_size);
    let (anchor_u, anchor_v, sign_x, sign_y) = handle_anchor_and_signs(handle);
    let drag_u = if sign_x > 0.0 {
        1.0
    } else if sign_x < 0.0 {
        0.0
    } else {
        0.5
    };
    let drag_v = if sign_y > 0.0 {
        1.0
    } else if sign_y < 0.0 {
        0.0
    } else {
        0.5
    };

    let anchor_canvas = map_box_unit(init_comp.box_matrix, anchor_u, anchor_v);
    let box_origin = map_box_unit(init_comp.box_matrix, 0.0, 0.0);
    let vec_x = map_box_unit(init_comp.box_matrix, 1.0, 0.0) - box_origin;
    let vec_y = map_box_unit(init_comp.box_matrix, 0.0, 1.0) - box_origin;
    let moved_pt = map_box_unit(tent_comp.box_matrix, drag_u, drag_v);

    let moves_x = (sign_x != 0.0 && vec_x.x.abs() > 1e-3) || (sign_y != 0.0 && vec_y.x.abs() > 1e-3);
    let moves_y = (sign_x != 0.0 && vec_x.y.abs() > 1e-3) || (sign_y != 0.0 && vec_y.y.abs() > 1e-3);

    let snap = compute_resize_snap(
        moves_x.then_some(moved_pt.x),
        moves_y.then_some(moved_pt.y),
        canvas_size,
        other_aabbs,
        snap_cfg,
    );
    if snap.guides.is_empty() {
        return (tentative, Vec::new());
    }

    let is_corner = sign_x != 0.0 && sign_y != 0.0;
    if !is_corner || unlock_aspect {
        let snapped_pt = moved_pt + snap.delta;
        let final_tf = apply_handle_resize(initial, source_size, handle, snapped_pt, unlock_aspect);
        return (final_tf, snap.guides);
    }

    // Aspect-locked corner resize: solve the exact uniform scale ratio along the box diagonal
    // so the winning axis snaps flush without distorting aspect ratio.
    let init_handle = map_box_unit(init_comp.box_matrix, drag_u, drag_v);
    let diag = init_handle - anchor_canvas;
    let has_x = snap
        .guides
        .iter()
        .any(|g| matches!(g, SnapGuide::Vertical(_)));
    let has_y = snap
        .guides
        .iter()
        .any(|g| matches!(g, SnapGuide::Horizontal(_)));

    let use_x = match (has_x && diag.x.abs() > 1e-3, has_y && diag.y.abs() > 1e-3) {
        (true, true) => snap.delta.x.abs() <= snap.delta.y.abs(),
        (true, false) => true,
        (false, true) => false,
        (false, false) => return (tentative, Vec::new()),
    };

    let target_u = if use_x {
        ((moved_pt.x + snap.delta.x) - anchor_canvas.x) / diag.x
    } else {
        ((moved_pt.y + snap.delta.y) - anchor_canvas.y) / diag.y
    };
    if !target_u.is_finite() || target_u <= 1e-4 {
        return (tentative, Vec::new());
    }

    let snapped_pt = anchor_canvas + diag * target_u;
    let final_tf = apply_handle_resize(initial, source_size, handle, snapped_pt, false);
    let final_moved = map_box_unit(final_tf.compute(source_size).box_matrix, drag_u, drag_v);
    let mut verify_cfg = snap_cfg.clone();
    verify_cfg.distance_px = 1.5;
    let verified = compute_resize_snap(
        moves_x.then_some(final_moved.x),
        moves_y.then_some(final_moved.y),
        canvas_size,
        other_aabbs,
        &verify_cfg,
    );
    (final_tf, verified.guides)
}

/// Evaluates an interactive `Alt`-drag edge crop with snapping against canvas edges, middle,
/// optional grid divisions, and other scene items.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn apply_handle_crop_snapped(
    initial: &Transform2D,
    source_size: Vec2,
    handle: HandleKind,
    start_canvas: Vec2,
    cur_canvas: Vec2,
    canvas_size: Vec2,
    other_aabbs: &[Aabb],
    snap_cfg: &SnapConfig,
) -> (Transform2D, Vec<SnapGuide>) {
    let tentative = apply_handle_crop(initial, source_size, handle, start_canvas, cur_canvas);
    if handle == HandleKind::Rotate
        || !snap_cfg.enabled
        || snap_cfg.distance_px <= 0.0
        || !snap_cfg.distance_px.is_finite()
    {
        return (tentative, Vec::new());
    }

    let (_, _, sign_x, sign_y) = handle_anchor_and_signs(handle);
    let tent_aabb = tentative.compute(source_size).aabb;
    let edge_x = if sign_x < 0.0 {
        Some(tent_aabb.min.x)
    } else if sign_x > 0.0 {
        Some(tent_aabb.max.x)
    } else {
        None
    };
    let edge_y = if sign_y < 0.0 {
        Some(tent_aabb.min.y)
    } else if sign_y > 0.0 {
        Some(tent_aabb.max.y)
    } else {
        None
    };

    let snap = compute_resize_snap(edge_x, edge_y, canvas_size, other_aabbs, snap_cfg);
    if snap.guides.is_empty() {
        return (tentative, Vec::new());
    }
    let final_tf = apply_handle_crop(
        initial,
        source_size,
        handle,
        start_canvas,
        cur_canvas + snap.delta,
    );
    (final_tf, snap.guides)
}

/// Evaluates an interactive `Alt`-drag edge crop on `handle` from `start_canvas` to
/// `cur_canvas`, clamping crop insets to valid source bounds and pinning the opposite edge
/// in canvas space.
#[must_use]
pub fn apply_handle_crop(
    initial: &Transform2D,
    source_size: Vec2,
    handle: HandleKind,
    start_canvas: Vec2,
    cur_canvas: Vec2,
) -> Transform2D {
    if handle == HandleKind::Rotate {
        return initial.clone();
    }

    let init_comp = initial.compute(source_size);
    let (anchor_u, anchor_v, sign_x, sign_y) = handle_anchor_and_signs(handle);
    let anchor_canvas = map_box_unit(init_comp.box_matrix, anchor_u, anchor_v);

    let box_origin = map_box_unit(init_comp.box_matrix, 0.0, 0.0);
    let vec_x = map_box_unit(init_comp.box_matrix, 1.0, 0.0) - box_origin;
    let vec_y = map_box_unit(init_comp.box_matrix, 0.0, 1.0) - box_origin;
    let init_w = vec_x.length().max(1.0);
    let init_h = vec_y.length().max(1.0);
    let dir_x = vec_x / init_w;
    let dir_y = vec_y / init_h;

    let cropped_w =
        (source_size.x - (initial.crop.left.max(0) + initial.crop.right.max(0)) as f32).max(1.0);
    let cropped_h =
        (source_size.y - (initial.crop.top.max(0) + initial.crop.bottom.max(0)) as f32).max(1.0);
    let px_per_src_x = (init_w / cropped_w).max(1e-4);
    let px_per_src_y = (init_h / cropped_h).max(1e-4);

    let delta = cur_canvas - start_canvas;
    let dx_src = (delta.dot(dir_x) / px_per_src_x).round() as i32;
    let dy_src = (delta.dot(dir_y) / px_per_src_y).round() as i32;

    let src_w = source_size.x.round().max(1.0) as i32;
    let src_h = source_size.y.round().max(1.0) as i32;

    let mut out = initial.clone();
    if sign_x < 0.0 {
        let max_left = (src_w - 1 - initial.crop.right.max(0)).max(0);
        out.crop.left = (initial.crop.left + dx_src).clamp(0, max_left);
    } else if sign_x > 0.0 {
        let max_right = (src_w - 1 - initial.crop.left.max(0)).max(0);
        out.crop.right = (initial.crop.right - dx_src).clamp(0, max_right);
    }

    if sign_y < 0.0 {
        let max_top = (src_h - 1 - initial.crop.bottom.max(0)).max(0);
        out.crop.top = (initial.crop.top + dy_src).clamp(0, max_top);
    } else if sign_y > 0.0 {
        let max_bottom = (src_h - 1 - initial.crop.top.max(0)).max(0);
        out.crop.bottom = (initial.crop.bottom - dy_src).clamp(0, max_bottom);
    }

    let after = out.compute(source_size);
    let anchor_after = map_box_unit(after.box_matrix, anchor_u, anchor_v);
    out.pos += anchor_canvas - anchor_after;
    out
}

/// Applies an undoable transform mutation directly to `item_id` inside `scene_id`.
fn apply_transform_action(
    runtime: &mut StudioRuntime,
    scene_id: SceneId,
    item_id: SceneItemId,
    undo_label: &str,
    mutate: impl FnOnce(&mut Transform2D),
) {
    let mut eng = runtime.engine.write();
    eng.push_undo(undo_label);
    if let Some(scene) = eng.get_scene_mut(scene_id) {
        if let Some(item) = scene.get_item_mut(item_id) {
            mutate(&mut item.transform);
        }
    }
}

/// Applies an undoable transform mutation while keeping the item's AABB center fixed.
fn apply_transform_around_center(
    runtime: &mut StudioRuntime,
    scene_id: SceneId,
    item_id: SceneItemId,
    source_size: Vec2,
    undo_label: &str,
    mutate: impl FnOnce(&mut Transform2D),
) {
    let mut eng = runtime.engine.write();
    eng.push_undo(undo_label);
    if let Some(scene) = eng.get_scene_mut(scene_id) {
        if let Some(item) = scene.get_item_mut(item_id) {
            let center_before = item.transform.compute(source_size).aabb.center();
            mutate(&mut item.transform);
            let center_after = item.transform.compute(source_size).aabb.center();
            item.transform.pos += center_before - center_after;
        }
    }
}

/// Returns the appropriate mouse cursor icon for hovering or dragging `handle`.
const fn cursor_for_handle(handle: HandleKind) -> egui::CursorIcon {
    match handle {
        HandleKind::TopLeft | HandleKind::BottomRight => egui::CursorIcon::ResizeNwSe,
        HandleKind::TopRight | HandleKind::BottomLeft => egui::CursorIcon::ResizeNeSw,
        HandleKind::TopCenter | HandleKind::BottomCenter => egui::CursorIcon::ResizeVertical,
        HandleKind::CenterLeft | HandleKind::CenterRight => egui::CursorIcon::ResizeHorizontal,
        HandleKind::Rotate => egui::CursorIcon::Grab,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-3;

    #[test]
    fn zoom_factor_curve_and_clamping() {
        assert!((zoom_factor(0) - 1.0).abs() < 1e-6);
        assert!((zoom_factor(32) - 8.0).abs() < 1e-5);
        assert!((zoom_factor(-32) - 0.125).abs() < 1e-6);

        // Out-of-range levels clamp cleanly.
        assert!((zoom_factor(100) - 8.0).abs() < 1e-5);
        assert!((zoom_factor(-100) - 0.125).abs() < 1e-6);

        // Strictly monotonic increasing and multiplicative inverse symmetry.
        let mut prev = 0.0;
        for lvl in MIN_ZOOM_LEVEL..=MAX_ZOOM_LEVEL {
            let z = zoom_factor(lvl);
            assert!(z > prev, "zoom_factor must increase monotonically at {lvl}");
            let inv = zoom_factor(-lvl);
            assert!(
                (z * inv - 1.0).abs() < 1e-5,
                "zoom_factor({lvl}) * zoom_factor({}) should be 1.0",
                -lvl
            );
            prev = z;
        }
    }

    #[test]
    fn canvas_screen_coordinate_round_trip_all_modes() {
        let viewport = egui::Rect::from_min_max(egui::pos2(120.0, 80.0), egui::pos2(1120.0, 680.0));
        let canvas = Vec2::new(1920.0, 1080.0);
        let output = Vec2::new(1280.0, 720.0);

        let modes = [
            PreviewScaleMode::ScaleToWindow,
            PreviewScaleMode::Canvas,
            PreviewScaleMode::Output,
        ];
        let zooms = [-16, 0, 12, 32];
        let pans = [egui::vec2(0.0, 0.0), egui::vec2(45.5, -32.25)];
        let sample_points = [
            Vec2::new(0.0, 0.0),
            Vec2::new(960.0, 540.0),
            Vec2::new(1920.0, 1080.0),
            Vec2::new(-120.0, 1234.5),
        ];

        for mode in modes {
            for zoom in zooms {
                for pan in pans {
                    let vp = CanvasViewport::compute(viewport, canvas, output, mode, zoom, pan);
                    assert!(vp.scale > 0.0);

                    for pt in sample_points {
                        let screen = canvas_to_screen(&vp, pt);
                        let back = screen_to_canvas(&vp, screen);
                        assert!(
                            (back - pt).length() < EPS,
                            "round-trip failed for mode={mode:?}, zoom={zoom}, pan={pan:?}, pt={pt:?}, got={back:?}"
                        );
                    }

                    // Canvas center maps to viewport center + pan_offset.
                    let center_screen = vp.canvas_to_screen(canvas * 0.5);
                    let expected_center = viewport.center() + pan;
                    assert!((center_screen - expected_center).length() < EPS);
                }
            }
        }
    }

    #[test]
    fn rotation_snapping_shift_and_45_degree_detents() {
        // Shift snaps unconditionally to nearest 15 deg.
        assert!((snap_rotation_deg(22.0, true, false) - 15.0).abs() < EPS);
        assert!((snap_rotation_deg(23.0, true, false) - 30.0).abs() < EPS);
        assert!((snap_rotation_deg(355.0, true, false) - 0.0).abs() < EPS);

        // Default snaps within 5 deg of 45 deg multiples.
        assert!((snap_rotation_deg(42.0, false, true) - 45.0).abs() < EPS);
        assert!((snap_rotation_deg(49.5, false, true) - 45.0).abs() < EPS);
        assert!((snap_rotation_deg(51.0, false, true) - 51.0).abs() < EPS);
        assert!((snap_rotation_deg(357.0, false, true) - 0.0).abs() < EPS);
        assert!((snap_rotation_deg(-3.0, false, true) - 0.0).abs() < EPS);

        // Disabled snap preserves angle normalized to [0, 360).
        assert!((snap_rotation_deg(44.0, false, false) - 44.0).abs() < EPS);
    }

    #[test]
    fn handle_resize_preserves_aspect_and_pins_opposite_corner() {
        let src_size = Vec2::new(400.0, 200.0);
        let initial = Transform2D {
            pos: Vec2::new(100.0, 50.0),
            ..Transform2D::default()
        };

        // Drag TopLeft outward by (-200, -100) -> 1.5x uniform scale; BottomRight stays at (500, 250).
        let resized = apply_handle_resize(
            &initial,
            src_size,
            HandleKind::TopLeft,
            Vec2::new(-100.0, -50.0),
            false,
        );
        let comp = resized.compute(src_size);
        assert!((comp.corners[2] - Vec2::new(500.0, 250.0)).length() < 1e-2);
        assert!((resized.scale.x - 1.5).abs() < 1e-2);
        assert!((resized.scale.y - 1.5).abs() < 1e-2);

        // Shift unlocks aspect ratio on BottomRight handle.
        let unlocked = apply_handle_resize(
            &initial,
            src_size,
            HandleKind::BottomRight,
            Vec2::new(900.0, 350.0),
            true,
        );
        let comp_u = unlocked.compute(src_size);
        assert!((comp_u.corners[0] - Vec2::new(100.0, 50.0)).length() < 1e-2);
        assert!((unlocked.scale.x - 2.0).abs() < 1e-2);
        assert!((unlocked.scale.y - 1.5).abs() < 1e-2);
    }

    #[test]
    fn handle_alt_crop_crops_edge_and_pins_opposite_edge() {
        let src_size = Vec2::new(1000.0, 500.0);
        let initial = Transform2D {
            pos: Vec2::new(100.0, 100.0),
            ..Transform2D::default()
        };

        // Alt-drag CenterLeft right by +60px -> crop.left = 60, right edge stays pinned at x = 1100.
        let cropped = apply_handle_crop(
            &initial,
            src_size,
            HandleKind::CenterLeft,
            Vec2::new(100.0, 350.0),
            Vec2::new(160.0, 350.0),
        );
        assert_eq!(cropped.crop.left, 60);
        assert_eq!(cropped.crop.right, 0);
        let comp = cropped.compute(src_size);
        assert!((comp.aabb.min.x - 160.0).abs() < 1e-2);
        assert!((comp.aabb.max.x - 1100.0).abs() < 1e-2);
    }

    #[test]
    fn handle_resize_snaps_to_canvas_edges_middle_grid_and_sources() {
        let canvas = Vec2::new(1920.0, 1080.0);
        let src_size = Vec2::new(640.0, 360.0);
        let initial = Transform2D {
            pos: Vec2::new(0.0, 0.0),
            ..Transform2D::default()
        };
        let cfg = SnapConfig {
            snap_grid: true,
            grid_divisions: 4, // X: 480, 960, 1440; Y: 270, 540, 810
            ..SnapConfig::default()
        };

        // 1. Edge resize snaps right edge near canvas middle (955 -> 960).
        let (tf_mid, guides_mid) = apply_handle_resize_snapped(
            &initial,
            src_size,
            HandleKind::CenterRight,
            Vec2::new(955.0, 180.0),
            false,
            canvas,
            &[],
            &cfg,
        );
        assert!((tf_mid.compute(src_size).aabb.max.x - 960.0).abs() < 1e-2);
        assert_eq!(guides_mid, vec![SnapGuide::Vertical(960.0)]);

        // 2. Aspect-locked 16:9 corner resize snaps to full 1920x1080 canvas corner & lights both guides.
        let (tf_full, guides_full) = apply_handle_resize_snapped(
            &initial,
            src_size,
            HandleKind::BottomRight,
            Vec2::new(1914.0, 1076.0),
            false,
            canvas,
            &[],
            &cfg,
        );
        let full_aabb = tf_full.compute(src_size).aabb;
        assert!((full_aabb.max.x - 1920.0).abs() < 1e-2);
        assert!((full_aabb.max.y - 1080.0).abs() < 1e-2);
        assert_eq!(
            guides_full,
            vec![SnapGuide::Vertical(1920.0), SnapGuide::Horizontal(1080.0)]
        );

        // 3. Shift-unlocked corner resize snaps independently to grid (1440, 810).
        let (tf_grid, guides_grid) = apply_handle_resize_snapped(
            &initial,
            src_size,
            HandleKind::BottomRight,
            Vec2::new(1445.0, 804.0),
            true,
            canvas,
            &[],
            &cfg,
        );
        let grid_aabb = tf_grid.compute(src_size).aabb;
        assert!((grid_aabb.max.x - 1440.0).abs() < 1e-2);
        assert!((grid_aabb.max.y - 810.0).abs() < 1e-2);
        assert_eq!(
            guides_grid,
            vec![SnapGuide::Vertical(1440.0), SnapGuide::Horizontal(810.0)]
        );

        // 4. Configurable 15-degree angle grid snaps 14 -> 15 and 29 -> 30.
        assert_eq!(snap_rotation_deg_with_step(14.0, 15.0, false, true), (15.0, true));
        assert_eq!(snap_rotation_deg_with_step(29.0, 15.0, false, true), (30.0, true));
        assert_eq!(snap_rotation_deg_with_step(22.0, 15.0, false, true), (22.0, false));
    }

    #[test]
    fn abgr_color_pack_unpack_round_trip() {
        let original = egui::Color32::from_rgba_unmultiplied(0x12, 0x34, 0x56, 0xAB);
        let packed = pack_color32_to_abgr(original);
        assert_eq!(packed, 0xAB56_3412);
        let unpacked = unpack_abgr_to_color32(packed);
        assert_eq!(unpacked, original);
    }

    #[test]
    fn preview_yami_surround_border_and_context_bar_constants_match_spec() {
        assert_eq!(BG_WINDOW, egui::Color32::from_rgb(0x1D, 0x1F, 0x26));
        assert_eq!(CANVAS_BLACK, egui::Color32::from_rgb(0x00, 0x00, 0x00));
        assert_eq!(
            CANVAS_BORDER_COLOR,
            egui::Color32::from_rgb(0x2E, 0x32, 0x40)
        );
        assert_eq!(BG_BASE, egui::Color32::from_rgb(0x27, 0x2A, 0x33));
        assert_eq!(GREY5, egui::Color32::from_rgb(0x32, 0x35, 0x40));
        assert_eq!(SELECT_RED, egui::Color32::from_rgb(0xFF, 0x00, 0x00));
        assert!((MINI_ZOOM_BAR_HEIGHT - 22.0).abs() < f32::EPSILON);
        assert!((CONTEXT_BAR_HEIGHT - 34.0).abs() < f32::EPSILON);
        assert!((HANDLE_SIZE_SCREEN_PX - 7.0).abs() < f32::EPSILON);
    }

    #[test]
    fn effective_preview_zoom_percent_reflects_rendered_canvas_ratio() {
        let scaled_rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1056.0, 594.0));
        assert_eq!(
            effective_preview_zoom_percent(Some(scaled_rect), 1920, 0),
            55
        );

        let full_rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        assert_eq!(
            effective_preview_zoom_percent(Some(full_rect), 1920, 0),
            100
        );

        // Falls back cleanly to zoom_factor when no canvas rect has been computed yet.
        assert_eq!(effective_preview_zoom_percent(None, 1920, 0), 100);
        assert_eq!(effective_preview_zoom_percent(None, 1920, 32), 800);
    }

    #[test]
    fn idle_bounded_source_wraps_configured_bounds_with_alignment() {
        let mut engine = StudioEngine::default();
        let scene_id = engine.create_scene("Main").expect("create scene");
        let src_id = engine
            .create_source(
                "game_capture",
                "Cattura gioco 2",
                robs_core::SourceKind::Input,
                robs_core::SourceCaps::VIDEO,
            )
            .expect("create idle game_capture");
        // Confirm source is idle (0x0 pixels).
        assert_eq!(engine.get_source(src_id).unwrap().width, 0);
        assert_eq!(engine.get_source(src_id).unwrap().height, 0);

        let item_id = engine
            .add_source_to_scene(scene_id, src_id)
            .expect("add scene item");
        let canvas_size = Vec2::new(1920.0, 1080.0);

        // Case 1: TOP_LEFT anchored at (0, 0) with 1920x1080 ScaleInner bounds.
        {
            let scene = engine.get_scene_mut(scene_id).unwrap();
            let item = scene.get_item_mut(item_id).unwrap();
            item.transform.pos = Vec2::ZERO;
            item.transform.alignment = robs_core::Alignment::TOP_LEFT;
            item.transform.bounds_type = BoundsType::ScaleInner;
            item.transform.bounds = Vec2::new(1920.0, 1080.0);
        }
        let item = engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap();
        let resolved = resolve_item_source_size(&engine, item, canvas_size);
        assert_eq!(resolved, Vec2::new(1920.0, 1080.0));
        let comp = item.transform.compute(resolved);
        assert!((comp.aabb.min - Vec2::ZERO).length() < EPS);
        assert!((comp.aabb.max - Vec2::new(1920.0, 1080.0)).length() < EPS);

        // Case 2: CENTER aligned at (960, 540) with 1280x720 bounds.
        {
            let scene = engine.get_scene_mut(scene_id).unwrap();
            let item = scene.get_item_mut(item_id).unwrap();
            item.transform.pos = Vec2::new(960.0, 540.0);
            item.transform.alignment = robs_core::Alignment::CENTER;
            item.transform.bounds_type = BoundsType::Stretch;
            item.transform.bounds = Vec2::new(1280.0, 720.0);
        }
        let item = engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap();
        let resolved = resolve_item_source_size(&engine, item, canvas_size);
        assert_eq!(resolved, Vec2::new(1280.0, 720.0));
        let comp = item.transform.compute(resolved);
        assert!((comp.aabb.min - Vec2::new(320.0, 180.0)).length() < EPS);
        assert!((comp.aabb.max - Vec2::new(1600.0, 900.0)).length() < EPS);
    }

    #[test]
    fn context_bar_button_renders_enabled_and_disabled_without_panicking() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let props_disabled = context_bar_button(ui, Some(Icon::Gear), "Properties", false);
            assert!(!props_disabled.clicked());
            assert!(props_disabled.rect.height() >= 24.0);

            let filters_enabled = context_bar_button(ui, Some(Icon::Filters), "Filters", true);
            assert!(filters_enabled.rect.height() >= 24.0);

            let transform_btn = context_bar_button(ui, None, "Transform", true);
            assert!(transform_btn.rect.height() >= 24.0);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn format_media_time_ms_formats_mm_ss_and_h_mm_ss() {
        assert_eq!(format_media_time_ms(0), "00:00");
        assert_eq!(format_media_time_ms(999), "00:00");
        assert_eq!(format_media_time_ms(1_000), "00:01");
        assert_eq!(format_media_time_ms(59_000), "00:59");
        assert_eq!(format_media_time_ms(60_000), "01:00");
        assert_eq!(format_media_time_ms(65_432), "01:05");
        assert_eq!(format_media_time_ms(3_599_000), "59:59");
        assert_eq!(format_media_time_ms(3_600_000), "1:00:00");
        assert_eq!(format_media_time_ms(3_661_500), "1:01:01");
        assert_eq!(format_media_time_ms(36_000_000), "10:00:00");
    }

    #[test]
    fn resolve_preview_overlay_colors_respects_accessibility_override_flag() {
        // Default config (override_colors = false) uses standard Yami constants.
        let mut cfg = AccessibilityConfig::default();
        cfg.select_red = [0x11, 0x22, 0x33];
        cfg.select_green = [0x44, 0x55, 0x66];
        cfg.select_blue = [0x77, 0x88, 0x99];
        let defaults = resolve_preview_overlay_colors(&cfg);
        assert_eq!(defaults.select, SELECT_RED);
        assert_eq!(defaults.crop, CROP_GREEN);
        assert_eq!(defaults.hover, HOVER_BLUE);

        // Enabling override_colors applies custom RGB overrides.
        cfg.override_colors = true;
        let custom = resolve_preview_overlay_colors(&cfg);
        assert_eq!(custom.select, egui::Color32::from_rgb(0x11, 0x22, 0x33));
        assert_eq!(custom.crop, egui::Color32::from_rgb(0x44, 0x55, 0x66));
        assert_eq!(custom.hover, egui::Color32::from_rgb(0x77, 0x88, 0x99));

        // Color-blind preset resolves cleanly to its palette (even if override_colors is false).
        let mut cb = AccessibilityConfig::color_blind_preset();
        let cb_colors = resolve_preview_overlay_colors(&cb);
        assert_eq!(cb_colors.select, egui::Color32::from_rgb(0xFF, 0x80, 0x00));
        assert_eq!(cb_colors.crop, egui::Color32::from_rgb(0x00, 0xB8, 0xFF));
        assert_eq!(cb_colors.hover, egui::Color32::from_rgb(0xCC, 0x79, 0xA7));

        cb.override_colors = false;
        assert_eq!(resolve_preview_overlay_colors(&cb), cb_colors);
    }

    #[test]
    fn group_and_scene_properties_disabled_and_inline_text_visibility_rules() {
        assert!(is_group_or_scene_source(true, SourceKind::Input, "color_source"));
        assert!(is_group_or_scene_source(false, SourceKind::Group, "group"));
        assert!(is_group_or_scene_source(false, SourceKind::Scene, "scene"));
        assert!(is_group_or_scene_source(false, SourceKind::Input, "group"));
        assert!(is_group_or_scene_source(false, SourceKind::Input, "scene"));
        assert!(!is_group_or_scene_source(false, SourceKind::Input, "text_source"));
        assert!(!is_group_or_scene_source(false, SourceKind::Input, "game_capture"));

        assert!(should_show_inline_text_input(false, "Single line"));
        assert!(should_show_inline_text_input(false, ""));
        assert!(!should_show_inline_text_input(true, "Single line"));
        assert!(!should_show_inline_text_input(false, "Line 1\nLine 2"));
        assert!(!should_show_inline_text_input(true, "Line 1\nLine 2"));
    }

    #[test]
    fn audio_only_sources_are_skipped_by_preview_hit_testing_and_overlays() {
        let mut engine = StudioEngine::default();
        let scene_id = engine.create_scene("Main").expect("create scene");

        let video_src = engine
            .create_source(
                "color_source",
                "BG",
                robs_core::SourceKind::Input,
                SourceCaps::VIDEO,
            )
            .expect("create video source");
        let audio_src = engine
            .create_source(
                "audio_input_capture",
                "Mic",
                robs_core::SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .expect("create audio source");

        let video_item_id = engine
            .add_source_to_scene(scene_id, video_src)
            .expect("add video item");
        let audio_item_id = engine
            .add_source_to_scene(scene_id, audio_src)
            .expect("add audio item");

        // Select the audio-only item (which is on top of the video item in z-order).
        engine
            .get_scene_mut(scene_id)
            .unwrap()
            .select_item(audio_item_id, false);

        let canvas_size = Vec2::new(1920.0, 1080.0);
        let scene = engine.get_scene(scene_id).unwrap();
        assert!(!item_has_video(
            &engine,
            scene.get_item(audio_item_id).unwrap()
        ));
        assert!(item_has_video(
            &engine,
            scene.get_item(video_item_id).unwrap()
        ));

        // Clicking the canvas center should hit the underlying video item, not the audio item.
        assert_eq!(
            hit_test_top_item(&engine, scene_id, Vec2::new(960.0, 540.0), canvas_size),
            Some(video_item_id)
        );
        // Handle hit-testing should ignore the selected audio-only item.
        assert_eq!(
            hit_test_selected_handles(&engine, scene_id, Vec2::ZERO, canvas_size, 12.0, 20.0),
            None
        );
    }
}
