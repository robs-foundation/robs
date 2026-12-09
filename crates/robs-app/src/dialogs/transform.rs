//! Non-modal Edit Transform dialog operating on the currently selected [`robs_core::SceneItem`].
//!
//! Matches OBS Studio's 3-card Edit Transform layout:
//! - **Card 1**: Position X/Y, Scale X/Y, Rotation (`-360..=360 deg`), and a 3x3
//!   Positional Alignment button grid covering all 9 [`Alignment`] combinations.
//! - **Card 2**: Bounding Box Type dropdown, Bounds W/H, Crop to Bounding Box toggle,
//!   and a 3x3 Bounds Alignment button grid.
//! - **Card 3**: Crop Left / Right / Top / Bottom pixel insets.
//! - **Footer**: `Reset` and `Close`.

use egui::{Color32, RichText, Sense, Stroke, StrokeKind, Vec2};
use robs_core::{Alignment, BoundsType, SceneId, SceneItemId, Transform2D};

use crate::i18n::{active_language, tr};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{PRIMARY, TEXT_MUTED, YELLOW};

/// Complete 3x3 visual alignment grid in row-major order `(row 0..3, col 0..3)`
/// mapping every button cell to its exact [`Alignment`] bitflags, short ASCII code, and tooltip label.
pub const ALIGNMENT_GRID: [[(Alignment, &str, &str); 3]; 3] = [
    [
        (Alignment::TOP_LEFT, "TL", "Top Left"),
        (Alignment::TOP, "TC", "Top Center"),
        (Alignment::TOP_RIGHT, "TR", "Top Right"),
    ],
    [
        (Alignment::LEFT, "CL", "Center Left"),
        (Alignment::CENTER, "C", "Center"),
        (Alignment::RIGHT, "CR", "Center Right"),
    ],
    [
        (Alignment::BOTTOM_LEFT, "BL", "Bottom Left"),
        (Alignment::BOTTOM, "BC", "Bottom Center"),
        (Alignment::BOTTOM_RIGHT, "BR", "Bottom Right"),
    ],
];

/// All 7 [`BoundsType`] modes in OBS display order.
pub const ALL_BOUNDS_TYPES: &[(BoundsType, &str)] = &[
    (BoundsType::None, "No bounds"),
    (BoundsType::Stretch, "Stretch to bounds"),
    (BoundsType::ScaleInner, "Scale to inner bounds"),
    (BoundsType::ScaleOuter, "Scale to outer bounds"),
    (BoundsType::ScaleToWidth, "Scale to width of bounds"),
    (BoundsType::ScaleToHeight, "Scale to height of bounds"),
    (BoundsType::MaxOnly, "Maximum size only"),
];

/// Returns the `(row, col)` cell in [`ALIGNMENT_GRID`] corresponding to `alignment`.
///
/// Opposing edge flags (such as `LEFT | RIGHT`) normalize to the center column/row,
/// matching [`Alignment::normalized_offset`].
#[must_use]
pub fn alignment_to_grid_cell(alignment: Alignment) -> (usize, usize) {
    let left = alignment.contains(Alignment::LEFT);
    let right = alignment.contains(Alignment::RIGHT);
    let col = match (left, right) {
        (true, false) => 0,
        (false, true) => 2,
        _ => 1,
    };

    let top = alignment.contains(Alignment::TOP);
    let bottom = alignment.contains(Alignment::BOTTOM);
    let row = match (top, bottom) {
        (true, false) => 0,
        (false, true) => 2,
        _ => 1,
    };

    (row, col)
}

/// Returns the canonical [`Alignment`] for grid cell `(row, col)` (clamped to `0..=2`).
#[must_use]
pub fn grid_cell_to_alignment(row: usize, col: usize) -> Alignment {
    ALIGNMENT_GRID[row.min(2)][col.min(2)].0
}

/// Returns the human-readable label for a [`BoundsType`].
#[must_use]
pub const fn bounds_type_label(bt: BoundsType) -> &'static str {
    match bt {
        BoundsType::None => "No bounds",
        BoundsType::Stretch => "Stretch to bounds",
        BoundsType::ScaleInner => "Scale to inner bounds",
        BoundsType::ScaleOuter => "Scale to outer bounds",
        BoundsType::ScaleToWidth => "Scale to width of bounds",
        BoundsType::ScaleToHeight => "Scale to height of bounds",
        BoundsType::MaxOnly => "Maximum size only",
    }
}

