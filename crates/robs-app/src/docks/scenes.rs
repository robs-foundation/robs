//! OBS Studio 32.0.2 Yami Scenes dock supporting List Mode, Grid Mode, inline rename,
//! per-scene Filters, Copy/Paste Filters, Transition Override, full Order submenus,
//! blank-area right-click menus, and an optional fixed `28px` flat bottom toolbar
//! (`Plus`, `Trash`, `Filters`, `ArrowUp`, `ArrowDown`).

use egui::{
    Button, Color32, CornerRadius, FontId, Frame, Key, Margin, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Vec2,
    text::{LayoutJob, TextFormat, TextWrapping},
};
use robs_core::{SceneId, SourceCaps, SourceId, SourceKind, SourceRecord, StudioEngine, TransitionId};

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, flat_icon_button};
use crate::menubar::{copy_source_filters, paste_source_filters};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme;

/// Fixed height reserved for the pinned bottom toolbar panel in the Scenes dock.
const TOOLBAR_HEIGHT: f32 = 28.0;

/// Uniform height in logical pixels for each scene list row (OBS Yami standard).
const SCENE_ROW_HEIGHT: f32 = 26.0;

/// Minimum width per tile when laying out scenes in Grid Mode.
const GRID_MIN_TILE_WIDTH: f32 = 96.0;

/// Computes a unique scene name based on `base` that does not collide with `existing`.
///
/// If `base` is already unused, returns `base`. Otherwise appends `" 2"`, `" 3"`, etc.
#[must_use]
pub fn next_unique_scene_name(existing: &[String], base: &str) -> String {
    if !existing.iter().any(|name| name == base) {
        return base.to_owned();
    }
    let mut counter = 2usize;
    loop {
        let candidate = format!("{base} {counter}");
        if !existing.iter().any(|name| name == &candidate) {
            return candidate;
        }
        counter += 1;
    }
}

/// Calculates the responsive column count for Scenes Grid Mode given `available_width`.
///
/// Always returns at least `2` columns and at most `4` columns so scene tiles remain legible.
#[must_use]
pub fn grid_column_count(available_width: f32) -> usize {
    if !available_width.is_finite() || available_width <= 0.0 {
        return 2;
    }
    let cols = (available_width / GRID_MIN_TILE_WIDTH).floor() as usize;
    cols.clamp(2, 4)
}

/// Finds or creates the backing [`SourceRecord`] (`SourceKind::Scene`, video-only so it never
/// pollutes the Audio Mixer) that stores GPU/video filters for `scene_id`.
#[must_use]
pub fn ensure_scene_filter_source(
    engine: &mut StudioEngine,
    scene_id: SceneId,
) -> Option<SourceId> {
    let scene_name = engine.get_scene(scene_id)?.name.clone();
    let canonical_id = SourceId::from_uuid(scene_id.as_uuid());

    if let Some(existing) = engine
        .collection
        .sources
        .iter()
        .find(|s| s.id == canonical_id || (s.kind == SourceKind::Scene && s.name == scene_name))
    {
        return Some(existing.id);
    }

    let unique_name = if engine
        .collection
        .sources
        .iter()
        .any(|s| s.name == scene_name)
    {
        let existing: Vec<String> = engine
            .collection
            .sources
            .iter()
            .map(|s| s.name.clone())
            .collect();
        next_unique_scene_name(&existing, &format!("{scene_name} (Scene)"))
    } else {
        scene_name
    };

    let mut rec = SourceRecord::new("scene", unique_name, SourceKind::Scene, SourceCaps::VIDEO);
    rec.id = canonical_id;
    engine.collection.sources.push(rec);
    Some(canonical_id)
}

/// Snapshot of scene list metadata captured under a short read lock.
struct ScenesSnapshot {
    scenes: Vec<(SceneId, String, Option<(TransitionId, u32)>)>,
    transitions: Vec<(TransitionId, String, Option<u32>)>,
    default_transition_duration_ms: u32,
    program_scene: Option<SceneId>,
    preview_scene: Option<SceneId>,
    studio_mode: bool,
    grid_mode: bool,
    show_dock_toolbars: bool,
}

