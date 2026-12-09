//! OBS-compatible 2D scene item transforms, bounding boxes, cropping, hit-testing,
//! handle geometry, and canvas/source snapping.
//!
//! All coordinates use screen space with the origin `(0, 0)` at the top-left of the
//! canvas, `+X` pointing right, `+Y` pointing down, and positive rotation angles in
//! degrees clockwise.

use glam::{Mat4, Vec2, Vec3};
use serde::{Deserialize, Serialize};

use crate::types::{Alignment, BoundsType, Crop};

/// Minimum cropped source dimension in pixels to prevent degenerate transforms.
const MIN_CROPPED_DIM: f32 = 1.0;

/// Threshold (in pixels) below which bounding-box overdraw triggers `crop_to_bounds`.
const CROP_TO_BOUNDS_EPSILON: f32 = -0.1;

/// Full 2D transform specification for a scene item.
///
/// Mirrors the OBS Studio scene-item transform pipeline: source cropping, optional
/// bounding-box fitting and `crop_to_bounds` clipping, alignment origin offsets,
/// scale/flip, clockwise rotation, and canvas translation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform2D {
    /// Position of the item's alignment anchor on the canvas, in pixels.
    pub pos: Vec2,
    /// Clockwise rotation in degrees (screen coordinates where `+Y` is down).
    pub rot_deg: f32,
    /// Per-axis scale multiplier (negative components flip along that axis).
    pub scale: Vec2,
    /// Anchor point of the item positioned at [`Self::pos`].
    pub alignment: Alignment,
    /// Bounding-box fitting behavior applied before item alignment and rotation.
    pub bounds_type: BoundsType,
    /// Bounding-box width and height in pixels (used when `bounds_type != BoundsType::None`).
    pub bounds: Vec2,
    /// Alignment of the fitted source inside its bounding box.
    pub bounds_align: Alignment,
    /// When `true`, clips source overdraw outside the bounding box for
    /// [`BoundsType::ScaleOuter`], [`BoundsType::ScaleToWidth`], and
    /// [`BoundsType::ScaleToHeight`].
    pub crop_to_bounds: bool,
    /// Manual edge crop insets in source pixels.
    pub crop: Crop,
    /// Reference canvas resolution used when converting to/from relative coordinates.
    pub scale_ref: Vec2,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self {
            pos: Vec2::ZERO,
            rot_deg: 0.0,
            scale: Vec2::ONE,
            alignment: Alignment::TOP_LEFT,
            bounds_type: BoundsType::None,
            bounds: Vec2::ZERO,
            bounds_align: Alignment::CENTER,
            crop_to_bounds: false,
            crop: Crop::default(),
            scale_ref: Vec2::new(1920.0, 1080.0),
        }
    }
}

/// Axis-aligned 2D bounding box in canvas pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Minimum (top-left) corner.
    pub min: Vec2,
    /// Maximum (bottom-right) corner.
    pub max: Vec2,
}

impl Aabb {
    /// Returns the horizontal extent (`max.x - min.x`), clamped to `>= 0.0`.
    #[must_use]
    pub fn width(&self) -> f32 {
        (self.max.x - self.min.x).max(0.0)
    }

    /// Returns the vertical extent (`max.y - min.y`), clamped to `>= 0.0`.
    #[must_use]
    pub fn height(&self) -> f32 {
        (self.max.y - self.min.y).max(0.0)
    }

    /// Returns the geometric midpoint `(min + max) * 0.5`.
    #[must_use]
    pub fn center(&self) -> Vec2 {
        (self.min + self.max) * 0.5
    }

    /// Returns `true` if `point` lies inside or on the boundary of this AABB.
    #[must_use]
    pub fn contains(&self, point: Vec2) -> bool {
        point.x >= self.min.x
            && point.x <= self.max.x
            && point.y >= self.min.y
            && point.y <= self.max.y
    }

    /// Returns `true` if this AABB overlaps or touches `other`.
    #[must_use]
    pub fn intersects(&self, other: &Aabb) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
    }

    /// Computes the tightest AABB enclosing all `points`.
    ///
    /// Returns a zero-sized AABB at the origin if `points` is empty.
    #[must_use]
    pub fn from_points(points: &[Vec2]) -> Self {
        let Some(&first) = points.first() else {
            return Self {
                min: Vec2::ZERO,
                max: Vec2::ZERO,
            };
        };

        let mut min = first;
        let mut max = first;
        for &p in &points[1..] {
            min = min.min(p);
            max = max.max(p);
        }
        Self { min, max }
    }
}

/// Interactive manipulation handles surrounding a selected scene item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleKind {
    /// Top-left corner resize handle.
    TopLeft,
    /// Top edge midpoint resize handle.
    TopCenter,
    /// Top-right corner resize handle.
    TopRight,
    /// Left edge midpoint resize handle.
    CenterLeft,
    /// Right edge midpoint resize handle.
    CenterRight,
    /// Bottom-left corner resize handle.
    BottomLeft,
    /// Bottom edge midpoint resize handle.
    BottomCenter,
    /// Bottom-right corner resize handle.
    BottomRight,
    /// Rotation handle extending outward from the top-center edge.
    Rotate,
}

/// Evaluated transform matrices, effective cropping, corners, and AABB for a scene item.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComputedTransform {
    /// Matrix mapping cropped source coordinates `[0..cropped_w, 0..cropped_h]` to canvas pixels.
    pub draw_matrix: Mat4,
    /// Matrix mapping the unit quad `[0..1, 0..1]` to the item's bounding box in canvas pixels.
    pub box_matrix: Mat4,
    /// Total effective crop (`crop` plus any automatic `bounds_crop` when `crop_to_bounds` is enabled).
    pub effective_crop: Crop,
    /// Unrotated size of the rendered source in canvas pixels after crop and bounds scaling.
    pub effective_size: Vec2,
    /// Canvas-space corners of the item's bounding box in order: `[TL, TR, BR, BL]`.
    pub corners: [Vec2; 4],
    /// Axis-aligned bounding box enclosing all four transformed [`Self::corners`].
    pub aabb: Aabb,
}

impl ComputedTransform {
    /// Exact oriented bounding-box (OBB) point-in-item check.
    ///
    /// Transforms `point` by the inverse of [`Self::box_matrix`] and checks whether
    /// the local coordinate falls inside the unit square `[0.0, 1.0]^2`.
    #[must_use]
    pub fn contains_point(&self, point: Vec2) -> bool {
        if self.box_matrix.determinant().abs() < 1e-12 {
            return false;
        }
        let inv = self.box_matrix.inverse();
        let local = inv.transform_point3(Vec3::new(point.x, point.y, 0.0));
        local.x >= 0.0 && local.x <= 1.0 && local.y >= 0.0 && local.y <= 1.0
    }