/// Returns `true` if `bounds_type` supports the `Crop to Bounding Box` option.
#[must_use]
pub const fn supports_crop_to_bounds(bounds_type: BoundsType) -> bool {
    matches!(
        bounds_type,
        BoundsType::ScaleOuter | BoundsType::ScaleToWidth | BoundsType::ScaleToHeight
    )
}

/// Snapshot of the currently selected scene item for transform editing.
struct SelectedItemSnapshot {
    scene_id: SceneId,
    item_id: SceneItemId,
    name: String,
    locked: bool,
    transform: Transform2D,
}

/// Renders the non-modal Edit Transform window when `ui_state.show_transform_dialog` is `true`.
pub fn render_transform_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let selected: Option<SelectedItemSnapshot> = {
        let engine = runtime.engine.read();
        engine.active_edit_scene_id().and_then(|scene_id| {
            let scene = engine.get_scene(scene_id)?;
            let item = scene.selected_items().into_iter().next()?;
            Some(SelectedItemSnapshot {
                scene_id,
                item_id: item.id,
                name: item.name.clone(),
                locked: item.locked,
                transform: item.transform.clone(),
            })
        })
    };

    let lang = active_language(ctx);
    let mut open = ui_state.show_transform_dialog;
    let mut close_clicked = false;
    let mut reset_clicked = false;
    let mut updated_transform: Option<(SceneId, SceneItemId, Transform2D)> = None;

    egui::Window::new(tr(lang, "Scene Item Transform"))
        .id(egui::Id::unique("robs_edit_transform_window"))
        .open(&mut open)
        .resizable(true)
        .constrain(true)
        .collapsible(false)
        .default_size(Vec2::new(490.0, 560.0))
        .min_size(Vec2::new(420.0, 400.0))
        .show(ctx, |ui| {
            let footer_height = crate::dialogs::dialog_footer_height(ui);

            egui::Panel::bottom("robs_transform_footer")
                .exact_size(footer_height)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let can_reset = selected.as_ref().is_some_and(|s| !s.locked);
                        if ui
                            .add_enabled(can_reset, egui::Button::new(tr(lang, "Reset")))
                            .clicked()
                        {
                            reset_clicked = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(8)))
                .show(ui, |ui| {
                let Some(sel) = &selected else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(tr(
                                lang,
                                "Select a scene item in the canvas or Sources dock to edit its transform.",
                            ))
                            .color(TEXT_MUTED),
                        );
                    });
                    return;
                };

                ui.horizontal(|ui| {
                    ui.label(RichText::new(&sel.name).strong());
                    if sel.locked {
                        ui.label(RichText::new(tr(lang, "(Locked)")).small().color(YELLOW));
                    }
                });
                ui.separator();

                let mut tf = sel.transform.clone();
                let mut changed = false;

                egui::ScrollArea::vertical()
                    .id_salt("robs_transform_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_enabled_ui(!sel.locked, |ui| {
                            // Card 1: Position, Rotation, Scale & 3x3 Positional Alignment
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(
                                    RichText::new(tr(lang, "Position, Rotation & Scale")).strong(),
                                );
                                ui.add_space(4.0);

                                ui.horizontal(|ui| {
                                    egui::Grid::new("transform_card1_grid")
                                        .num_columns(3)
                                        .spacing([10.0, 6.0])
                                        .show(ui, |ui| {
                                            ui.label(tr(lang, "Position:"));
                                            changed |= ui
                                                .add(
                                                    egui::DragValue::new(&mut tf.pos.x)
                                                        .speed(1.0)
                                                        .prefix("X: ")
                                                        .suffix(" px")
                                                        .fixed_decimals(1),
                                                )
                                                .changed();
                                            changed |= ui
                                                .add(
                                                    egui::DragValue::new(&mut tf.pos.y)
                                                        .speed(1.0)
                                                        .prefix("Y: ")
                                                        .suffix(" px")
                                                        .fixed_decimals(1),
                                                )
                                                .changed();
                                            ui.end_row();

                                            ui.label(tr(lang, "Scale:"));
                                            changed |= ui
                                                .add(
                                                    egui::DragValue::new(&mut tf.scale.x)
                                                        .speed(0.01)
                                                        .prefix("X: ")
                                                        .fixed_decimals(3),
                                                )
                                                .changed();
                                            changed |= ui
                                                .add(
                                                    egui::DragValue::new(&mut tf.scale.y)
                                                        .speed(0.01)
                                                        .prefix("Y: ")
                                                        .fixed_decimals(3),
                                                )
                                                .changed();
                                            ui.end_row();

                                            ui.label(tr(lang, "Rotation:"));
                                            changed |= ui
                                                .add(
                                                    egui::DragValue::new(&mut tf.rot_deg)
                                                        .speed(0.5)
                                                        .range(-360.0..=360.0)
                                                        .suffix(" deg")
                                                        .fixed_decimals(1),
                                                )
                                                .changed();
                                            ui.horizontal(|ui| {
                                                if ui.small_button(tr(lang, "Flip H")).clicked() {
                                                    tf.flip_horizontal();
                                                    changed = true;
                                                }
                                                if ui.small_button(tr(lang, "Flip V")).clicked() {
                                                    tf.flip_vertical();
                                                    changed = true;
                                                }
                                            });
                                            ui.end_row();
                                        });

                                    ui.add_space(12.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(tr(lang, "Alignment"))
                                                .small()
                                                .color(TEXT_MUTED),
                                        );
                                        if render_alignment_grid(
                                            ui,
                                            "pos_align_grid",
                                            &mut tf.alignment,
                                        ) {
                                            changed = true;
                                        }
                                    });
                                });
                            });

                            ui.add_space(8.0);

                            // Card 2: Bounding Box & 3x3 Bounds Alignment
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(RichText::new(tr(lang, "Bounding Box")).strong());
                                ui.add_space(4.0);

                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        egui::Grid::new("transform_card2_grid")
                                            .num_columns(2)
                                            .spacing([10.0, 6.0])
                                            .show(ui, |ui| {
                                                ui.label(tr(lang, "Type:"));
                                                egui::ComboBox::from_id_salt("transform_bounds_type")
                                                    .selected_text(tr(
                                                        lang,
                                                        bounds_type_label(tf.bounds_type),
                                                    ))
                                                    .width(190.0)
                                                    .show_ui(ui, |ui| {
                                                        for &(bt, label) in ALL_BOUNDS_TYPES {
                                                            if ui
                                                                .selectable_value(
                                                                    &mut tf.bounds_type,
                                                                    bt,
                                                                    tr(lang, label),
                                                                )
                                                                .changed()
                                                            {
                                                                changed = true;
                                                            }
                                                        }
                                                    });
                                                ui.end_row();

                                                let has_bounds = tf.bounds_type != BoundsType::None;
                                                ui.label(tr(lang, "Size:"));
                                                ui.add_enabled_ui(has_bounds, |ui| {
                                                    ui.horizontal(|ui| {
                                                        changed |= ui
                                                            .add(
                                                                egui::DragValue::new(&mut tf.bounds.x)
                                                                    .speed(1.0)
                                                                    .range(0.0..=16_384.0)
                                                                    .prefix("W: ")
                                                                    .suffix(" px")
                                                                    .fixed_decimals(0),
                                                            )
                                                            .changed();
                                                        changed |= ui
                                                            .add(
                                                                egui::DragValue::new(&mut tf.bounds.y)
                                                                    .speed(1.0)
                                                                    .range(0.0..=16_384.0)
                                                                    .prefix("H: ")
                                                                    .suffix(" px")
                                                                    .fixed_decimals(0),
                                                            )
                                                            .changed();
                                                    });
                                                });
                                                ui.end_row();
                                            });

                                        ui.add_space(4.0);
                                        let crop_allowed = supports_crop_to_bounds(tf.bounds_type);
                                        ui.add_enabled_ui(crop_allowed, |ui| {
                                            if ui
                                                .checkbox(
                                                    &mut tf.crop_to_bounds,
                                                    tr(lang, "Crop to Bounding Box"),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        });
                                    });

                                    ui.add_space(12.0);
                                    ui.add_enabled_ui(tf.bounds_type != BoundsType::None, |ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(tr(lang, "Bounds Align"))
                                                    .small()
                                                    .color(TEXT_MUTED),
                                            );
                                            if render_alignment_grid(
                                                ui,
                                                "bounds_align_grid",
                                                &mut tf.bounds_align,
                                            ) {
                                                changed = true;
                                            }
                                        });
                                    });
                                });
                            });

                            ui.add_space(8.0);

                            // Card 3: Crop Left / Right / Top / Bottom
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 2.0).max(0.0));
                                ui.label(RichText::new(tr(lang, "Crop")).strong());
                                ui.add_space(4.0);

                                egui::Grid::new("transform_crop_grid")
                                    .num_columns(4)
                                    .spacing([10.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(tr(lang, "Left:"));
                                        changed |= ui
                                            .add(
                                                egui::DragValue::new(&mut tf.crop.left)
                                                    .speed(1)
                                                    .range(0..=8192)
                                                    .suffix(" px"),
                                            )
                                            .changed();
                                        ui.label(tr(lang, "Right:"));
                                        changed |= ui
                                            .add(
                                                egui::DragValue::new(&mut tf.crop.right)
                                                    .speed(1)
                                                    .range(0..=8192)
                                                    .suffix(" px"),
                                            )
                                            .changed();
                                        ui.end_row();

                                        ui.label(tr(lang, "Top:"));
                                        changed |= ui
                                            .add(
                                                egui::DragValue::new(&mut tf.crop.top)
                                                    .speed(1)
                                                    .range(0..=8192)
                                                    .suffix(" px"),
                                            )
                                            .changed();
                                        ui.label(tr(lang, "Bottom:"));
                                        changed |= ui
                                            .add(
                                                egui::DragValue::new(&mut tf.crop.bottom)
                                                    .speed(1)
                                                    .range(0..=8192)
                                                    .suffix(" px"),
                                            )
                                            .changed();
                                        ui.end_row();
                                    });
                            });
                        });
                    });

                if reset_clicked {
                    let mut default_tf = Transform2D::default();
                    default_tf.scale_ref = sel.transform.scale_ref;
                    updated_transform = Some((sel.scene_id, sel.item_id, default_tf));
                } else if changed {
                    updated_transform = Some((sel.scene_id, sel.item_id, tf));
                }
            });
        });

    if let Some((scene_id, item_id, tf)) = updated_transform {
        let mut engine = runtime.engine.write();
        let _ = engine.set_item_transform(scene_id, item_id, tf);
    }

    if !open || close_clicked {
        ui_state.show_transform_dialog = false;
        runtime.save_all_async();
    }
}