/// Deferred user mutation collected during UI rendering and applied outside the read lock.
enum SceneAction {
    Select(SceneId),
    Create,
    OpenFilters(SceneId),
    CopyFilters(SceneId),
    PasteFilters(SceneId),
    StartRename(SceneId, String),
    CommitRename(SceneId, String),
    CancelRename,
    Duplicate(SceneId),
    MoveUp(SceneId),
    MoveDown(SceneId),
    MoveTop(SceneId),
    MoveBottom(SceneId),
    SetTransitionOverride(SceneId, Option<(TransitionId, u32)>),
    Remove(SceneId),
    ToggleGridMode,
}

/// Renders the OBS Studio 32.0.2 Yami Scenes dock.
///
/// Supports both **List Mode** and **Grid Mode** (`engine.global.ui.scenes_grid_mode`,
/// toggled via right-click context menu or View menu), single-click scene switching
/// (`set_preview_scene` in Studio Mode, `set_program_scene` otherwise), inline renaming
/// via `ui_state.rename_scene_target`, per-scene Filters / Copy & Paste Filters / Transition
/// Override / Order menus, blank-area right-click menu, and an optional fixed `28px` flat
/// bottom toolbar (`Plus`, `Trash`, `Filters`, `ArrowUp`, `ArrowDown`) governed by
/// `engine.global.ui.show_dock_toolbars`.
pub fn render(ui: &mut egui::Ui, runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let snap = {
        let engine = runtime.engine.read();
        ScenesSnapshot {
            scenes: engine
                .collection
                .scenes
                .iter()
                .map(|s| (s.id, s.name.clone(), s.transition_override))
                .collect(),
            transitions: engine
                .collection
                .transitions
                .iter()
                .map(|t| (t.id, t.name.clone(), t.fixed_duration_ms))
                .collect(),
            default_transition_duration_ms: engine.collection.transition_duration_ms,
            program_scene: engine.collection.current_scene,
            preview_scene: engine.collection.current_preview_scene,
            studio_mode: engine.global.ui.studio_mode,
            grid_mode: engine.global.ui.scenes_grid_mode,
            show_dock_toolbars: engine.global.ui.show_dock_toolbars,
        }
    };

    let active_scene_id = if snap.studio_mode {
        snap.preview_scene.or(snap.program_scene)
    } else {
        snap.program_scene
    };

    let palette = theme::active_palette(ui.ctx());

    let rename_focus_id = ui.scope_id().with("scene_inline_rename_needs_focus");
    let lang = active_language(ui.ctx());
    let mut action: Option<SceneAction> = None;

    // Pinned 28px flat bottom toolbar: Plus, Trash, Filters, ArrowUp, ArrowDown (exact 5 OBS icons).
    if snap.show_dock_toolbars {
        egui::Panel::bottom("robs_scenes_toolbar")
            .exact_size(TOOLBAR_HEIGHT)
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::new()
                    .fill(palette.bg_base)
                    .inner_margin(Margin::symmetric(4, 2)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let btn_size = Vec2::new(24.0, 22.0);

                    if flat_icon_button(
                        ui,
                        btn_size,
                        Icon::Plus,
                        palette.text,
                        tr(lang, "Add Scene"),
                    )
                    .clicked()
                    {
                        action = Some(SceneAction::Create);
                    }

                    let can_remove = active_scene_id.is_some() && snap.scenes.len() > 1;
                    let remove_tint = if can_remove {
                        palette.text
                    } else {
                        palette.text_muted
                    };
                    if ui
                        .add_enabled_ui(can_remove, |ui| {
                            flat_icon_button(
                                ui,
                                btn_size,
                                Icon::Trash,
                                remove_tint,
                                tr(lang, "Remove Selected Scene"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        if let Some(id) = active_scene_id {
                            action = Some(SceneAction::Remove(id));
                        }
                    }

                    let has_active = active_scene_id.is_some();
                    let filters_tint = if has_active {
                        palette.text
                    } else {
                        palette.text_muted
                    };
                    if ui
                        .add_enabled_ui(has_active, |ui| {
                            flat_icon_button(
                                ui,
                                btn_size,
                                Icon::Filters,
                                filters_tint,
                                tr(lang, "Scene Filters"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        if let Some(id) = active_scene_id {
                            action = Some(SceneAction::OpenFilters(id));
                        }
                    }

                    let active_idx = active_scene_id
                        .and_then(|id| snap.scenes.iter().position(|(sid, _, _)| *sid == id));

                    let can_up = active_idx.is_some_and(|idx| idx > 0);
                    let up_tint = if can_up {
                        palette.text
                    } else {
                        palette.text_muted
                    };
                    if ui
                        .add_enabled_ui(can_up, |ui| {
                            flat_icon_button(
                                ui,
                                btn_size,
                                Icon::ArrowUp,
                                up_tint,
                                tr(lang, "Move Scene Up"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        if let Some(id) = active_scene_id {
                            action = Some(SceneAction::MoveUp(id));
                        }
                    }

                    let can_down = active_idx.is_some_and(|idx| idx + 1 < snap.scenes.len());
                    let down_tint = if can_down {
                        palette.text
                    } else {
                        palette.text_muted
                    };
                    if ui
                        .add_enabled_ui(can_down, |ui| {
                            flat_icon_button(
                                ui,
                                btn_size,
                                Icon::ArrowDown,
                                down_tint,
                                tr(lang, "Move Scene Down"),
                            )
                        })
                        .inner
                        .clicked()
                    {
                        if let Some(id) = active_scene_id {
                            action = Some(SceneAction::MoveDown(id));
                        }
                    }
                });
            });
    }

    // Main scrollable scene list/grid filling the exact remaining height without expanding the dock.
    egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("robs_scenes_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if snap.grid_mode {
                        render_grid_mode(
                            ui,
                            &snap,
                            active_scene_id,
                            ui_state,
                            rename_focus_id,
                            &mut action,
                        );
                    } else {
                        render_list_mode(
                            ui,
                            &snap,
                            active_scene_id,
                            ui_state,
                            rename_focus_id,
                            &mut action,
                        );
                    }

                    // Blank-area filler for empty-space right-click context menu.
                    let rem_w = ui.available_width().max(40.0);
                    let rem_h = ui.available_height().max(24.0);
                    let (_, blank_resp) =
                        ui.allocate_exact_size(Vec2::new(rem_w, rem_h), Sense::click());
                    attach_blank_context_menu(&blank_resp, snap.grid_mode, &mut action);
                });
        });

    if let Some(act) = action {
        apply_scene_action(ui, runtime, ui_state, rename_focus_id, act);
    }
}

/// Renders scenes in OBS's vertical list view with `26px` rows and active-theme selection.
fn render_list_mode(
    ui: &mut egui::Ui,
    snap: &ScenesSnapshot,
    active_scene_id: Option<SceneId>,
    ui_state: &mut UiState,
    rename_focus_id: egui::Id,
    action: &mut Option<SceneAction>,
) {
    let palette = theme::active_palette(ui.ctx());
    ui.spacing_mut().item_spacing.y = 2.0;
    let scene_count = snap.scenes.len();

    for (idx, (scene_id, name, transition_override)) in snap.scenes.iter().enumerate() {
        let is_active = active_scene_id == Some(*scene_id);
        let is_program_in_studio = snap.studio_mode && snap.program_scene == Some(*scene_id);

        if ui_state
            .rename_scene_target
            .as_ref()
            .is_some_and(|(target_id, _)| *target_id == *scene_id)
        {
            render_inline_rename_editor(ui, *scene_id, ui_state, rename_focus_id, action);
            continue;
        }

        let desired_size = Vec2::new((ui.available_width() - 2.0).max(40.0), SCENE_ROW_HEIGHT);
        let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click());

        if ui.is_rect_visible(rect) {
            let bg = if is_active {
                palette.primary
            } else if response.hovered() {
                palette.button_hover
            } else {
                Color32::TRANSPARENT
            };

            if bg != Color32::TRANSPARENT {
                ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
            }

            let text_color = if is_active {
                palette.text_on_primary
            } else {
                palette.text
            };

            let mut text_x = rect.min.x + 8.0;
            if is_program_in_studio {
                let dot_center = egui::pos2(rect.min.x + 10.0, rect.center().y);
                ui.painter().circle_filled(dot_center, 3.5, palette.green);
                text_x += 10.0;
            }

            let max_text_w = (rect.max.x - text_x - 8.0).max(12.0);
            paint_truncated_label(
                ui.painter(),
                egui::pos2(text_x, rect.center().y),
                max_text_w,
                name,
                FontId::proportional(13.0),
                text_color,
                is_active,
            );
        }

        if response.double_clicked() {
            *action = Some(SceneAction::StartRename(*scene_id, name.clone()));
        } else if response.clicked() {
            *action = Some(SceneAction::Select(*scene_id));
        }

        let has_copied_filters = !ui_state.copied_filters.is_empty();
        attach_scene_context_menu(
            &response,
            *scene_id,
            name,
            idx,
            scene_count,
            *transition_override,
            has_copied_filters,
            snap,
            action,
        );
    }
}

/// Renders scenes in OBS's multi-column button grid view.
fn render_grid_mode(
    ui: &mut egui::Ui,
    snap: &ScenesSnapshot,
    active_scene_id: Option<SceneId>,
    ui_state: &mut UiState,
    rename_focus_id: egui::Id,
    action: &mut Option<SceneAction>,
) {
    let palette = theme::active_palette(ui.ctx());
    let scene_count = snap.scenes.len();
    let avail_w = (ui.available_width() - 2.0).max(48.0);
    let cols = grid_column_count(avail_w);
    let spacing = ui.spacing().item_spacing.x;
    let tile_width =
        ((avail_w - spacing * (cols.saturating_sub(1) as f32)) / cols as f32).max(24.0);
    let tile_height = 34.0;

    for row_start in (0..scene_count).step_by(cols) {
        ui.horizontal(|ui| {
            for idx in row_start..(row_start + cols).min(scene_count) {
                let (scene_id, name, transition_override) = &snap.scenes[idx];
                let is_active = active_scene_id == Some(*scene_id);
                let is_program_in_studio =
                    snap.studio_mode && snap.program_scene == Some(*scene_id);

                if ui_state
                    .rename_scene_target
                    .as_ref()
                    .is_some_and(|(target_id, _)| *target_id == *scene_id)
                {
                    ui.allocate_ui(Vec2::new(tile_width, tile_height), |ui| {
                        render_inline_rename_editor(
                            ui,
                            *scene_id,
                            ui_state,
                            rename_focus_id,
                            action,
                        );
                    });
                    continue;
                }

                let mut label = egui::RichText::new(name).size(12.5);
                if is_active {
                    label = label.color(palette.text_on_primary).strong();
                } else {
                    label = label.color(palette.text);
                }

                let mut btn = Button::new(label)
                    .corner_radius(CornerRadius::same(4))
                    .wrap_mode(egui::TextWrapMode::Truncate);

                if is_active {
                    btn = btn.fill(palette.primary);
                }

                let response = ui.add_sized(Vec2::new(tile_width, tile_height), btn);

                if is_program_in_studio {
                    ui.painter().rect_stroke(
                        response.rect,
                        CornerRadius::same(4),
                        Stroke::new(1.5, palette.green),
                        StrokeKind::Inside,
                    );
                }

                if response.double_clicked() {
                    *action = Some(SceneAction::StartRename(*scene_id, name.clone()));
                } else if response.clicked() {
                    *action = Some(SceneAction::Select(*scene_id));
                }

                let has_copied_filters = !ui_state.copied_filters.is_empty();
                attach_scene_context_menu(
                    &response,
                    *scene_id,
                    name,
                    idx,
                    scene_count,
                    *transition_override,
                    has_copied_filters,
                    snap,
                    action,
                );
            }
        });
    }
}

/// Paints a single-line label left-aligned vertically centered at `left_center`,
/// cleanly truncated with an ellipsis when wider than `max_width`.
fn paint_truncated_label(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    max_width: f32,
    text: &str,
    font_id: FontId,
    color: Color32,
    _bold: bool,
) {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font_id, color));
    job.wrap = TextWrapping::truncate_at_width(max_width.max(8.0));
    let galley = painter.layout_job(job);
    let pos = egui::pos2(
        left_center.x.round(),
        (left_center.y - galley.size().y * 0.5).round(),
    );
    painter.galley(pos, galley, color);
}