    /// Computes canvas-space positions for all 8 resize handles and the rotation handle.
    ///
    /// The rotation handle is placed `rotate_stem_px` pixels away from the `TopCenter`
    /// handle along the outward top-edge normal of the transformed box.
    #[must_use]
    pub fn handle_positions(&self, rotate_stem_px: f32) -> [(HandleKind, Vec2); 9] {
        let map_unit = |u: f32, v: f32| -> Vec2 {
            self.box_matrix
                .transform_point3(Vec3::new(u, v, 0.0))
                .truncate()
        };

        let tl = map_unit(0.0, 0.0);
        let tc = map_unit(0.5, 0.0);
        let tr = map_unit(1.0, 0.0);
        let cl = map_unit(0.0, 0.5);
        let cr = map_unit(1.0, 0.5);
        let bl = map_unit(0.0, 1.0);
        let bc = map_unit(0.5, 1.0);
        let br = map_unit(1.0, 1.0);

        // Outward normal from the top edge points away from the bottom edge.
        let outward = tc - bc;
        let normal = if outward.length_squared() > 1e-12 {
            outward.normalize()
        } else {
            let top_edge = tr - tl;
            if top_edge.length_squared() > 1e-12 {
                Vec2::new(top_edge.y, -top_edge.x).normalize()
            } else {
                Vec2::new(0.0, -1.0)
            }
        };
        let rot_pos = tc + normal * rotate_stem_px;

        [
            (HandleKind::TopLeft, tl),
            (HandleKind::TopCenter, tc),
            (HandleKind::TopRight, tr),
            (HandleKind::CenterLeft, cl),
            (HandleKind::CenterRight, cr),
            (HandleKind::BottomLeft, bl),
            (HandleKind::BottomCenter, bc),
            (HandleKind::BottomRight, br),
            (HandleKind::Rotate, rot_pos),
        ]
    }

    /// Tests whether `point` hits any of the 9 manipulation handles within `radius_px`.
    ///
    /// When multiple handles overlap within `radius_px` (e.g. on very small items),
    /// the handle closest to `point` is returned.
    #[must_use]
    pub fn hit_test_handle(
        &self,
        point: Vec2,
        radius_px: f32,
        rotate_stem_px: f32,
    ) -> Option<HandleKind> {
        if radius_px < 0.0 || !radius_px.is_finite() {
            return None;
        }
        let max_dist_sq = radius_px * radius_px;
        let mut best: Option<(HandleKind, f32)> = None;

        for (kind, pos) in self.handle_positions(rotate_stem_px) {
            let dist_sq = point.distance_squared(pos);
            if dist_sq <= max_dist_sq {
                let is_closer = match best {
                    Some((_, best_sq)) => dist_sq < best_sq,
                    None => true,
                };
                if is_closer {
                    best = Some((kind, dist_sq));
                }
            }
        }

        best.map(|(kind, _)| kind)
    }
}

/// Computes an alignment offset for the given dimensions using OBS edge precedence.
///
/// - Horizontal: `RIGHT` -> `size.x`, `LEFT` -> `0.0`, otherwise `size.x * 0.5`.
/// - Vertical: `BOTTOM` -> `size.y`, `TOP` -> `0.0`, otherwise `size.y * 0.5`.
#[inline]
fn alignment_offset(align: Alignment, size: Vec2) -> Vec2 {
    let x = if align.contains(Alignment::RIGHT) {
        size.x
    } else if !align.contains(Alignment::LEFT) {
        size.x * 0.5
    } else {
        0.0
    };

    let y = if align.contains(Alignment::BOTTOM) {
        size.y
    } else if !align.contains(Alignment::TOP) {
        size.y * 0.5
    } else {
        0.0
    };

    Vec2::new(x, y)
}

impl Transform2D {
    /// Evaluates the full OBS-compatible scene item transform pipeline for a source of
    /// dimensions `source_size` (in source pixels).
    ///
    /// Pipeline stages:
    /// 1. Subtracts [`Self::crop`] from `source_size` (clamped to `>= 1.0` per axis).
    /// 2. Applies [`Self::bounds_type`], [`Self::bounds`], [`Self::bounds_align`], and
    ///    optional [`Self::crop_to_bounds`] overdraw clipping.
    /// 3. Applies item [`Self::alignment`] origin offset.
    /// 4. Builds `draw_matrix = Translate(pos) * RotateZ(rot_rad) * Translate(-origin) * Scale(eff_scale)`
    ///    and unit-quad `box_matrix`.
    #[must_use]
    pub fn compute(&self, source_size: Vec2) -> ComputedTransform {
        let user_crop_x = (self.crop.left.max(0) + self.crop.right.max(0)) as f32;
        let user_crop_y = (self.crop.top.max(0) + self.crop.bottom.max(0)) as f32;
        let cropped_w = (source_size.x - user_crop_x).max(MIN_CROPPED_DIM);
        let cropped_h = (source_size.y - user_crop_y).max(MIN_CROPPED_DIM);

        let mut eff_scale = self.scale;
        let mut origin = Vec2::ZERO;
        let mut bounds_crop = Crop::default();

        let box_scale = if self.bounds_type != BoundsType::None {
            let bounds = Vec2::new(self.bounds.x.max(0.0), self.bounds.y.max(0.0));

            if bounds.x > 0.0 && bounds.y > 0.0 {
                let width = cropped_w * eff_scale.x.abs();
                let height = cropped_h * eff_scale.y.abs();

                if width > 0.0 && height > 0.0 {
                    let item_aspect = width / height;
                    let bounds_aspect = bounds.x / bounds.y;

                    let active_mode = match self.bounds_type {
                        BoundsType::MaxOnly if width > bounds.x || height > bounds.y => {
                            BoundsType::ScaleInner
                        }
                        other => other,
                    };

                    match active_mode {
                        BoundsType::ScaleInner | BoundsType::ScaleOuter => {
                            let mut use_width = bounds_aspect < item_aspect;
                            if self.bounds_type == BoundsType::ScaleOuter {
                                use_width = !use_width;
                            }
                            let mul = if use_width {
                                bounds.x / width
                            } else {
                                bounds.y / height
                            };
                            eff_scale *= mul;
                        }
                        BoundsType::ScaleToWidth => {
                            eff_scale *= bounds.x / width;
                        }
                        BoundsType::ScaleToHeight => {
                            eff_scale *= bounds.y / height;
                        }
                        BoundsType::Stretch => {
                            eff_scale.x = (bounds.x / cropped_w).copysign(eff_scale.x);
                            eff_scale.y = (bounds.y / cropped_h).copysign(eff_scale.y);
                        }
                        BoundsType::MaxOnly | BoundsType::None => {}
                    }
                } else if self.bounds_type == BoundsType::Stretch {
                    eff_scale.x = (bounds.x / cropped_w).copysign(eff_scale.x);
                    eff_scale.y = (bounds.y / cropped_h).copysign(eff_scale.y);
                }

                let scaled_w = cropped_w * eff_scale.x;
                let scaled_h = cropped_h * eff_scale.y;
                let width_diff = bounds.x - scaled_w.abs();
                let height_diff = bounds.y - scaled_h.abs();

                origin += alignment_offset(
                    self.bounds_align,
                    Vec2::new(-width_diff, -height_diff),
                );

                let can_crop_to_bounds = self.crop_to_bounds
                    && matches!(
                        self.bounds_type,
                        BoundsType::ScaleOuter
                            | BoundsType::ScaleToWidth
                            | BoundsType::ScaleToHeight
                    );

                if can_crop_to_bounds
                    && (width_diff < CROP_TO_BOUNDS_EPSILON
                        || height_diff < CROP_TO_BOUNDS_EPSILON)
                {
                    let crop_width = width_diff < CROP_TO_BOUNDS_EPSILON;
                    let crop_flipped = if crop_width {
                        scaled_w < 0.0
                    } else {
                        scaled_h < 0.0
                    };
                    let crop_diff = if crop_width { width_diff } else { height_diff };
                    let crop_scale = if crop_width { eff_scale.x } else { eff_scale.y };
                    let mut crop_origin = if crop_width { origin.x } else { origin.y };

                    let (is_start, is_end) = if crop_width {
                        (
                            self.bounds_align.contains(Alignment::LEFT),
                            self.bounds_align.contains(Alignment::RIGHT),
                        )
                    } else {
                        (
                            self.bounds_align.contains(Alignment::TOP),
                            self.bounds_align.contains(Alignment::BOTTOM),
                        )
                    };

                    if crop_scale.abs() > 1e-12 {
                        let overdraw = (crop_diff / crop_scale).abs();
                        let overdraw_tl = if is_start && !is_end {
                            0.0
                        } else if is_end && !is_start {
                            overdraw
                        } else {
                            overdraw * 0.5
                        };
                        let overdraw_br = overdraw - overdraw_tl;

                        let (crop_tl, crop_br) = if crop_flipped {
                            if !is_start && !is_end {
                                crop_origin *= 2.0;
                            } else if is_start && !is_end {
                                crop_origin -= crop_diff;
                            }
                            (overdraw_br.round() as i32, overdraw_tl.round() as i32)
                        } else {
                            crop_origin = 0.0;
                            (overdraw_tl.round() as i32, overdraw_br.round() as i32)
                        };

                        if crop_width {
                            bounds_crop.left = crop_tl;
                            bounds_crop.right = crop_br;
                            origin.x = crop_origin;
                        } else {
                            bounds_crop.top = crop_tl;
                            bounds_crop.bottom = crop_br;
                            origin.y = crop_origin;
                        }
                    }
                }

                // Keep flipped items anchored inside the bounding box.
                if scaled_w < 0.0 {
                    origin.x += scaled_w;
                }
                if scaled_h < 0.0 {
                    origin.y += scaled_h;
                }
            }

            origin += alignment_offset(self.alignment, bounds);
            bounds
        } else {
            let scaled_box = Vec2::new(cropped_w * eff_scale.x, cropped_h * eff_scale.y);
            origin += alignment_offset(self.alignment, scaled_box);
            scaled_box
        };

        let base_origin = alignment_offset(self.alignment, box_scale);
        let rot_rad = self.rot_deg.to_radians();

        let t_pos = Mat4::from_translation(self.pos.extend(0.0));
        let r_z = Mat4::from_rotation_z(rot_rad);

        let draw_matrix = t_pos
            * r_z
            * Mat4::from_translation((-origin).extend(0.0))
            * Mat4::from_scale(Vec3::new(eff_scale.x, eff_scale.y, 1.0));

        let box_matrix = t_pos
            * r_z
            * Mat4::from_translation((-base_origin).extend(0.0))
            * Mat4::from_scale(Vec3::new(box_scale.x, box_scale.y, 1.0));

        let effective_crop = Crop {
            left: self.crop.left.saturating_add(bounds_crop.left),
            top: self.crop.top.saturating_add(bounds_crop.top),
            right: self.crop.right.saturating_add(bounds_crop.right),
            bottom: self.crop.bottom.saturating_add(bounds_crop.bottom),
        };

        let final_crop_x =
            (effective_crop.left.max(0) + effective_crop.right.max(0)) as f32;
        let final_crop_y =
            (effective_crop.top.max(0) + effective_crop.bottom.max(0)) as f32;
        let final_cropped_w = (source_size.x - final_crop_x).max(MIN_CROPPED_DIM);
        let final_cropped_h = (source_size.y - final_crop_y).max(MIN_CROPPED_DIM);
        let effective_size = Vec2::new(
            final_cropped_w * eff_scale.x.abs(),
            final_cropped_h * eff_scale.y.abs(),
        );

        let corners = [
            box_matrix.transform_point3(Vec3::new(0.0, 0.0, 0.0)).truncate(),
            box_matrix.transform_point3(Vec3::new(1.0, 0.0, 0.0)).truncate(),
            box_matrix.transform_point3(Vec3::new(1.0, 1.0, 0.0)).truncate(),
            box_matrix.transform_point3(Vec3::new(0.0, 1.0, 0.0)).truncate(),
        ];
        let aabb = Aabb::from_points(&corners);

        ComputedTransform {
            draw_matrix,
            box_matrix,
            effective_crop,
            effective_size,
            corners,
            aabb,
        }
    }