/// Renders an interactive 3x3 alignment picker button grid using crisp vector anchor icons.
///
/// Returns `true` if `alignment` changed.
fn render_alignment_grid(
    ui: &mut egui::Ui,
    grid_id: &str,
    alignment: &mut Alignment,
) -> bool {
    let lang = active_language(ui.ctx());
    let mut changed = false;
    let active_cell = alignment_to_grid_cell(*alignment);

    egui::Grid::new(grid_id)
        .num_columns(3)
        .spacing([3.0, 3.0])
        .show(ui, |ui| {
            for (row_idx, row) in ALIGNMENT_GRID.iter().enumerate() {
                for (col_idx, &(cell_align, _code, tooltip)) in row.iter().enumerate() {
                    let is_selected = active_cell == (row_idx, col_idx);
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
                    let visuals = ui.style().interact(&resp);
                    let fill = if is_selected {
                        PRIMARY
                    } else {
                        visuals.bg_fill
                    };
                    ui.painter().rect(
                        rect,
                        visuals.corner_radius,
                        fill,
                        visuals.bg_stroke,
                        StrokeKind::Inside,
                    );

                    // Miniature alignment guide box + anchor dot at exact (col, row) anchor.
                    let inner = rect.shrink(6.0);
                    let guide_color = if is_selected {
                        Color32::from_white_alpha(150)
                    } else {
                        TEXT_MUTED
                    };
                    ui.painter().rect_stroke(
                        inner,
                        1.0,
                        Stroke::new(1.0, guide_color),
                        StrokeKind::Inside,
                    );
                    let fx = col_idx as f32 * 0.5;
                    let fy = row_idx as f32 * 0.5;
                    let dot_pos = egui::pos2(
                        egui::lerp(inner.left()..=inner.right(), fx),
                        egui::lerp(inner.top()..=inner.bottom(), fy),
                    );
                    let dot_color = if is_selected {
                        Color32::WHITE
                    } else {
                        visuals.fg_stroke.color
                    };
                    ui.painter().circle_filled(dot_pos, 2.5, dot_color);

                    let resp = resp.on_hover_text(tr(lang, tooltip));
                    if resp.clicked() && *alignment != cell_align {
                        *alignment = cell_align;
                        changed = true;
                    }
                }
                ui.end_row();
            }
        });

    changed
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use glam::Vec2 as GlamVec2;

    use super::*;

    #[test]
    fn alignment_grid_covers_all_nine_unique_combinations_and_normalized_offsets() {
        let mut seen = HashSet::new();

        for (row, row_cells) in ALIGNMENT_GRID.iter().enumerate() {
            for (col, &(align, glyph, label)) in row_cells.iter().enumerate() {
                assert!(!glyph.is_empty());
                assert!(glyph.is_ascii(), "alignment code must be ASCII: {glyph:?}");
                assert!(!label.is_empty());
                assert!(label.is_ascii(), "alignment tooltip must be ASCII: {label:?}");
                assert!(
                    seen.insert(align),
                    "duplicate alignment {align:?} at ({row}, {col})"
                );

                // Round-trip grid cell mapping.
                assert_eq!(alignment_to_grid_cell(align), (row, col));
                assert_eq!(grid_cell_to_alignment(row, col), align);

                // Exact correspondence with robs_core::Alignment::normalized_offset().
                let expected_offset = GlamVec2::new(col as f32 * 0.5, row as f32 * 0.5);
                assert_eq!(align.normalized_offset(), expected_offset);
            }
        }

        assert_eq!(seen.len(), 9, "3x3 grid must cover all 9 Alignment values");
    }

    #[test]
    fn alignment_to_grid_cell_normalizes_opposing_flags_to_center() {
        assert_eq!(
            alignment_to_grid_cell(Alignment::LEFT | Alignment::RIGHT | Alignment::TOP),
            (0, 1)
        );
        assert_eq!(
            alignment_to_grid_cell(Alignment::TOP | Alignment::BOTTOM | Alignment::RIGHT),
            (1, 2)
        );
        assert_eq!(
            alignment_to_grid_cell(
                Alignment::LEFT | Alignment::RIGHT | Alignment::TOP | Alignment::BOTTOM
            ),
            (1, 1)
        );
    }

    #[test]
    fn bounds_type_labels_and_crop_to_bounds_rules() {
        assert_eq!(ALL_BOUNDS_TYPES.len(), 7);
        for &(bt, label) in ALL_BOUNDS_TYPES {
            assert_eq!(bounds_type_label(bt), label);
        }

        assert!(!supports_crop_to_bounds(BoundsType::None));
        assert!(!supports_crop_to_bounds(BoundsType::Stretch));
        assert!(!supports_crop_to_bounds(BoundsType::ScaleInner));
        assert!(supports_crop_to_bounds(BoundsType::ScaleOuter));
        assert!(supports_crop_to_bounds(BoundsType::ScaleToWidth));
        assert!(supports_crop_to_bounds(BoundsType::ScaleToHeight));
        assert!(!supports_crop_to_bounds(BoundsType::MaxOnly));
    }

    #[test]
    fn transform_window_panel_layout_has_zero_runaway_growth() {
        let ctx = egui::Context::default();
        let mut sizes: Vec<Vec2> = Vec::new();
        let mut align = Alignment::CENTER;

        for _ in 0..8 {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            ));
            let mut out = ctx.run_ui(raw, |root_ui| {
                let win_resp = egui::Window::new("Scene Item Transform")
                    .id(egui::Id::unique("test_transform_stability_window"))
                    .resizable(true)
                    .constrain(true)
                    .collapsible(false)
                    .default_size(Vec2::new(490.0, 560.0))
                    .min_size(Vec2::new(420.0, 400.0))
                    .show(root_ui.ctx(), |ui| {
                        let footer_h = crate::dialogs::dialog_footer_height(ui);
                        egui::Panel::bottom("test_transform_footer")
                            .exact_size(footer_h)
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                            .show(ui, |ui| {
                                ui.horizontal_centered(|ui| {
                                    let _ = ui.button("Reset");
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let _ = ui.button("Close");
                                        },
                                    );
                                });
                            });
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(8)))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("test_transform_scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        let _ = render_alignment_grid(
                                            ui,
                                            "test_align_grid",
                                            &mut align,
                                        );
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
                "Transform window drifted from {settled:?} to {sz:?}: all={sizes:?}"
            );
        }
    }
}