/// Renders an inline single-line `TextEdit` editing `ui_state.rename_scene_target`.
fn render_inline_rename_editor(
    ui: &mut egui::Ui,
    scene_id: SceneId,
    ui_state: &mut UiState,
    rename_focus_id: egui::Id,
    action: &mut Option<SceneAction>,
) {
    let Some((_, ref mut draft)) = ui_state.rename_scene_target else {
        return;
    };
    let needs_focus = ui.data_mut(|d| d.get_temp::<bool>(rename_focus_id).unwrap_or(false));

    let resp = ui.add(
        TextEdit::singleline(draft)
            .desired_width((ui.available_width() - 8.0).max(32.0))
            .id(ui.scope_id().with(("scene_rename_edit", scene_id))),
    );

    if needs_focus {
        resp.request_focus();
        ui.data_mut(|d| d.insert_temp(rename_focus_id, false));
    }

    let escape_pressed = ui.input(|i| i.key_pressed(Key::Escape));
    let enter_pressed = ui.input(|i| i.key_pressed(Key::Enter));

    if escape_pressed {
        *action = Some(SceneAction::CancelRename);
    } else if enter_pressed || (resp.lost_focus() && !needs_focus) {
        *action = Some(SceneAction::CommitRename(scene_id, draft.clone()));
    }
}