    /// Resets the transform to default identity values (`pos = (0, 0)`, `rot = 0`,
    /// `scale = (1, 1)`, `TOP_LEFT` alignment, no bounds, no crop).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Fits the item inside `canvas_size` while preserving its aspect ratio
    /// (OBS `Edit -> Transform -> Fit to screen`).
    pub fn fit_to_screen(&mut self, _source_size: Vec2, canvas_size: Vec2) {
        self.pos = Vec2::ZERO;
        self.rot_deg = 0.0;
        self.scale = Vec2::ONE;
        self.alignment = Alignment::TOP_LEFT;
        self.bounds_type = BoundsType::ScaleInner;
        self.bounds = canvas_size;
        self.bounds_align = Alignment::CENTER;
    }

    /// Stretches the item non-uniformly to fill `canvas_size` completely
    /// (OBS `Edit -> Transform -> Stretch to screen`).
    pub fn stretch_to_screen(&mut self, _source_size: Vec2, canvas_size: Vec2) {
        self.pos = Vec2::ZERO;
        self.rot_deg = 0.0;
        self.scale = Vec2::ONE;
        self.alignment = Alignment::TOP_LEFT;
        self.bounds_type = BoundsType::Stretch;
        self.bounds = canvas_size;
        self.bounds_align = Alignment::CENTER;
    }

    /// Moves the item so its bounding-box AABB is centered on `canvas_size`
    /// (OBS `Edit -> Transform -> Center to screen`).
    pub fn center_to_screen(&mut self, source_size: Vec2, canvas_size: Vec2) {
        let computed = self.compute(source_size);
        let delta = canvas_size * 0.5 - computed.aabb.center();
        self.pos += delta;
    }

    /// Moves the item horizontally so its AABB center aligns with `canvas_size.x * 0.5`
    /// (OBS `Edit -> Transform -> Center Horizontally`).
    pub fn center_horizontally(&mut self, source_size: Vec2, canvas_size: Vec2) {
        let computed = self.compute(source_size);
        self.pos.x += canvas_size.x * 0.5 - computed.aabb.center().x;
    }

    /// Moves the item vertically so its AABB center aligns with `canvas_size.y * 0.5`
    /// (OBS `Edit -> Transform -> Center Vertically`).
    pub fn center_vertically(&mut self, source_size: Vec2, canvas_size: Vec2) {
        let computed = self.compute(source_size);
        self.pos.y += canvas_size.y * 0.5 - computed.aabb.center().y;
    }

    /// Adds `delta_deg` clockwise degrees to [`Self::rot_deg`] and normalizes the
    /// result strictly into `(-360.0, 360.0)`.
    pub fn rotate_by(&mut self, delta_deg: f32) {
        let mut rot = (self.rot_deg + delta_deg) % 360.0;
        if rot == 0.0 {
            // Avoid `-0.0` representation.
            rot = 0.0;
        }
        self.rot_deg = rot;
    }

    /// Mirrors the item horizontally by negating `scale.x`.
    pub fn flip_horizontal(&mut self) {
        self.scale.x = -self.scale.x;
    }

    /// Mirrors the item vertically by negating `scale.y`.
    pub fn flip_vertical(&mut self) {
        self.scale.y = -self.scale.y;
    }

    /// Converts pixel-space coordinates (`pos`, `bounds`, and reference-normalized `scale`)
    /// into resolution-independent coordinates normalized by `canvas_h`.
    ///
    /// If `canvas_h <= 0.0` or non-finite, returns an unchanged clone.
    #[must_use]
    pub fn to_relative(&self, canvas_h: f32) -> Self {
        if canvas_h <= 0.0 || !canvas_h.is_finite() {
            return self.clone();
        }
        let mut out = self.clone();
        out.pos /= canvas_h;
        out.bounds /= canvas_h;
        if self.scale_ref.y > 0.0 && self.scale_ref.y.is_finite() {
            out.scale *= self.scale_ref.y / canvas_h;
        }
        out
    }

    /// Converts height-normalized relative coordinates back into pixel-space coordinates
    /// for a target canvas of height `canvas_h`.
    ///
    /// If `canvas_h <= 0.0` or non-finite, returns an unchanged clone.
    #[must_use]
    pub fn from_relative(&self, canvas_h: f32) -> Self {
        if canvas_h <= 0.0 || !canvas_h.is_finite() {
            return self.clone();
        }
        let mut out = self.clone();
        out.pos *= canvas_h;
        out.bounds *= canvas_h;
        if self.scale_ref.y > 0.0 && self.scale_ref.y.is_finite() {
            out.scale *= canvas_h / self.scale_ref.y;
        }
        out
    }
}

/// Configuration controlling interactive preview snapping and alignment grid behavior.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapConfig {
    /// Master toggle enabling or disabling snapping.
    pub enabled: bool,
    /// Maximum capture distance in canvas pixels for an edge, center, or grid snap.
    pub distance_px: f32,
    /// Snap item edges to canvas boundaries (`0`, `canvas_size.x`, `0`, `canvas_size.y`).
    pub snap_screen_edges: bool,
    /// Snap item edges and center to canvas horizontal and vertical centerlines.
    pub snap_center: bool,
    /// Snap item edges and centers to other scene items' AABB edges and centers.
    pub snap_sources: bool,
    /// Draw the configurable alignment grid overlay on the preview canvas.
    pub show_grid: bool,
    /// Snap item positions and resized edges to the canvas alignment grid divisions.
    pub snap_grid: bool,
    /// Number of equal grid divisions per axis (`2..=32`; e.g. `3` = thirds, `4` = quarters).
    pub grid_divisions: u32,
    /// Rotation angle snap increment in degrees (`0.0` disables magnetic angle snapping; default `15.0`).
    pub angle_snap_deg: f32,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            distance_px: 10.0,
            snap_screen_edges: true,
            snap_center: true,
            snap_sources: true,
            show_grid: false,
            snap_grid: false,
            grid_divisions: 4,
            angle_snap_deg: 15.0,
        }
    }
}

/// Visual alignment guide line produced when a snap triggers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SnapGuide {
    /// Vertical snap guide at the given canvas X coordinate.
    Vertical(f32),
    /// Horizontal snap guide at the given canvas Y coordinate.
    Horizontal(f32),
}

/// Output of [`compute_snap`], providing the position delta and active guide lines.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapResult {
    /// Pixel offset to apply to the dragged item so it lands on the snapped targets.
    pub delta: Vec2,
    /// Visual guide lines for the snapped horizontal and/or vertical axes.
    pub guides: Vec<SnapGuide>,
}

/// Updates `best` if `target` is within `max_dist` of `coord` and strictly closer than
/// any previously recorded snap candidate on this axis.
#[inline]
fn try_snap_axis(coord: f32, target: f32, max_dist: f32, best: &mut Option<(f32, f32)>) {
    let diff = target - coord;
    let dist = diff.abs();
    if dist <= max_dist {
        let should_replace = match *best {
            Some((prev_diff, _)) => dist < prev_diff.abs(),
            None => true,
        };
        if should_replace {
            *best = Some((diff, target));
        }
    }
}

/// Computes snapping adjustments and guide lines for dragging an item with bounding box
/// `item_aabb` over a canvas of `canvas_size` alongside `other_aabbs`.
///
/// X and Y axes are evaluated independently, selecting the closest qualifying target
/// within `cfg.distance_px` across enabled snap categories (screen edges, canvas
/// center, and other source AABBs).
#[must_use]
pub fn compute_snap(
    item_aabb: Aabb,
    canvas_size: Vec2,
    other_aabbs: &[Aabb],
    cfg: &SnapConfig,
) -> SnapResult {
    if !cfg.enabled || cfg.distance_px <= 0.0 || !cfg.distance_px.is_finite() {
        return SnapResult {
            delta: Vec2::ZERO,
            guides: Vec::new(),
        };
    }

    let max_dist = cfg.distance_px;
    let mut best_x: Option<(f32, f32)> = None;
    let mut best_y: Option<(f32, f32)> = None;

    if cfg.snap_screen_edges {
        try_snap_axis(item_aabb.min.x, 0.0, max_dist, &mut best_x);
        try_snap_axis(item_aabb.max.x, canvas_size.x, max_dist, &mut best_x);
        try_snap_axis(item_aabb.min.y, 0.0, max_dist, &mut best_y);
        try_snap_axis(item_aabb.max.y, canvas_size.y, max_dist, &mut best_y);
    }

    if cfg.snap_center {
        let mid_x = canvas_size.x * 0.5;
        let mid_y = canvas_size.y * 0.5;
        let item_center = item_aabb.center();
        try_snap_axis(item_center.x, mid_x, max_dist, &mut best_x);
        try_snap_axis(item_center.y, mid_y, max_dist, &mut best_y);
        // Also snap item edges to the canvas middle for clean 50/50 split layouts.
        try_snap_axis(item_aabb.min.x, mid_x, max_dist, &mut best_x);
        try_snap_axis(item_aabb.max.x, mid_x, max_dist, &mut best_x);
        try_snap_axis(item_aabb.min.y, mid_y, max_dist, &mut best_y);
        try_snap_axis(item_aabb.max.y, mid_y, max_dist, &mut best_y);
    }

    if cfg.snap_sources {
        let item_center = item_aabb.center();
        for other in other_aabbs {
            let other_center = other.center();
            // Vertical guides: flush (min-min, max-max), adjacent (min-max, max-min), and center.
            try_snap_axis(item_aabb.min.x, other.min.x, max_dist, &mut best_x);
            try_snap_axis(item_aabb.min.x, other.max.x, max_dist, &mut best_x);
            try_snap_axis(item_aabb.max.x, other.min.x, max_dist, &mut best_x);
            try_snap_axis(item_aabb.max.x, other.max.x, max_dist, &mut best_x);
            try_snap_axis(item_center.x, other_center.x, max_dist, &mut best_x);

            // Horizontal guides: flush (min-min, max-max), adjacent (min-max, max-min), and center.
            try_snap_axis(item_aabb.min.y, other.min.y, max_dist, &mut best_y);
            try_snap_axis(item_aabb.min.y, other.max.y, max_dist, &mut best_y);
            try_snap_axis(item_aabb.max.y, other.min.y, max_dist, &mut best_y);
            try_snap_axis(item_aabb.max.y, other.max.y, max_dist, &mut best_y);
            try_snap_axis(item_center.y, other_center.y, max_dist, &mut best_y);
        }
    }

    if cfg.snap_grid && cfg.grid_divisions >= 2 {
        let divs = cfg.grid_divisions.clamp(2, 32);
        let item_center = item_aabb.center();
        for i in 1..divs {
            let gx = canvas_size.x * (i as f32 / divs as f32);
            try_snap_axis(item_aabb.min.x, gx, max_dist, &mut best_x);
            try_snap_axis(item_aabb.max.x, gx, max_dist, &mut best_x);
            try_snap_axis(item_center.x, gx, max_dist, &mut best_x);

            let gy = canvas_size.y * (i as f32 / divs as f32);
            try_snap_axis(item_aabb.min.y, gy, max_dist, &mut best_y);
            try_snap_axis(item_aabb.max.y, gy, max_dist, &mut best_y);
            try_snap_axis(item_center.y, gy, max_dist, &mut best_y);
        }
    }

    let mut delta = Vec2::ZERO;
    let mut guides = Vec::new();
    if let Some((dx, guide_x)) = best_x {
        delta.x = dx;
        guides.push(SnapGuide::Vertical(guide_x));
    }
    if let Some((dy, guide_y)) = best_y {
        delta.y = dy;
        guides.push(SnapGuide::Horizontal(guide_y));
    }

    SnapResult { delta, guides }
}