/// Attaches the empty-area right-click context menu (`Add...`, `List Mode` / `Grid Mode`).
fn attach_blank_context_menu(
    response: &egui::Response,
    grid_mode: bool,
    action: &mut Option<SceneAction>,
) {
    response.context_menu(|ui| {
        let lang = active_language(ui.ctx());
        if ui.button(tr(lang, "Add...")).clicked() {
            *action = Some(SceneAction::Create);
            ui.close();
        }
        ui.separator();
        let mode_label = tr(lang, if grid_mode { "List Mode" } else { "Grid Mode" });
        if ui.button(mode_label).clicked() {
            *action = Some(SceneAction::ToggleGridMode);
            ui.close();
        }
    });
}

/// Attaches the OBS Studio 32.0.2 right-click context menu to a scene row or grid tile.
#[allow(clippy::too_many_arguments)]
fn attach_scene_context_menu(
    response: &egui::Response,
    scene_id: SceneId,
    name: &str,
    idx: usize,
    scene_count: usize,
    transition_override: Option<(TransitionId, u32)>,
    has_copied_filters: bool,
    snap: &ScenesSnapshot,
    action: &mut Option<SceneAction>,
) {
    let grid_mode = snap.grid_mode;
    let default_dur = snap.default_transition_duration_ms;

    response.context_menu(|ui| {
        let lang = active_language(ui.ctx());
        let scene_name = name.to_owned();
        let transitions = &snap.transitions;
        if ui.button(tr(lang, "Filters")).clicked() {
            *action = Some(SceneAction::OpenFilters(scene_id));
            ui.close();
        }
        if ui.button(tr(lang, "Copy Filters")).clicked() {
            *action = Some(SceneAction::CopyFilters(scene_id));
            ui.close();
        }
        if ui
            .add_enabled(has_copied_filters, Button::new(tr(lang, "Paste Filters")))
            .clicked()
        {
            *action = Some(SceneAction::PasteFilters(scene_id));
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Duplicate")).clicked() {
            *action = Some(SceneAction::Duplicate(scene_id));
            ui.close();
        }
        if ui.button(tr(lang, "Rename")).clicked() {
            *action = Some(SceneAction::StartRename(scene_id, scene_name.clone()));
            ui.close();
        }
        if ui
            .add_enabled(scene_count > 1, Button::new(tr(lang, "Remove")))
            .clicked()
        {
            *action = Some(SceneAction::Remove(scene_id));
            ui.close();
        }

        ui.separator();

        ui.menu_button(tr(lang, "Order"), |ui| {
            if ui
                .add_enabled(idx > 0, Button::new(tr(lang, "Move Up")))
                .clicked()
            {
                *action = Some(SceneAction::MoveUp(scene_id));
                ui.close();
            }
            if ui
                .add_enabled(idx + 1 < scene_count, Button::new(tr(lang, "Move Down")))
                .clicked()
            {
                *action = Some(SceneAction::MoveDown(scene_id));
                ui.close();
            }
            ui.separator();
            if ui
                .add_enabled(idx > 0, Button::new(tr(lang, "Move to Top")))
                .clicked()
            {
                *action = Some(SceneAction::MoveTop(scene_id));
                ui.close();
            }
            if ui
                .add_enabled(
                    idx + 1 < scene_count,
                    Button::new(tr(lang, "Move to Bottom")),
                )
                .clicked()
            {
                *action = Some(SceneAction::MoveBottom(scene_id));
                ui.close();
            }
        });

        ui.menu_button(tr(lang, "Transition Override"), |ui| {
            if ui
                .selectable_label(transition_override.is_none(), tr(lang, "None"))
                .clicked()
            {
                *action = Some(SceneAction::SetTransitionOverride(scene_id, None));
                ui.close();
            }
            if !transitions.is_empty() {
                ui.separator();
                for &(tr_id, ref tr_name, fixed_dur) in transitions {
                    let selected = transition_override.is_some_and(|(id, _)| id == tr_id);
                    if ui.selectable_label(selected, tr(lang, tr_name)).clicked() {
                        let dur = fixed_dur.unwrap_or(default_dur);
                        *action =
                            Some(SceneAction::SetTransitionOverride(scene_id, Some((tr_id, dur))));
                        ui.close();
                    }
                }
            }
        });

        ui.separator();

        let mode_label = tr(lang, if grid_mode { "List Mode" } else { "Grid Mode" });
        if ui.button(mode_label).clicked() {
            *action = Some(SceneAction::ToggleGridMode);
            ui.close();
        }
    });
}