/// Computes snapping adjustments and guide lines for resizing or cropping one or two active
/// moving edges (`edge_x` and/or `edge_y`) against canvas edges, canvas middle, optional
/// alignment grid lines, and other scene sources' edges & centers.
#[must_use]
pub fn compute_resize_snap(
    edge_x: Option<f32>,
    edge_y: Option<f32>,
    canvas_size: Vec2,
    other_aabbs: &[Aabb],
    cfg: &SnapConfig,
) -> SnapResult {
    if !cfg.enabled || cfg.distance_px <= 0.0 || !cfg.distance_px.is_finite() {
        return SnapResult {
            delta: Vec2::ZERO,
            guides: Vec::new(),
        };
    }

    let max_dist = cfg.distance_px;
    let mut best_x: Option<(f32, f32)> = None;
    let mut best_y: Option<(f32, f32)> = None;

    if let Some(ex) = edge_x {
        if cfg.snap_screen_edges {
            try_snap_axis(ex, 0.0, max_dist, &mut best_x);
            try_snap_axis(ex, canvas_size.x, max_dist, &mut best_x);
        }
        if cfg.snap_center {
            try_snap_axis(ex, canvas_size.x * 0.5, max_dist, &mut best_x);
        }
        if cfg.snap_sources {
            for other in other_aabbs {
                try_snap_axis(ex, other.min.x, max_dist, &mut best_x);
                try_snap_axis(ex, other.max.x, max_dist, &mut best_x);
                try_snap_axis(ex, other.center().x, max_dist, &mut best_x);
            }
        }
        if cfg.snap_grid && cfg.grid_divisions >= 2 {
            let divs = cfg.grid_divisions.clamp(2, 32);
            for i in 1..divs {
                let gx = canvas_size.x * (i as f32 / divs as f32);
                try_snap_axis(ex, gx, max_dist, &mut best_x);
            }
        }
    }

    if let Some(ey) = edge_y {
        if cfg.snap_screen_edges {
            try_snap_axis(ey, 0.0, max_dist, &mut best_y);
            try_snap_axis(ey, canvas_size.y, max_dist, &mut best_y);
        }
        if cfg.snap_center {
            try_snap_axis(ey, canvas_size.y * 0.5, max_dist, &mut best_y);
        }
        if cfg.snap_sources {
            for other in other_aabbs {
                try_snap_axis(ey, other.min.y, max_dist, &mut best_y);
                try_snap_axis(ey, other.max.y, max_dist, &mut best_y);
                try_snap_axis(ey, other.center().y, max_dist, &mut best_y);
            }
        }
        if cfg.snap_grid && cfg.grid_divisions >= 2 {
            let divs = cfg.grid_divisions.clamp(2, 32);
            for i in 1..divs {
                let gy = canvas_size.y * (i as f32 / divs as f32);
                try_snap_axis(ey, gy, max_dist, &mut best_y);
            }
        }
    }

    let mut delta = Vec2::ZERO;
    let mut guides = Vec::new();
    if let Some((dx, guide_x)) = best_x {
        delta.x = dx;
        guides.push(SnapGuide::Vertical(guide_x));
    }
    if let Some((dy, guide_y)) = best_y {
        delta.y = dy;
        guides.push(SnapGuide::Horizontal(guide_y));
    }

    SnapResult { delta, guides }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-3;

    fn assert_vec2_approx(actual: Vec2, expected: Vec2) {
        assert!(
            (actual.x - expected.x).abs() < EPS && (actual.y - expected.y).abs() < EPS,
            "expected {expected:?}, got {actual:?}"
        );
    }

    fn transform_pt(m: Mat4, p: Vec2) -> Vec2 {
        m.transform_point3(Vec3::new(p.x, p.y, 0.0)).truncate()
    }

    #[test]
    fn default_and_identity_transform() {
        let t = Transform2D::default();
        assert_eq!(t.pos, Vec2::ZERO);
        assert_eq!(t.rot_deg, 0.0);
        assert_eq!(t.scale, Vec2::ONE);
        assert_eq!(t.alignment, Alignment::TOP_LEFT);
        assert_eq!(t.bounds_type, BoundsType::None);
        assert_eq!(t.bounds, Vec2::ZERO);
        assert_eq!(t.bounds_align, Alignment::CENTER);
        assert!(!t.crop_to_bounds);
        assert_eq!(t.crop, Crop::default());
        assert_eq!(t.scale_ref, Vec2::new(1920.0, 1080.0));

        let c = t.compute(Vec2::new(640.0, 360.0));
        assert_vec2_approx(c.effective_size, Vec2::new(640.0, 360.0));
        assert_vec2_approx(c.corners[0], Vec2::new(0.0, 0.0));
        assert_vec2_approx(c.corners[1], Vec2::new(640.0, 0.0));
        assert_vec2_approx(c.corners[2], Vec2::new(640.0, 360.0));
        assert_vec2_approx(c.corners[3], Vec2::new(0.0, 360.0));
        assert_vec2_approx(c.aabb.min, Vec2::new(0.0, 0.0));
        assert_vec2_approx(c.aabb.max, Vec2::new(640.0, 360.0));
        assert_vec2_approx(transform_pt(c.draw_matrix, Vec2::new(640.0, 360.0)), Vec2::new(640.0, 360.0));
        assert!(c.contains_point(Vec2::new(320.0, 180.0)));
        assert!(!c.contains_point(Vec2::new(641.0, 180.0)));

        // Serde roundtrip check.
        let json = serde_json::to_string(&t).expect("serialize Transform2D");
        let parsed: Transform2D = serde_json::from_str(&json).expect("deserialize Transform2D");
        assert_eq!(parsed, t);
    }

    #[test]
    fn all_nine_alignment_offsets() {
        let src = Vec2::new(200.0, 100.0);
        let anchor = Vec2::new(500.0, 300.0);

        let cases = [
            (Alignment::TOP_LEFT, Vec2::new(500.0, 300.0)),
            (Alignment::TOP, Vec2::new(400.0, 300.0)),
            (Alignment::TOP_RIGHT, Vec2::new(300.0, 300.0)),
            (Alignment::LEFT, Vec2::new(500.0, 250.0)),
            (Alignment::CENTER, Vec2::new(400.0, 250.0)),
            (Alignment::RIGHT, Vec2::new(300.0, 250.0)),
            (Alignment::BOTTOM_LEFT, Vec2::new(500.0, 200.0)),
            (Alignment::BOTTOM, Vec2::new(400.0, 200.0)),
            (Alignment::BOTTOM_RIGHT, Vec2::new(300.0, 200.0)),
        ];

        for (align, expected_tl) in cases {
            let t = Transform2D {
                pos: anchor,
                alignment: align,
                ..Transform2D::default()
            };
            let c = t.compute(src);
            assert_vec2_approx(c.corners[0], expected_tl);
            assert_vec2_approx(c.corners[2], expected_tl + src);
        }
    }

    #[test]
    fn crop_and_overcrop_clamping() {
        let t = Transform2D {
            crop: Crop {
                left: 20,
                top: 10,
                right: 30,
                bottom: 40,
            },
            scale: Vec2::new(2.0, 0.5),
            ..Transform2D::default()
        };
        let c = t.compute(Vec2::new(200.0, 100.0));
        // Cropped: 150 x 50; scaled: 300 x 25.
        assert_vec2_approx(c.effective_size, Vec2::new(300.0, 25.0));
        assert_vec2_approx(c.aabb.max, Vec2::new(300.0, 25.0));
        assert_eq!(c.effective_crop, t.crop);

        // Over-cropping clamps to >= 1.0 source pixel per axis.
        let over = Transform2D {
            crop: Crop {
                left: 500,
                top: 500,
                right: 500,
                bottom: 500,
            },
            ..Transform2D::default()
        };
        let c_over = over.compute(Vec2::new(100.0, 100.0));
        assert_vec2_approx(c_over.effective_size, Vec2::new(1.0, 1.0));
    }

    #[test]
    fn rotation_corners_obb_hit_test_and_handles() {
        // 200x100 box centered at (500, 500), rotated 90 degrees clockwise.
        let t90 = Transform2D {
            pos: Vec2::new(500.0, 500.0),
            rot_deg: 90.0,
            alignment: Alignment::CENTER,
            ..Transform2D::default()
        };
        let c90 = t90.compute(Vec2::new(200.0, 100.0));
        // Local TL=(-100,-50) -> rotated CW 90°: (+50, -100) => (550, 400).
        // Local TR=(+100,-50) -> (+50, +100) => (550, 600).
        // Local BR=(+100,+50) -> (-50, +100) => (450, 600).
        // Local BL=(-100,+50) -> (-50, -100) => (450, 400).
        assert_vec2_approx(c90.corners[0], Vec2::new(550.0, 400.0));
        assert_vec2_approx(c90.corners[1], Vec2::new(550.0, 600.0));
        assert_vec2_approx(c90.corners[2], Vec2::new(450.0, 600.0));
        assert_vec2_approx(c90.corners[3], Vec2::new(450.0, 400.0));
        assert_vec2_approx(c90.aabb.min, Vec2::new(450.0, 400.0));
        assert_vec2_approx(c90.aabb.max, Vec2::new(550.0, 600.0));

        // Outward top-center normal for 90° CW points +X from TopCenter (550, 500).
        let handles = c90.handle_positions(30.0);
        let (_, tc) = handles
            .iter()
            .copied()
            .find(|(k, _)| *k == HandleKind::TopCenter)
            .unwrap();
        let (_, rot_h) = handles
            .iter()
            .copied()
            .find(|(k, _)| *k == HandleKind::Rotate)
            .unwrap();
        assert_vec2_approx(tc, Vec2::new(550.0, 500.0));
        assert_vec2_approx(rot_h, Vec2::new(580.0, 500.0));

        // Hit testing handles.
        assert_eq!(
            c90.hit_test_handle(Vec2::new(582.0, 500.0), 8.0, 30.0),
            Some(HandleKind::Rotate)
        );
        assert_eq!(
            c90.hit_test_handle(Vec2::new(550.0, 400.0), 8.0, 30.0),
            Some(HandleKind::TopLeft)
        );
        assert_eq!(
            c90.hit_test_handle(Vec2::new(500.0, 500.0), 8.0, 30.0),
            None
        );

        // 45° rotated diamond: verify AABB corner is inside AABB but OUTSIDE the exact OBB.
        let t45 = Transform2D {
            pos: Vec2::new(500.0, 500.0),
            rot_deg: 45.0,
            alignment: Alignment::CENTER,
            ..Transform2D::default()
        };
        let c45 = t45.compute(Vec2::new(200.0, 200.0));
        assert!(c45.contains_point(Vec2::new(500.0, 500.0)));
        // Half-diagonal = 100 * sqrt(2) ≈ 141.42; point (500 + 130, 500 + 130) is in AABB
        // but well outside the rotated square.
        let corner_outside = Vec2::new(630.0, 630.0);
        assert!(c45.aabb.contains(corner_outside));
        assert!(!c45.contains_point(corner_outside));
    }

    #[test]
    fn all_seven_bounds_types() {
        let src_wide = Vec2::new(1920.0, 1080.0);
        let bounds_sq = Vec2::new(1000.0, 1000.0);

        // 1. None: ignores bounds entirely.
        let c_none = Transform2D {
            bounds_type: BoundsType::None,
            bounds: bounds_sq,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_none.effective_size, src_wide);

        // 2. Stretch: exact bounds dimensions.
        let c_stretch = Transform2D {
            bounds_type: BoundsType::Stretch,
            bounds: bounds_sq,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_stretch.effective_size, bounds_sq);
        assert_vec2_approx(transform_pt(c_stretch.draw_matrix, src_wide), bounds_sq);

        // 3. ScaleInner: fits inside 1000x1000 => 1000 x 562.5, centered vertically.
        let c_inner = Transform2D {
            bounds_type: BoundsType::ScaleInner,
            bounds: bounds_sq,
            bounds_align: Alignment::CENTER,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_inner.effective_size, Vec2::new(1000.0, 562.5));
        assert_vec2_approx(
            transform_pt(c_inner.draw_matrix, Vec2::ZERO),
            Vec2::new(0.0, 218.75),
        );
        assert_vec2_approx(
            transform_pt(c_inner.draw_matrix, src_wide),
            Vec2::new(1000.0, 781.25),
        );

        // 4. ScaleOuter (no crop_to_bounds): covers 1000x1000 => 1777.78 x 1000.
        let c_outer = Transform2D {
            bounds_type: BoundsType::ScaleOuter,
            bounds: bounds_sq,
            bounds_align: Alignment::CENTER,
            crop_to_bounds: false,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(
            c_outer.effective_size,
            Vec2::new(1920.0 * (1000.0 / 1080.0), 1000.0),
        );
        assert!(c_outer.effective_crop.is_zero());

        // 5. ScaleToWidth: width matches 960, height scales proportionally to 540.
        let c_width = Transform2D {
            bounds_type: BoundsType::ScaleToWidth,
            bounds: Vec2::new(960.0, 1000.0),
            bounds_align: Alignment::TOP,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_width.effective_size, Vec2::new(960.0, 540.0));
        assert_vec2_approx(transform_pt(c_width.draw_matrix, Vec2::ZERO), Vec2::ZERO);

        // 6. ScaleToHeight: height matches 540, width scales proportionally to 960.
        let c_height = Transform2D {
            bounds_type: BoundsType::ScaleToHeight,
            bounds: Vec2::new(1000.0, 540.0),
            bounds_align: Alignment::RIGHT,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_height.effective_size, Vec2::new(960.0, 540.0));
        assert_vec2_approx(
            transform_pt(c_height.draw_matrix, Vec2::ZERO),
            Vec2::new(40.0, 0.0),
        );

        // 7a. MaxOnly when source is smaller than bounds: no upscaling.
        let small = Vec2::new(640.0, 480.0);
        let c_max_small = Transform2D {
            bounds_type: BoundsType::MaxOnly,
            bounds: bounds_sq,
            bounds_align: Alignment::CENTER,
            ..Transform2D::default()
        }
        .compute(small);
        assert_vec2_approx(c_max_small.effective_size, small);
        assert_vec2_approx(
            transform_pt(c_max_small.draw_matrix, Vec2::ZERO),
            Vec2::new(180.0, 260.0),
        );

        // 7b. MaxOnly when source exceeds bounds: scales down like ScaleInner.
        let c_max_large = Transform2D {
            bounds_type: BoundsType::MaxOnly,
            bounds: bounds_sq,
            bounds_align: Alignment::CENTER,
            ..Transform2D::default()
        }
        .compute(src_wide);
        assert_vec2_approx(c_max_large.effective_size, Vec2::new(1000.0, 562.5));
    }

    #[test]
    fn crop_to_bounds_alignments_and_flips() {
        let src = Vec2::new(1920.0, 1080.0);
        let bounds = Vec2::new(1000.0, 1000.0);

        // ScaleOuter + CENTER: overdraw is 840px horizontally -> 420 left, 420 right.
        let c_center = Transform2D {
            bounds_type: BoundsType::ScaleOuter,
            bounds,
            bounds_align: Alignment::CENTER,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(src);
        assert_eq!(c_center.effective_crop, Crop { left: 420, top: 0, right: 420, bottom: 0 });
        assert_vec2_approx(c_center.effective_size, bounds);
        assert_vec2_approx(transform_pt(c_center.draw_matrix, Vec2::ZERO), Vec2::ZERO);
        assert_vec2_approx(transform_pt(c_center.draw_matrix, Vec2::new(1080.0, 1080.0)), bounds);

        // ScaleOuter + LEFT: keeps left side, crops 840px from right.
        let c_left = Transform2D {
            bounds_type: BoundsType::ScaleOuter,
            bounds,
            bounds_align: Alignment::LEFT,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(src);
        assert_eq!(c_left.effective_crop, Crop { left: 0, top: 0, right: 840, bottom: 0 });
        assert_vec2_approx(c_left.effective_size, bounds);

        // ScaleOuter + RIGHT: keeps right side, crops 840px from left.
        let c_right = Transform2D {
            bounds_type: BoundsType::ScaleOuter,
            bounds,
            bounds_align: Alignment::RIGHT,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(src);
        assert_eq!(c_right.effective_crop, Crop { left: 840, top: 0, right: 0, bottom: 0 });

        // ScaleToWidth with tall source overflows vertically: crops top/bottom.
        let c_vert = Transform2D {
            bounds_type: BoundsType::ScaleToWidth,
            bounds: Vec2::new(500.0, 200.0),
            bounds_align: Alignment::BOTTOM,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(Vec2::new(500.0, 500.0));
        assert_eq!(c_vert.effective_crop, Crop { left: 0, top: 300, right: 0, bottom: 0 });
        assert_vec2_approx(c_vert.effective_size, Vec2::new(500.0, 200.0));

        // ScaleToHeight with horizontal flip swaps left/right crop and stays inside bounds.
        let c_flip = Transform2D {
            scale: Vec2::new(-1.0, 1.0),
            bounds_type: BoundsType::ScaleToHeight,
            bounds: Vec2::new(100.0, 100.0),
            bounds_align: Alignment::LEFT,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(Vec2::new(200.0, 100.0));
        assert_eq!(c_flip.effective_crop, Crop { left: 100, top: 0, right: 0, bottom: 0 });
        // Cropped width is 100; flipped draw_matrix maps x=0 -> 100 and x=100 -> 0.
        assert_vec2_approx(transform_pt(c_flip.draw_matrix, Vec2::new(0.0, 0.0)), Vec2::new(100.0, 0.0));
        assert_vec2_approx(transform_pt(c_flip.draw_matrix, Vec2::new(100.0, 100.0)), Vec2::new(0.0, 100.0));

        // crop_to_bounds has no effect on ScaleInner.
        let c_inner = Transform2D {
            bounds_type: BoundsType::ScaleInner,
            bounds,
            crop_to_bounds: true,
            ..Transform2D::default()
        }
        .compute(src);
        assert!(c_inner.effective_crop.is_zero());
    }

    #[test]
    fn transform_shortcuts_fit_stretch_center_rotate_flip_reset() {
        let canvas = Vec2::new(1920.0, 1080.0);
        let src = Vec2::new(640.0, 480.0);

        let mut t = Transform2D::default();
        t.fit_to_screen(src, canvas);
        let c_fit = t.compute(src);
        assert_eq!(t.bounds_type, BoundsType::ScaleInner);
        assert_vec2_approx(c_fit.effective_size, Vec2::new(1440.0, 1080.0));
        assert_vec2_approx(c_fit.aabb.min, Vec2::ZERO);
        assert_vec2_approx(c_fit.aabb.max, canvas);

        t.stretch_to_screen(src, canvas);
        let c_stretch = t.compute(src);
        assert_eq!(t.bounds_type, BoundsType::Stretch);
        assert_vec2_approx(c_stretch.effective_size, canvas);

        t.reset();
        assert_eq!(t, Transform2D::default());

        // Center shortcuts on a rotated, offset item.
        t.pos = Vec2::new(123.0, 45.0);
        t.rot_deg = 30.0;
        t.center_horizontally(src, canvas);
        let c_ch = t.compute(src);
        assert!((c_ch.aabb.center().x - 960.0).abs() < EPS);
        assert!((t.pos.y - 45.0).abs() < EPS);

        t.center_vertically(src, canvas);
        let c_cv = t.compute(src);
        assert!((c_cv.aabb.center().x - 960.0).abs() < EPS);
        assert!((c_cv.aabb.center().y - 540.0).abs() < EPS);

        t.pos = Vec2::new(10.0, 20.0);
        t.center_to_screen(src, canvas);
        assert_vec2_approx(t.compute(src).aabb.center(), canvas * 0.5);

        // Rotation normalization to (-360, 360).
        t.rot_deg = 270.0;
        t.rotate_by(90.0);
        assert_eq!(t.rot_deg, 0.0);
        t.rotate_by(450.0);
        assert_eq!(t.rot_deg, 90.0);
        t.rotate_by(-450.0);
        assert_eq!(t.rot_deg, 0.0);
        t.rotate_by(-90.0);
        assert_eq!(t.rot_deg, -90.0);
        t.rotate_by(-300.0);
        assert_eq!(t.rot_deg, -30.0);

        // Flips.
        t.scale = Vec2::new(1.5, 2.0);
        t.flip_horizontal();
        assert_eq!(t.scale, Vec2::new(-1.5, 2.0));
        t.flip_vertical();
        assert_eq!(t.scale, Vec2::new(-1.5, -2.0));
    }

    #[test]
    fn relative_coordinate_conversion_and_rescaling() {
        let t = Transform2D {
            pos: Vec2::new(480.0, 270.0),
            scale: Vec2::new(1.0, 1.0),
            bounds: Vec2::new(960.0, 540.0),
            scale_ref: Vec2::new(1920.0, 1080.0),
            ..Transform2D::default()
        };

        // Exact roundtrip at same canvas height.
        let rel = t.to_relative(1080.0);
        let back = rel.from_relative(1080.0);
        assert_vec2_approx(back.pos, t.pos);
        assert_vec2_approx(back.scale, t.scale);
        assert_vec2_approx(back.bounds, t.bounds);

        // Rescaling from 1080p to 4K (2160p) doubles pixel values and scale.
        let four_k = rel.from_relative(2160.0);
        assert_vec2_approx(four_k.pos, Vec2::new(960.0, 540.0));
        assert_vec2_approx(four_k.bounds, Vec2::new(1920.0, 1080.0));
        assert_vec2_approx(four_k.scale, Vec2::new(2.0, 2.0));

        // Guard against invalid canvas height.
        assert_eq!(t.to_relative(0.0), t);
        assert_eq!(t.from_relative(-100.0), t);
    }

    #[test]
    fn aabb_helpers() {
        let empty = Aabb::from_points(&[]);
        assert_eq!(empty.min, Vec2::ZERO);
        assert_eq!(empty.max, Vec2::ZERO);
        assert_eq!(empty.width(), 0.0);
        assert_eq!(empty.height(), 0.0);

        let a = Aabb::from_points(&[
            Vec2::new(10.0, 50.0),
            Vec2::new(110.0, 20.0),
            Vec2::new(40.0, 80.0),
        ]);
        assert_eq!(a.min, Vec2::new(10.0, 20.0));
        assert_eq!(a.max, Vec2::new(110.0, 80.0));
        assert_eq!(a.width(), 100.0);
        assert_eq!(a.height(), 60.0);
        assert_eq!(a.center(), Vec2::new(60.0, 50.0));
        assert!(a.contains(Vec2::new(10.0, 20.0)));
        assert!(a.contains(Vec2::new(60.0, 50.0)));
        assert!(!a.contains(Vec2::new(9.9, 50.0)));

        let b = Aabb {
            min: Vec2::new(100.0, 70.0),
            max: Vec2::new(200.0, 150.0),
        };
        let c = Aabb {
            min: Vec2::new(120.0, 20.0),
            max: Vec2::new(200.0, 80.0),
        };
        assert!(a.intersects(&b));
        assert!(!a.intersects(&c));
    }

    #[test]
    fn snapping_screen_edges_center_and_sources() {
        let canvas = Vec2::new(1920.0, 1080.0);
        let cfg = SnapConfig::default();

        // Disabled returns zero delta and no guides.
        let disabled = SnapConfig {
            enabled: false,
            ..SnapConfig::default()
        };
        let r_off = compute_snap(
            Aabb {
                min: Vec2::new(4.0, 3.0),
                max: Vec2::new(204.0, 103.0),
            },
            canvas,
            &[],
            &disabled,
        );
        assert_eq!(r_off.delta, Vec2::ZERO);
        assert!(r_off.guides.is_empty());

        // Top-left screen corner snap (both axes simultaneously).
        let r_tl = compute_snap(
            Aabb {
                min: Vec2::new(6.0, -4.0),
                max: Vec2::new(206.0, 96.0),
            },
            canvas,
            &[],
            &cfg,
        );
        assert_vec2_approx(r_tl.delta, Vec2::new(-6.0, 4.0));
        assert_eq!(r_tl.guides, vec![SnapGuide::Vertical(0.0), SnapGuide::Horizontal(0.0)]);

        // Bottom-right screen corner snap.
        let r_br = compute_snap(
            Aabb {
                min: Vec2::new(1715.0, 985.0),
                max: Vec2::new(1915.0, 1085.0),
            },
            canvas,
            &[],
            &cfg,
        );
        assert_vec2_approx(r_br.delta, Vec2::new(5.0, -5.0));
        assert_eq!(
            r_br.guides,
            vec![SnapGuide::Vertical(1920.0), SnapGuide::Horizontal(1080.0)]
        );

        // Canvas center snap (center of item at (953, 547), within 10px of (960, 540)).
        let r_center = compute_snap(
            Aabb {
                min: Vec2::new(853.0, 447.0),
                max: Vec2::new(1053.0, 647.0),
            },
            canvas,
            &[],
            &cfg,
        );
        assert_vec2_approx(r_center.delta, Vec2::new(7.0, -7.0));
        assert_eq!(
            r_center.guides,
            vec![SnapGuide::Vertical(960.0), SnapGuide::Horizontal(540.0)]
        );

        // Source-to-source snapping: item left edge near other's right edge, top flush with other's top.
        let other = Aabb {
            min: Vec2::new(300.0, 200.0),
            max: Vec2::new(500.0, 400.0),
        };
        let dragged = Aabb {
            min: Vec2::new(506.0, 196.0),
            max: Vec2::new(706.0, 296.0),
        };
        let r_src = compute_snap(dragged, canvas, &[other], &cfg);
        assert_vec2_approx(r_src.delta, Vec2::new(-6.0, 4.0));
        assert_eq!(
            r_src.guides,
            vec![SnapGuide::Vertical(500.0), SnapGuide::Horizontal(200.0)]
        );

        // Closest candidate wins when both screen edge (8px away) and source edge (2px away) are in range.
        let near_edge_src = Aabb {
            min: Vec2::new(10.0, 300.0),
            max: Vec2::new(200.0, 400.0),
        };
        let r_closest = compute_snap(
            Aabb {
                min: Vec2::new(8.0, 700.0),
                max: Vec2::new(108.0, 800.0),
            },
            canvas,
            &[near_edge_src],
            &cfg,
        );
        assert_vec2_approx(r_closest.delta, Vec2::new(2.0, 0.0));
        assert_eq!(r_closest.guides, vec![SnapGuide::Vertical(10.0)]);

        // Out-of-range produces no snap.
        let r_miss = compute_snap(
            Aabb {
                min: Vec2::new(100.0, 100.0),
                max: Vec2::new(150.0, 150.0),
            },
            canvas,
            &[other],
            &cfg,
        );
        assert_eq!(r_miss.delta, Vec2::ZERO);
        assert!(r_miss.guides.is_empty());
    }

    #[test]
    fn resize_and_grid_snapping_hit_edges_middle_grid_and_sources() {
        let canvas = Vec2::new(1920.0, 1080.0);
        let cfg = SnapConfig {
            snap_grid: true,
            grid_divisions: 4, // X: 480, 960, 1440; Y: 270, 540, 810
            ..SnapConfig::default()
        };

        // Resize right edge near canvas center (960) and bottom edge near 3/4 grid line (810).
        let res = compute_resize_snap(Some(954.0), Some(816.0), canvas, &[], &cfg);
        assert_vec2_approx(res.delta, Vec2::new(6.0, -6.0));
        assert_eq!(
            res.guides,
            vec![SnapGuide::Vertical(960.0), SnapGuide::Horizontal(810.0)]
        );

        // Resize edge near canvas edge (1920) & grid line (270).
        let res_edge = compute_resize_snap(Some(1914.0), Some(265.0), canvas, &[], &cfg);
        assert_vec2_approx(res_edge.delta, Vec2::new(6.0, 5.0));
        assert_eq!(
            res_edge.guides,
            vec![SnapGuide::Vertical(1920.0), SnapGuide::Horizontal(270.0)]
        );

        // Dragging item edge to canvas horizontal/vertical middle (split-screen).
        let split = compute_snap(
            Aabb {
                min: Vec2::new(0.0, 0.0),
                max: Vec2::new(956.0, 545.0),
            },
            canvas,
            &[],
            &SnapConfig::default(),
        );
        assert_vec2_approx(split.delta, Vec2::new(0.0, 0.0));
        assert_eq!(
            split.guides,
            vec![SnapGuide::Vertical(0.0), SnapGuide::Horizontal(0.0)]
        );

        // Item placed with left edge at 955 snaps cleanly to canvas middle X = 960.
        let right_half = compute_snap(
            Aabb {
                min: Vec2::new(955.0, 100.0),
                max: Vec2::new(1500.0, 400.0),
            },
            canvas,
            &[],
            &SnapConfig::default(),
        );
        assert_vec2_approx(right_half.delta, Vec2::new(5.0, 0.0));
        assert_eq!(right_half.guides, vec![SnapGuide::Vertical(960.0)]);

        // Move item near 1/4 grid line (480, 270) when snap_grid is enabled.
        let grid_move = compute_snap(
            Aabb {
                min: Vec2::new(485.0, 266.0),
                max: Vec2::new(685.0, 366.0),
            },
            canvas,
            &[],
            &cfg,
        );
        assert_vec2_approx(grid_move.delta, Vec2::new(-5.0, 4.0));
        assert_eq!(
            grid_move.guides,
            vec![SnapGuide::Vertical(480.0), SnapGuide::Horizontal(270.0)]
        );
    }
}