/// Executes a queued [`SceneAction`] against [`StudioRuntime`] and [`UiState`].
fn apply_scene_action(
    ui: &egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    rename_focus_id: egui::Id,
    action: SceneAction,
) {
    match action {
        SceneAction::Select(id) => {
            let mut engine = runtime.engine.write();
            if engine.global.ui.studio_mode {
                let _ = engine.set_preview_scene(id);
            } else {
                let _ = engine.set_program_scene(id);
            }
        }
        SceneAction::Create => {
            let mut engine = runtime.engine.write();
            let existing: Vec<String> = engine
                .collection
                .scenes
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let name = next_unique_scene_name(&existing, "Scene");
            if let Ok(new_id) = engine.create_scene(name) {
                if engine.global.ui.studio_mode {
                    let _ = engine.set_preview_scene(new_id);
                } else {
                    let _ = engine.set_program_scene(new_id);
                }
            }
        }
        SceneAction::OpenFilters(scene_id) => {
            let source_id = {
                let mut engine = runtime.engine.write();
                ensure_scene_filter_source(&mut engine, scene_id)
            };
            if let Some(src_id) = source_id {
                ui_state.filters_source = Some(src_id);
            }
        }
        SceneAction::CopyFilters(scene_id) => {
            let source_id = {
                let mut engine = runtime.engine.write();
                ensure_scene_filter_source(&mut engine, scene_id)
            };
            if let Some(src_id) = source_id {
                copy_source_filters(runtime, ui_state, src_id);
            }
        }
        SceneAction::PasteFilters(scene_id) => {
            let source_id = {
                let mut engine = runtime.engine.write();
                ensure_scene_filter_source(&mut engine, scene_id)
            };
            if let Some(src_id) = source_id {
                paste_source_filters(runtime, ui_state, src_id);
            }
        }
        SceneAction::StartRename(id, current_name) => {
            ui_state.rename_scene_target = Some((id, current_name));
            ui.data_mut(|d| {
                d.insert_temp(rename_focus_id, true);
            });
        }
        SceneAction::CommitRename(id, new_name) => {
            let trimmed = new_name.trim();
            if !trimmed.is_empty() {
                let mut engine = runtime.engine.write();
                let _ = engine.rename_scene(id, trimmed);
            }
            ui_state.rename_scene_target = None;
        }
        SceneAction::CancelRename => {
            ui_state.rename_scene_target = None;
        }
        SceneAction::Duplicate(id) => {
            let mut engine = runtime.engine.write();
            let base = engine
                .get_scene(id)
                .map(|s| format!("{} Copy", s.name))
                .unwrap_or_else(|| "Scene Copy".to_owned());
            let existing: Vec<String> = engine
                .collection
                .scenes
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let new_name = next_unique_scene_name(&existing, &base);
            let _ = engine.duplicate_scene(id, new_name);
        }
        SceneAction::MoveUp(id) => {
            let mut engine = runtime.engine.write();
            if let Some(idx) = engine.collection.scenes.iter().position(|s| s.id == id) {
                if idx > 0 {
                    let _ = engine.reorder_scene(id, idx - 1);
                }
            }
        }
        SceneAction::MoveDown(id) => {
            let mut engine = runtime.engine.write();
            if let Some(idx) = engine.collection.scenes.iter().position(|s| s.id == id) {
                if idx + 1 < engine.collection.scenes.len() {
                    let _ = engine.reorder_scene(id, idx + 1);
                }
            }
        }
        SceneAction::MoveTop(id) => {
            let mut engine = runtime.engine.write();
            let _ = engine.reorder_scene(id, 0);
        }
        SceneAction::MoveBottom(id) => {
            let mut engine = runtime.engine.write();
            let last = engine.collection.scenes.len().saturating_sub(1);
            let _ = engine.reorder_scene(id, last);
        }
        SceneAction::SetTransitionOverride(scene_id, override_tr) => {
            let lang = active_language(ui.ctx());
            let status = {
                let mut engine = runtime.engine.write();
                engine.push_undo("Set Scene Transition Override");
                let tr_label = override_tr.and_then(|(tid, _)| {
                    engine
                        .collection
                        .transitions
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.name.clone())
                });
                if let Some(scene) = engine.get_scene_mut(scene_id) {
                    scene.transition_override = override_tr;
                    Some(match tr_label {
                        Some(name) => {
                            if lang.is_zh() {
                                format!("场景转场覆盖已设为 {}", tr(lang, &name))
                            } else {
                                format!("Transition override set to {name}")
                            }
                        }
                        None => tr(lang, "Cleared scene transition override").to_owned(),
                    })
                } else {
                    None
                }
            };
            if let Some(msg) = status {
                ui_state.set_status(msg);
            }
        }
        SceneAction::Remove(id) => {
            let mut engine = runtime.engine.write();
            let _ = engine.remove_scene(id);
            if ui_state
                .rename_scene_target
                .as_ref()
                .is_some_and(|(target_id, _)| *target_id == id)
            {
                ui_state.rename_scene_target = None;
            }
        }
        SceneAction::ToggleGridMode => {
            let mut engine = runtime.engine.write();
            engine.global.ui.scenes_grid_mode = !engine.global.ui.scenes_grid_mode;
        }
    }
}

#[cfg(test)]
mod tests {
    use robs_core::StudioEngine;

    use super::*;

    #[test]
    fn next_unique_scene_name_avoids_collisions() {
        let existing = vec!["Scene".to_owned(), "Scene 2".to_owned()];
        assert_eq!(next_unique_scene_name(&existing, "Scene"), "Scene 3");
        assert_eq!(next_unique_scene_name(&existing, "Gameplay"), "Gameplay");
        assert_eq!(next_unique_scene_name(&[], "Scene"), "Scene");
    }

    #[test]
    fn grid_column_count_clamps_to_ergonomic_bounds() {
        assert_eq!(grid_column_count(0.0), 2);
        assert_eq!(grid_column_count(-10.0), 2);
        assert_eq!(grid_column_count(f32::NAN), 2);
        assert_eq!(grid_column_count(140.0), 2);
        assert_eq!(grid_column_count(300.0), 3);
        assert_eq!(grid_column_count(900.0), 4);
    }

    #[test]
    fn studio_mode_vs_standard_scene_switching_invariants() {
        let mut engine = StudioEngine::new_default();
        let s1 = engine.collection.scenes[0].id;
        let s2 = engine.create_scene("Scene 2").expect("create Scene 2");

        // Standard mode switches Program scene.
        assert!(!engine.global.ui.studio_mode);
        engine.set_program_scene(s2).expect("program switch");
        assert_eq!(engine.collection.current_scene, Some(s2));

        // Studio mode switches Preview scene without changing Program scene.
        engine.set_studio_mode(true);
        engine.set_preview_scene(s1).expect("preview switch");
        assert_eq!(engine.collection.current_preview_scene, Some(s1));
        assert_eq!(engine.collection.current_scene, Some(s2));
    }

    #[test]
    fn ensure_scene_filter_source_is_idempotent_and_video_only() {
        let mut engine = StudioEngine::new_default();
        let scene_id = engine.collection.scenes[0].id;

        let first = ensure_scene_filter_source(&mut engine, scene_id)
            .expect("should create backing filter source for scene");
        assert_eq!(first, SourceId::from_uuid(scene_id.as_uuid()));

        let count_after_first = engine.collection.sources.len();
        let second = ensure_scene_filter_source(&mut engine, scene_id)
            .expect("should reuse existing scene filter source");
        assert_eq!(first, second);
        assert_eq!(engine.collection.sources.len(), count_after_first);

        let rec = engine.get_source(first).expect("scene source record");
        assert_eq!(rec.kind, SourceKind::Scene);
        assert!(rec.has_video());
        assert!(
            !rec.has_audio(),
            "backing scene filter source must not pollute Audio Mixer"
        );
    }
}
