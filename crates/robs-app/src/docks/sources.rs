//! OBS Studio 32.0.2 Yami Sources dock displaying the active edit scene's items in
//! top-to-bottom layer order, with collapsible groups, crisp 14x14 vector icons,
//! translucent color tags, visibility/lock toggles, hover preview highlighting,
//! complete OBS 32 row and blank-area context menus, and an optional fixed 28px flat
//! bottom toolbar (`Plus`, `Trash`, `Gear`, `ArrowUp`, `ArrowDown`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use egui::{
    Align, Button, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Popup,
    PopupCloseBehavior, RichText, ScrollArea, Sense, TextEdit, Vec2,
    text::{LayoutJob, TextFormat, TextWrapping},
};
use robs_core::{
    BlendMethod, BlendMode, OrderMove, ScaleType, SceneId, SceneItemId, SourceCaps, SourceId,
    SourceKind,
};
use robs_sources::SourceRegistry;

use crate::i18n::{active_language, tr};
use crate::icons::{
    Icon, flat_icon_button, icon_for_source_type, inline_icon_button, paint_icon,
};
use crate::menubar::{
    TransformAction, apply_transform_action, copy_selected_items, copy_selected_transform,
    copy_source_filters, paste_items_duplicate, paste_items_reference, paste_source_filters,
    paste_transform_to_selected,
};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme;

/// Fixed height reserved for the pinned bottom toolbar panel in the Sources dock.
const TOOLBAR_HEIGHT: f32 = 28.0;

/// Uniform height in logical pixels for each source list row (OBS Yami standard).
const SOURCE_ROW_HEIGHT: f32 = 26.0;

/// Horizontal indentation in pixels applied to items nested inside a group.
const GROUP_INDENT_PX: f32 = 16.0;

/// Primary OBS Studio 32.0.2 `+` Add Source menu entries in alphabetical order.
pub const OBS_ADD_SOURCE_ENTRIES: [(&str, &str); 14] = [
    ("process_audio_capture", "Application Audio Capture (BETA)"),
    ("audio_input_capture", "Audio Input Capture"),
    ("audio_output_capture", "Audio Output Capture"),
    ("browser_source", "Browser"),
    ("color_source", "Color Source"),
    ("display_capture", "Display Capture"),
    ("game_capture", "Game Capture"),
    ("image_source", "Image"),
    ("slideshow", "Image Slide Show"),
    ("media_source", "Media Source"),
    ("scene", "Scene"),
    ("text_source", "Text (GDI+)"),
    ("camera_capture", "Video Capture Device"),
    ("window_capture", "Window Capture"),
];

/// Secondary entries displayed below the separator in the `+` Add Source menu.
pub const OBS_ADD_SOURCE_EXTRA_ENTRIES: [(&str, &str); 2] =
    [("group", "Group"), ("test_pattern", "Test Pattern")];

/// Eight OBS Studio translucent row color-tag presets `(label, [r, g, b, a])`.
pub const OBS_COLOR_TAG_PRESETS: [(&str, [u8; 4]); 8] = [
    ("Color 1 (Red)", [0xE0, 0x3C, 0x31, 0xB4]),
    ("Color 2 (Orange)", [0xE6, 0x7E, 0x22, 0xB4]),
    ("Color 3 (Yellow)", [0xF1, 0xC4, 0x0F, 0xB4]),
    ("Color 4 (Green)", [0x2E, 0xCC, 0x71, 0xB4]),
    ("Color 5 (Blue)", [0x34, 0x98, 0xDB, 0xB4]),
    ("Color 6 (Purple)", [0x9B, 0x59, 0xB6, 0xB4]),
    ("Color 7 (Pink)", [0xE8, 0x43, 0x93, 0xB4]),
    ("Color 8 (Gray)", [0x95, 0xA5, 0xA6, 0xB4]),
];

/// Platform capture sources exposed in the `+` Add Source menu alongside built-in sources.
const CAPTURE_SOURCE_ENTRIES: [(&str, &str, SourceCaps); 7] = [
    (
        "process_audio_capture",
        "Application Audio Capture (BETA)",
        SourceCaps::AUDIO,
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
    ("display_capture", "Display Capture", SourceCaps::VIDEO),
    ("game_capture", "Game Capture", SourceCaps::VIDEO),
    (
        "camera_capture",
        "Video Capture Device",
        SourceCaps::VIDEO,
    ),
    ("window_capture", "Window Capture", SourceCaps::VIDEO),
];

/// Scale filtering options exposed in the OBS `Scale Filtering` submenu.
const SCALE_FILTER_OPTIONS: [(ScaleType, &str); 6] = [
    (ScaleType::Disable, "Disable"),
    (ScaleType::Point, "Point"),
    (ScaleType::Bicubic, "Bicubic"),
    (ScaleType::Bilinear, "Bilinear"),
    (ScaleType::Area, "Area"),
    (ScaleType::Lanczos, "Lanczos"),
];

/// Compositing blend mode options exposed in the OBS `Blending Mode` submenu.
const BLEND_MODE_OPTIONS: [(BlendMode, &str); 7] = [
    (BlendMode::Normal, "Normal"),
    (BlendMode::Additive, "Additive"),
    (BlendMode::Subtract, "Subtract"),
    (BlendMode::Screen, "Screen"),
    (BlendMode::Multiply, "Multiply"),
    (BlendMode::Lighten, "Lighten"),
    (BlendMode::Darken, "Darken"),
];

/// Alpha blending color-space options exposed in the OBS `Blending Method` submenu.
const BLEND_METHOD_OPTIONS: [(BlendMethod, &str); 2] = [
    (BlendMethod::Default, "Default"),
    (BlendMethod::SrgbOff, "SRGB Off"),
];

/// Returns the compact ASCII icon glyph displayed next to a source in the Sources dock.
///
/// Covers all built-in `robs-sources`, platform capture sources, legacy OBS aliases,
/// and logical groups (`[G]`).
#[must_use]
pub fn source_type_glyph(type_id: &str, is_group: bool) -> &'static str {
    if is_group {
        return "[G]";
    }
    match type_id {
        "color_source" | "color_source_v3" => "[C]",
        "image_source" => "[I]",
        "text_source" | "text_gdiplus" | "text_gdiplus_v3" | "text_ft2_source" => "[T]",
        "slideshow" | "test_pattern" | "scene" => "[S]",
        "media_source" | "ffmpeg_source" => "[M]",
        "display_capture" | "monitor_capture" => "[D]",
        "window_capture" => "[W]",
        "game_capture" => "[G]",
        "browser_source" => "[B]",
        "camera_capture" | "dshow_input" | "video_capture" => "[V]",
        "audio_input_capture"
        | "audio_output_capture"
        | "process_audio_capture"
        | "wasapi_input_capture"
        | "wasapi_output_capture"
        | "wasapi_process_output_capture"
        | "pulse_input_capture"
        | "pulse_output_capture" => "[A]",
        _ => "[S]",
    }
}

/// Returns the static table of platform capture source entries `(type_id, display_name, caps)`
/// listed in the `+` Add Source popup menu.
#[must_use]
pub const fn capture_source_entries() -> &'static [(&'static str, &'static str, SourceCaps)] {
    &CAPTURE_SOURCE_ENTRIES
}

/// Produces top-to-bottom display indices for a back-to-front scene item slice of length `len`.
///
/// OBS stores scene items back-to-front (`0` = bottom layer, `len - 1` = top layer)
/// while displaying them top-to-bottom in the Sources dock.
pub fn display_order_indices(len: usize) -> impl DoubleEndedIterator<Item = usize> {
    (0..len).rev()
}

/// Computes a unique source display name based on `base` that does not collide with `existing`.
#[must_use]
pub fn next_unique_source_name(existing: &[String], base: &str) -> String {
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

/// Lightweight UI snapshot of one row in the Sources dock.
#[derive(Clone)]
struct RowView {
    item_id: SceneItemId,
    source_id: SourceId,
    name: String,
    type_id: String,
    visible: bool,
    locked: bool,
    selected: bool,
    color_tag: Option<[u8; 4]>,
    has_audio: bool,
    hidden_in_mixer: bool,
    scale_filter: ScaleType,
    blend_mode: BlendMode,
    blend_method: BlendMethod,
    is_group: bool,
    is_child: bool,
    children: Vec<RowView>,
}

/// Deferred action emitted by user interaction inside the Sources dock.
enum SourceAction {
    Select {
        item_id: SceneItemId,
        additive: bool,
    },
    ToggleVisible {
        item_id: SceneItemId,
        visible: bool,
    },
    ToggleLocked {
        item_id: SceneItemId,
        locked: bool,
    },
    OpenProperties(SourceId),
    OpenFilters(SourceId),
    OpenTransform(SceneItemId),
    StartRename {
        item_id: SceneItemId,
        current_name: String,
    },
    CommitRename {
        item_id: SceneItemId,
        source_id: SourceId,
        new_name: String,
    },
    CancelRename,
    GroupSelected,
    CreateEmptyGroup,
    Ungroup(SceneItemId),
    SetColorTag {
        item_id: SceneItemId,
        color: Option<[u8; 4]>,
    },
    ToggleHideInMixer(SourceId),
    CopyItems(SceneItemId),
    PasteReference,
    PasteDuplicate,
    CopyFilters(SourceId),
    PasteFilters(SourceId),
    CopyTransform(SceneItemId),
    PasteTransform(SceneItemId),
    ApplyTransform {
        item_id: SceneItemId,
        transform: TransformAction,
    },
    Reorder {
        item_id: SceneItemId,
        movement: OrderMove,
    },
    SetScaleFilter {
        item_id: SceneItemId,
        scale_filter: ScaleType,
    },
    SetBlendMode {
        item_id: SceneItemId,
        blend_mode: BlendMode,
    },
    SetBlendMethod {
        item_id: SceneItemId,
        blend_method: BlendMethod,
    },
    ScreenshotSource(SourceId),
    RemoveItem(SceneItemId),
    RemoveSelected,
    AddNewSource {
        type_id: String,
        display_name: String,
    },
}

/// Renders the OBS Studio 32.0.2 Yami Sources dock for the currently active edit scene.
///
/// Items are displayed top-to-bottom (the reverse of back-to-front draw order), with
/// `26px` row height, `14x14` crisp vector source icons, clean ellipsis truncation,
/// right-aligned visibility eye and lock buttons, preview hover sync, double-click
/// Properties opening, full OBS 32 row and blank-area context menus, and an optional
/// pinned `28px` flat bottom toolbar (`Plus`, `Trash`, `Gear`, `ArrowUp`, `ArrowDown`)
/// governed by `engine.global.ui.show_dock_toolbars`.
pub fn render(ui: &mut egui::Ui, runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let (
        active_scene_id,
        show_icons,
        show_dock_toolbars,
        rows,
        selected_top_level,
        can_group_selected,
    ) = {
        let engine = runtime.engine.read();
        let show_icons = engine.global.ui.show_source_icons;
        let show_dock_toolbars = engine.global.ui.show_dock_toolbars;
        let Some(scene_id) = engine.active_edit_scene_id() else {
            let lang = active_language(ui.ctx());
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(tr(lang, "No active scene"))
                        .color(ui.visuals().weak_text_color()),
                );
            });
            return;
        };

        let source_lookup: HashMap<SourceId, (String, bool, bool)> = engine
            .collection
            .sources
            .iter()
            .map(|s| (s.id, (s.type_id.clone(), s.has_audio(), s.audio.hidden_in_mixer)))
            .collect();

        let Some(scene) = engine.get_scene(scene_id) else {
            return;
        };

        let mut rows = Vec::with_capacity(scene.items.len());
        let mut selected_top_level = Vec::new();
        let mut selected_contains_group = false;

        for idx in display_order_indices(scene.items.len()) {
            let item = &scene.items[idx];
            if item.selected {
                selected_top_level.push((item.id, item.source_id));
                if item.is_group() {
                    selected_contains_group = true;
                }
            }
            let children = item
                .group_children
                .as_ref()
                .map(|kids| {
                    display_order_indices(kids.len())
                        .map(|ci| {
                            let child = &kids[ci];
                            let (type_id, has_audio, hidden_in_mixer) = source_lookup
                                .get(&child.source_id)
                                .cloned()
                                .unwrap_or_default();
                            RowView {
                                item_id: child.id,
                                source_id: child.source_id,
                                name: child.name.clone(),
                                type_id,
                                visible: child.visible,
                                locked: child.locked,
                                selected: child.selected,
                                color_tag: child.color_tag,
                                has_audio,
                                hidden_in_mixer,
                                scale_filter: child.scale_filter,
                                blend_mode: child.blend_mode,
                                blend_method: child.blend_method,
                                is_group: false,
                                is_child: true,
                                children: Vec::new(),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();

            let (type_id, has_audio, hidden_in_mixer) = source_lookup
                .get(&item.source_id)
                .cloned()
                .unwrap_or_default();

            rows.push(RowView {
                item_id: item.id,
                source_id: item.source_id,
                name: item.name.clone(),
                type_id,
                visible: item.visible,
                locked: item.locked,
                selected: item.selected,
                color_tag: item.color_tag,
                has_audio,
                hidden_in_mixer,
                scale_filter: item.scale_filter,
                blend_mode: item.blend_mode,
                blend_method: item.blend_method,
                is_group: item.is_group(),
                is_child: false,
                children,
            });
        }

        let can_group = !selected_top_level.is_empty() && !selected_contains_group;
        (
            scene_id,
            show_icons,
            show_dock_toolbars,
            rows,
            selected_top_level,
            can_group,
        )
    };

    let collapsed_id = ui.scope_id().with("robs_collapsed_groups");
    let rename_focus_id = ui.scope_id().with("robs_source_rename_focus");

    let mut collapsed_groups: HashSet<SceneItemId> =
        ui.data_mut(|d| d.get_temp(collapsed_id).unwrap_or_default());

    let mut action: Option<SourceAction> = None;
    let mut hovered_this_frame: Option<SceneItemId> = None;

    let palette = theme::active_palette(ui.ctx());
    let has_copied_items = !ui_state.copied_items.is_empty();
    let has_copied_transform = ui_state.copied_transform.is_some();
    let has_copied_filters = !ui_state.copied_filters.is_empty();

    // Pinned 28px flat bottom toolbar: Plus, Trash, Gear, ArrowUp, ArrowDown (exact 5 OBS icons).
    if show_dock_toolbars {
        egui::Panel::bottom("robs_sources_toolbar")
            .exact_size(TOOLBAR_HEIGHT)
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::new()
                    .fill(palette.bg_base)
                    .inner_margin(Margin::symmetric(4, 2)),
            )
            .show(ui, |ui| {
                render_bottom_toolbar(ui, &selected_top_level, &mut action);
            });
    }

    // Main scrollable source list filling the exact remaining height without expanding the dock.
    let scroll_inner_rect = egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("robs_sources_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;

                    if rows.is_empty() {
                        let lang = active_language(ui.ctx());
                        ui.add_space(12.0);
                        ui.vertical_centered(|ui| {
                            let empty_lbl = ui.add(
                                egui::Label::new(
                                    RichText::new(tr(
                                        lang,
                                        "No sources in this scene.\nClick '+' below or right-click to add one.",
                                    ))
                                    .size(12.0)
                                    .color(palette.text_muted),
                                )
                                .sense(Sense::click()),
                            );
                            attach_blank_context_menu(&empty_lbl, has_copied_items, &mut action);
                        });
                    } else {
                        for row in &rows {
                            let is_collapsed = collapsed_groups.contains(&row.item_id);
                            let mut toggle_collapse = false;

                            render_source_row(
                                ui,
                                row,
                                show_icons,
                                is_collapsed,
                                can_group_selected,
                                has_copied_items,
                                has_copied_transform,
                                has_copied_filters,
                                ui_state,
                                rename_focus_id,
                                &mut toggle_collapse,
                                &mut hovered_this_frame,
                                &mut action,
                            );

                            if toggle_collapse {
                                if is_collapsed {
                                    collapsed_groups.remove(&row.item_id);
                                } else {
                                    collapsed_groups.insert(row.item_id);
                                }
                            }

                            if row.is_group && !is_collapsed {
                                for child in &row.children {
                                    let mut dummy_toggle = false;
                                    render_source_row(
                                        ui,
                                        child,
                                        show_icons,
                                        false,
                                        can_group_selected,
                                        has_copied_items,
                                        has_copied_transform,
                                        has_copied_filters,
                                        ui_state,
                                        rename_focus_id,
                                        &mut dummy_toggle,
                                        &mut hovered_this_frame,
                                        &mut action,
                                    );
                                }
                            }
                        }
                    }

                    // Blank area beneath the list catches empty-area right-clicks.
                    let rem_w = ui.available_width().max(40.0);
                    let rem_h = ui.available_height().max(24.0);
                    let (_, blank_resp) = ui.allocate_exact_size(Vec2::new(rem_w, rem_h), Sense::click());
                    attach_blank_context_menu(&blank_resp, has_copied_items, &mut action);
                })
                .inner_rect
        })
        .inner;

    ui.data_mut(|d| d.insert_temp(collapsed_id, collapsed_groups));

    // Synchronize hover state with the Preview canvas without overriding preview-originated hover.
    if let Some(hovered_id) = hovered_this_frame {
        ui_state.preview.hovered_item = Some(hovered_id);
    } else if ui
        .input(|i| i.pointer.hover_pos())
        .is_some_and(|pos| scroll_inner_rect.contains(pos))
    {
        ui_state.preview.hovered_item = None;
    }

    if let Some(act) = action {
        apply_source_action(
            ui,
            runtime,
            ui_state,
            active_scene_id,
            rename_focus_id,
            act,
        );
    }
}

/// Renders a single top-level or group-child source item row (`26px` height).
#[allow(clippy::too_many_arguments)]
fn render_source_row(
    ui: &mut egui::Ui,
    row: &RowView,
    show_icons: bool,
    is_collapsed: bool,
    can_group_selected: bool,
    has_copied_items: bool,
    has_copied_transform: bool,
    has_copied_filters: bool,
    ui_state: &mut UiState,
    rename_focus_id: egui::Id,
    toggle_collapse: &mut bool,
    hovered_this_frame: &mut Option<SceneItemId>,
    action: &mut Option<SourceAction>,
) {
    let palette = theme::active_palette(ui.ctx());
    let row_height = SOURCE_ROW_HEIGHT;
    let indent = if row.is_child { GROUP_INDENT_PX } else { 0.0 };
    let is_renaming = ui_state
        .rename_item_target
        .as_ref()
        .is_some_and(|(target_id, _)| *target_id == row.item_id);

    let row_resp = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let full_rect = egui::Rect::from_min_size(
            ui.cursor().min,
            Vec2::new((ui.available_width() - 2.0).max(40.0), row_height),
        );
        let row_hovered = ui
            .input(|i| i.pointer.hover_pos())
            .is_some_and(|p| full_rect.contains(p));

        // Optional color tag tint + crisp left accent stripe.
        if let Some([r, g, b, a]) = row.color_tag {
            let tint_alpha = ((f32::from(a) / 255.0) * 48.0).round() as u8;
            ui.painter().rect_filled(
                full_rect,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(r, g, b, tint_alpha),
            );
            let stripe = egui::Rect::from_min_size(
                full_rect.min,
                Vec2::new(3.0, full_rect.height()),
            );
            ui.painter().rect_filled(
                stripe,
                CornerRadius::same(1),
                Color32::from_rgba_unmultiplied(r, g, b, a.max(180)),
            );
        }

        // Selected item highlight using active theme primary or subtle hover highlight.
        if row.selected {
            ui.painter()
                .rect_filled(full_rect, CornerRadius::same(4), palette.primary);
        } else if row_hovered {
            ui.painter()
                .rect_filled(full_rect, CornerRadius::same(4), palette.button_hover);
        }

        if indent > 0.0 {
            ui.add_space(indent);
        }

        // Collapsible group chevron button.
        let lang = active_language(ui.ctx());
        if row.is_group {
            let (chevron_icon, tip) = if is_collapsed {
                (Icon::ChevronRight, tr(lang, "Expand Group"))
            } else {
                (Icon::ChevronDown, tr(lang, "Collapse Group"))
            };
            let chevron_tint = if row.selected {
                palette.text_on_primary
            } else {
                palette.text_muted
            };
            if inline_icon_button(ui, Vec2::new(16.0, 22.0), chevron_icon, chevron_tint, tip)
                .clicked()
            {
                *toggle_collapse = true;
            }
        }

        // Reserve space for Eye + Lock buttons on the right without ever overflowing the row.
        let right_controls_width = 48.0;
        let label_width = (ui.available_width() - right_controls_width - 2.0).max(16.0);

        if is_renaming {
            if let Some((_, ref mut draft)) = ui_state.rename_item_target {
                let needs_focus =
                    ui.data_mut(|d| d.get_temp::<bool>(rename_focus_id).unwrap_or(false));
                let resp = ui.add_sized(
                    Vec2::new((label_width - 4.0).max(16.0), 22.0),
                    TextEdit::singleline(draft)
                        .id(ui.scope_id().with(("source_rename_edit", row.item_id))),
                );
                if needs_focus {
                    resp.request_focus();
                    ui.data_mut(|d| d.insert_temp(rename_focus_id, false));
                }

                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    *action = Some(SourceAction::CancelRename);
                } else if ui.input(|i| i.key_pressed(Key::Enter))
                    || (resp.lost_focus() && !needs_focus)
                {
                    *action = Some(SourceAction::CommitRename {
                        item_id: row.item_id,
                        source_id: row.source_id,
                        new_name: draft.clone(),
                    });
                }
            }
        } else {
            let (label_rect, label_resp) =
                ui.allocate_exact_size(Vec2::new(label_width, row_height), Sense::click());

            if ui.is_rect_visible(label_rect) {
                let text_color = if row.selected {
                    if row.visible {
                        palette.text_on_primary
                    } else {
                        palette.text_on_primary.gamma_multiply(0.7)
                    }
                } else if !row.visible {
                    palette.text_muted
                } else {
                    palette.text
                };

                let clip_painter = ui.painter_at(label_rect);
                let mut text_x = label_rect.min.x + 6.0;
                if show_icons {
                    let icon = if row.is_group {
                        Icon::GroupFolder
                    } else {
                        icon_for_source_type(&row.type_id)
                    };
                    let icon_rect = egui::Rect::from_center_size(
                        egui::pos2(label_rect.min.x + 12.0, label_rect.center().y),
                        Vec2::splat(14.0),
                    );
                    paint_icon(&clip_painter, icon_rect, icon, text_color);
                    text_x = icon_rect.max.x + 6.0;
                }

                let max_text_w = (label_rect.max.x - text_x - 4.0).max(8.0);
                let mut job = LayoutJob::single_section(
                    row.name.clone(),
                    TextFormat::simple(FontId::proportional(13.0), text_color),
                );
                job.wrap = TextWrapping::truncate_at_width(max_text_w);
                let galley = clip_painter.layout_job(job);
                let pos = egui::pos2(
                    text_x.round(),
                    (label_rect.center().y - galley.size().y * 0.5).round(),
                );
                clip_painter.galley(pos, galley, text_color);
            }

            if label_resp.hovered() {
                *hovered_this_frame = Some(row.item_id);
            }

            if label_resp.double_clicked() {
                *action = Some(SourceAction::OpenProperties(row.source_id));
            } else if label_resp.clicked() {
                let additive = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
                *action = Some(SourceAction::Select {
                    item_id: row.item_id,
                    additive,
                });
            }

            attach_source_context_menu(
                &label_resp,
                row,
                can_group_selected,
                has_copied_items,
                has_copied_transform,
                has_copied_filters,
                action,
            );
        }

        // Right-aligned Eye visibility toggle & Lock toggle buttons.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;

            let (lock_icon, lock_color, lock_tip) = if row.locked {
                (Icon::LockClosed, palette.yellow, tr(lang, "Unlock Source"))
            } else {
                (
                    Icon::LockOpen,
                    if row.selected {
                        palette.text_on_primary.gamma_multiply(0.75)
                    } else {
                        palette.text_muted
                    },
                    tr(lang, "Lock Source"),
                )
            };
            if inline_icon_button(ui, Vec2::new(20.0, 20.0), lock_icon, lock_color, lock_tip)
                .clicked()
            {
                *action = Some(SourceAction::ToggleLocked {
                    item_id: row.item_id,
                    locked: !row.locked,
                });
            }

            let (eye_icon, eye_color, eye_tip) = if row.visible {
                (
                    Icon::EyeOpen,
                    if row.selected {
                        palette.text_on_primary
                    } else {
                        palette.text
                    },
                    tr(lang, "Hide Source"),
                )
            } else {
                (
                    Icon::EyeClosed,
                    if row.selected {
                        palette.text_on_primary.gamma_multiply(0.7)
                    } else {
                        palette.text_muted
                    },
                    tr(lang, "Show Source"),
                )
            };
            if inline_icon_button(ui, Vec2::new(20.0, 20.0), eye_icon, eye_color, eye_tip)
                .clicked()
            {
                *action = Some(SourceAction::ToggleVisible {
                    item_id: row.item_id,
                    visible: !row.visible,
                });
            }
        });
    });

    if row_resp.response.hovered() {
        *hovered_this_frame = Some(row.item_id);
    }
}

/// Attaches the empty-area right-click menu (`Add ->`, `Group`, `Paste (Reference)`, `Paste (Duplicate)`).
fn attach_blank_context_menu(
    response: &egui::Response,
    has_copied_items: bool,
    action: &mut Option<SourceAction>,
) {
    response.context_menu(|ui| {
        let lang = active_language(ui.ctx());
        ui.menu_button(tr(lang, "Add"), |ui| {
            render_add_source_menu_items(ui, action);
        });
        if ui.button(tr(lang, "Group")).clicked() {
            *action = Some(SourceAction::CreateEmptyGroup);
            ui.close();
        }
        ui.separator();
        if ui
            .add_enabled(
                has_copied_items,
                Button::new(tr(lang, "Paste (Reference)")).shortcut_text("Ctrl+V"),
            )
            .clicked()
        {
            *action = Some(SourceAction::PasteReference);
            ui.close();
        }
        if ui
            .add_enabled(has_copied_items, Button::new(tr(lang, "Paste (Duplicate)")))
            .clicked()
        {
            *action = Some(SourceAction::PasteDuplicate);
            ui.close();
        }
    });
}

/// Attaches the complete OBS Studio 32.0.2 right-click context menu to a source row.
#[allow(clippy::too_many_arguments)]
fn attach_source_context_menu(
    response: &egui::Response,
    row: &RowView,
    can_group_selected: bool,
    has_copied_items: bool,
    has_copied_transform: bool,
    has_copied_filters: bool,
    action: &mut Option<SourceAction>,
) {
    let item_id = row.item_id;
    let source_id = row.source_id;
    let is_group = row.is_group;
    let is_child = row.is_child;
    let has_audio = row.has_audio;
    let mut hidden_in_mixer = row.hidden_in_mixer;
    let current_color = row.color_tag;
    let current_scale = row.scale_filter;
    let current_blend = row.blend_mode;
    let current_method = row.blend_method;

    response.context_menu(|ui| {
        let lang = active_language(ui.ctx());
        let name = row.name.clone();
        ui.menu_button(tr(lang, "Add"), |ui| {
            render_add_source_menu_items(ui, action);
        });

        ui.separator();

        if ui
            .add_enabled(can_group_selected, Button::new(tr(lang, "Group Selected Items")))
            .clicked()
        {
            *action = Some(SourceAction::GroupSelected);
            ui.close();
        }
        if is_group && ui.button(tr(lang, "Ungroup")).clicked() {
            *action = Some(SourceAction::Ungroup(item_id));
            ui.close();
        }

        // Set Color -> Clear + 8 OBS translucent color presets.
        ui.menu_button(tr(lang, "Set Color"), |ui| {
            ui.set_min_width(156.0);
            if ui
                .selectable_label(current_color.is_none(), tr(lang, "Clear"))
                .clicked()
            {
                *action = Some(SourceAction::SetColorTag {
                    item_id,
                    color: None,
                });
                ui.close();
            }
            ui.separator();
            for &(label, rgba) in &OBS_COLOR_TAG_PRESETS {
                let is_active = current_color == Some(rgba);
                let resp = color_preset_menu_item(ui, tr(lang, label), rgba, is_active);
                if resp.clicked() {
                    *action = Some(SourceAction::SetColorTag {
                        item_id,
                        color: Some(rgba),
                    });
                    ui.close();
                }
            }
        });

        if has_audio
            && ui
                .checkbox(&mut hidden_in_mixer, tr(lang, "Hide in Mixer"))
                .changed()
        {
            *action = Some(SourceAction::ToggleHideInMixer(source_id));
            ui.close();
        }

        ui.separator();

        if ui
            .add(Button::new(tr(lang, "Copy")).shortcut_text("Ctrl+C"))
            .clicked()
        {
            *action = Some(SourceAction::CopyItems(item_id));
            ui.close();
        }
        if ui
            .add_enabled(
                has_copied_items,
                Button::new(tr(lang, "Paste (Reference)")).shortcut_text("Ctrl+V"),
            )
            .clicked()
        {
            *action = Some(SourceAction::PasteReference);
            ui.close();
        }
        if ui
            .add_enabled(has_copied_items, Button::new(tr(lang, "Paste (Duplicate)")))
            .clicked()
        {
            *action = Some(SourceAction::PasteDuplicate);
            ui.close();
        }
        if ui.button(tr(lang, "Copy Filters")).clicked() {
            *action = Some(SourceAction::CopyFilters(source_id));
            ui.close();
        }
        if ui
            .add_enabled(has_copied_filters, Button::new(tr(lang, "Paste Filters")))
            .clicked()
        {
            *action = Some(SourceAction::PasteFilters(source_id));
            ui.close();
        }

        ui.separator();

        // Transform -> full OBS transform suite.
        ui.menu_button(tr(lang, "Transform"), |ui| {
            if ui
                .add(Button::new(tr(lang, "Edit Transform...")).shortcut_text("Ctrl+E"))
                .clicked()
            {
                *action = Some(SourceAction::OpenTransform(item_id));
                ui.close();
            }
            if ui
                .add(Button::new(tr(lang, "Copy Transform")).shortcut_text("Ctrl+Shift+C"))
                .clicked()
            {
                *action = Some(SourceAction::CopyTransform(item_id));
                ui.close();
            }
            if ui
                .add_enabled(
                    has_copied_transform,
                    Button::new(tr(lang, "Paste Transform")).shortcut_text("Ctrl+Shift+V"),
                )
                .clicked()
            {
                *action = Some(SourceAction::PasteTransform(item_id));
                ui.close();
            }
            if ui
                .add(Button::new(tr(lang, "Reset Transform")).shortcut_text("Ctrl+R"))
                .clicked()
            {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::Reset,
                });
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Rotate 90 degrees CW")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::RotateCw90,
                });
                ui.close();
            }
            if ui.button(tr(lang, "Rotate 90 degrees CCW")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::RotateCcw90,
                });
                ui.close();
            }
            if ui.button(tr(lang, "Rotate 180 degrees")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::Rotate180,
                });
                ui.close();
            }
            ui.separator();
            if ui.button(tr(lang, "Flip Horizontal")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::FlipHorizontal,
                });
                ui.close();
            }
            if ui.button(tr(lang, "Flip Vertical")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::FlipVertical,
                });
                ui.close();
            }
            ui.separator();
            if ui
                .add(Button::new(tr(lang, "Fit to screen")).shortcut_text("Ctrl+F"))
                .clicked()
            {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::FitToScreen,
                });
                ui.close();
            }
            if ui
                .add(Button::new(tr(lang, "Stretch to screen")).shortcut_text("Ctrl+S"))
                .clicked()
            {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::StretchToScreen,
                });
                ui.close();
            }
            if ui
                .add(Button::new(tr(lang, "Center to screen")).shortcut_text("Ctrl+D"))
                .clicked()
            {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::CenterToScreen,
                });
                ui.close();
            }
            if ui.button(tr(lang, "Center Horizontally")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::CenterHorizontally,
                });
                ui.close();
            }
            if ui.button(tr(lang, "Center Vertically")).clicked() {
                *action = Some(SourceAction::ApplyTransform {
                    item_id,
                    transform: TransformAction::CenterVertically,
                });
                ui.close();
            }
        });

        // Order -> Up, Down, Top, Bottom.
        if !is_child {
            ui.menu_button(tr(lang, "Order"), |ui| {
                if ui.button(tr(lang, "Move Up")).clicked() {
                    *action = Some(SourceAction::Reorder {
                        item_id,
                        movement: OrderMove::Up,
                    });
                    ui.close();
                }
                if ui.button(tr(lang, "Move Down")).clicked() {
                    *action = Some(SourceAction::Reorder {
                        item_id,
                        movement: OrderMove::Down,
                    });
                    ui.close();
                }
                ui.separator();
                if ui.button(tr(lang, "Move to Top")).clicked() {
                    *action = Some(SourceAction::Reorder {
                        item_id,
                        movement: OrderMove::Top,
                    });
                    ui.close();
                }
                if ui.button(tr(lang, "Move to Bottom")).clicked() {
                    *action = Some(SourceAction::Reorder {
                        item_id,
                        movement: OrderMove::Bottom,
                    });
                    ui.close();
                }
            });
        }

        // Scale Filtering -> Disable, Point, Bicubic, Bilinear, Area, Lanczos.
        ui.menu_button(tr(lang, "Scale Filtering"), |ui| {
            for &(scale_filter, label) in &SCALE_FILTER_OPTIONS {
                if ui
                    .selectable_label(current_scale == scale_filter, tr(lang, label))
                    .clicked()
                {
                    *action = Some(SourceAction::SetScaleFilter {
                        item_id,
                        scale_filter,
                    });
                    ui.close();
                }
            }
        });

        // Blending Mode -> Normal, Additive, Subtract, Screen, Multiply, Lighten, Darken.
        ui.menu_button(tr(lang, "Blending Mode"), |ui| {
            for &(blend_mode, label) in &BLEND_MODE_OPTIONS {
                if ui
                    .selectable_label(current_blend == blend_mode, tr(lang, label))
                    .clicked()
                {
                    *action = Some(SourceAction::SetBlendMode {
                        item_id,
                        blend_mode,
                    });
                    ui.close();
                }
            }
        });

        // Blending Method -> Default, SRGB Off.
        ui.menu_button(tr(lang, "Blending Method"), |ui| {
            for &(blend_method, label) in &BLEND_METHOD_OPTIONS {
                if ui
                    .selectable_label(current_method == blend_method, tr(lang, label))
                    .clicked()
                {
                    *action = Some(SourceAction::SetBlendMethod {
                        item_id,
                        blend_method,
                    });
                    ui.close();
                }
            }
        });

        ui.separator();

        if ui.button(tr(lang, "Screenshot (Source)")).clicked() {
            *action = Some(SourceAction::ScreenshotSource(source_id));
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Rename")).clicked() {
            *action = Some(SourceAction::StartRename {
                item_id,
                current_name: name.clone(),
            });
            ui.close();
        }
        if ui
            .add_enabled(!is_child, Button::new(tr(lang, "Remove")))
            .clicked()
        {
            *action = Some(SourceAction::RemoveItem(item_id));
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Filters")).clicked() {
            *action = Some(SourceAction::OpenFilters(source_id));
            ui.close();
        }
        if ui.button(tr(lang, "Properties")).clicked() {
            *action = Some(SourceAction::OpenProperties(source_id));
            ui.close();
        }
    });
}

/// Paints one color-swatch row inside the `Set Color` submenu.
fn color_preset_menu_item(
    ui: &mut egui::Ui,
    label: &str,
    rgba: [u8; 4],
    selected: bool,
) -> egui::Response {
    let palette = theme::active_palette(ui.ctx());
    let desired = Vec2::new(ui.available_width().max(150.0), 22.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, CornerRadius::same(3), palette.primary);
        } else if response.hovered() {
            painter.rect_filled(rect, CornerRadius::same(3), palette.button_hover);
        }
        let swatch = egui::Rect::from_center_size(
            egui::pos2(rect.min.x + 12.0, rect.center().y),
            Vec2::splat(12.0),
        );
        painter.rect_filled(
            swatch,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], 255),
        );
        painter.text(
            egui::pos2(swatch.max.x + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            if selected {
                palette.text_on_primary
            } else {
                palette.text
            },
        );
    }
    response
}

/// Renders the complete alphabetical OBS Studio 32.0.2 `+` Add Source menu entries.
fn render_add_source_menu_items(ui: &mut egui::Ui, action: &mut Option<SourceAction>) {
    ui.set_min_width(226.0);
    let lang = active_language(ui.ctx());
    let builtin_descs = SourceRegistry::descriptors();

    for &(type_id, display_name) in &OBS_ADD_SOURCE_ENTRIES {
        let tip = builtin_descs
            .iter()
            .find(|d| d.type_id == type_id)
            .map(|d| tr(lang, d.description));
        let icon = icon_for_source_type(type_id);
        let localized_name = tr(lang, display_name);
        if add_source_menu_item(ui, icon, localized_name, tip).clicked() {
            *action = Some(SourceAction::AddNewSource {
                type_id: type_id.to_owned(),
                display_name: localized_name.to_owned(),
            });
            ui.close();
        }
    }

    ui.separator();

    for &(type_id, display_name) in &OBS_ADD_SOURCE_EXTRA_ENTRIES {
        let tip = builtin_descs
            .iter()
            .find(|d| d.type_id == type_id)
            .map(|d| tr(lang, d.description));
        let icon = icon_for_source_type(type_id);
        let localized_name = tr(lang, display_name);
        if add_source_menu_item(ui, icon, localized_name, tip).clicked() {
            if type_id == "group" {
                *action = Some(SourceAction::CreateEmptyGroup);
            } else {
                *action = Some(SourceAction::AddNewSource {
                    type_id: type_id.to_owned(),
                    display_name: localized_name.to_owned(),
                });
            }
            ui.close();
        }
    }
}

/// Renders one icon-prefixed entry inside the `+` Add Source popup menu.
fn add_source_menu_item(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    tooltip: Option<&str>,
) -> egui::Response {
    let palette = theme::active_palette(ui.ctx());
    let desired = Vec2::new(ui.available_width().max(216.0), 22.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, CornerRadius::same(3), palette.button_hover);
        }
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.min.x + 12.0, rect.center().y),
            Vec2::splat(14.0),
        );
        paint_icon(painter, icon_rect, icon, palette.text);
        painter.text(
            egui::pos2(icon_rect.max.x + 7.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            palette.text,
        );
    }
    if let Some(tip) = tooltip {
        response.on_hover_text(tip)
    } else {
        response
    }
}

/// Renders the pinned `28px` flat bottom toolbar (`Plus`, `Trash`, `Gear`, `ArrowUp`, `ArrowDown`)
/// matching OBS Studio's exact 5 Sources dock toolbar buttons.
fn render_bottom_toolbar(
    ui: &mut egui::Ui,
    selected_top_level: &[(SceneItemId, SourceId)],
    action: &mut Option<SourceAction>,
) {
    let palette = theme::active_palette(ui.ctx());
    let lang = active_language(ui.ctx());
    let primary_selected = selected_top_level.first().copied();
    let has_selection = !selected_top_level.is_empty();

    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let icon_btn = Vec2::new(24.0, 22.0);

        // 1. Plus — Add Source popup listing all OBS 32 source types alphabetically.
        let add_btn = flat_icon_button(
            ui,
            icon_btn,
            Icon::Plus,
            palette.text,
            tr(lang, "Add Source"),
        );

        let add_popup_id = ui.scope_id().with("robs_add_source_popup");
        Popup::from_toggle_button_response(&add_btn)
            .id(add_popup_id)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                render_add_source_menu_items(ui, action);
            });

        // 2. Trash — Remove Selected Source(s).
        let remove_tint = if has_selection {
            palette.text
        } else {
            palette.text_muted
        };
        if ui
            .add_enabled_ui(has_selection, |ui| {
                flat_icon_button(
                    ui,
                    icon_btn,
                    Icon::Trash,
                    remove_tint,
                    tr(lang, "Remove Selected Source(s)"),
                )
            })
            .inner
            .clicked()
        {
            *action = Some(SourceAction::RemoveSelected);
        }

        let has_primary = primary_selected.is_some();
        let primary_tint = if has_primary {
            palette.text
        } else {
            palette.text_muted
        };

        // 3. Gear — Open Source Properties.
        if ui
            .add_enabled_ui(has_primary, |ui| {
                flat_icon_button(
                    ui,
                    icon_btn,
                    Icon::Gear,
                    primary_tint,
                    tr(lang, "Open Source Properties"),
                )
            })
            .inner
            .clicked()
        {
            if let Some((_, source_id)) = primary_selected {
                *action = Some(SourceAction::OpenProperties(source_id));
            }
        }

        // 4. ArrowUp — Move Source Up.
        if ui
            .add_enabled_ui(has_primary, |ui| {
                flat_icon_button(
                    ui,
                    icon_btn,
                    Icon::ArrowUp,
                    primary_tint,
                    tr(lang, "Move Source Up"),
                )
            })
            .inner
            .clicked()
        {
            if let Some((item_id, _)) = primary_selected {
                *action = Some(SourceAction::Reorder {
                    item_id,
                    movement: OrderMove::Up,
                });
            }
        }

        // 5. ArrowDown — Move Source Down.
        if ui
            .add_enabled_ui(has_primary, |ui| {
                flat_icon_button(
                    ui,
                    icon_btn,
                    Icon::ArrowDown,
                    primary_tint,
                    tr(lang, "Move Source Down"),
                )
            })
            .inner
            .clicked()
        {
            if let Some((item_id, _)) = primary_selected {
                *action = Some(SourceAction::Reorder {
                    item_id,
                    movement: OrderMove::Down,
                });
            }
        }
    });
}

/// Ensures `item_id` is selected in `scene_id` before executing a selection-based command.
fn ensure_item_selected(runtime: &StudioRuntime, scene_id: SceneId, item_id: SceneItemId) {
    let mut engine = runtime.engine.write();
    if let Some(scene) = engine.get_scene_mut(scene_id) {
        let already_selected = scene.get_item(item_id).is_some_and(|i| i.selected);
        if !already_selected {
            scene.select_item(item_id, false);
        }
    }
}

/// Applies a queued [`SourceAction`] to the runtime, engine, and UI state.
fn apply_source_action(
    ui: &egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    scene_id: SceneId,
    rename_focus_id: egui::Id,
    action: SourceAction,
) {
    match action {
        SourceAction::Select { item_id, additive } => {
            let mut engine = runtime.engine.write();
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                scene.select_item(item_id, additive);
            }
        }
        SourceAction::ToggleVisible { item_id, visible } => {
            let mut engine = runtime.engine.write();
            let _ = engine.set_item_visible(scene_id, item_id, visible);
        }
        SourceAction::ToggleLocked { item_id, locked } => {
            let mut engine = runtime.engine.write();
            let _ = engine.set_item_locked(scene_id, item_id, locked);
        }
        SourceAction::OpenProperties(source_id) => {
            ui_state.properties_source = Some(source_id);
        }
        SourceAction::OpenFilters(source_id) => {
            ui_state.filters_source = Some(source_id);
        }
        SourceAction::OpenTransform(item_id) => {
            ensure_item_selected(runtime, scene_id, item_id);
            ui_state.show_transform_dialog = true;
        }
        SourceAction::StartRename {
            item_id,
            current_name,
        } => {
            ui_state.rename_item_target = Some((item_id, current_name));
            ui.data_mut(|d| {
                d.insert_temp(rename_focus_id, true);
            });
        }
        SourceAction::CommitRename {
            item_id,
            source_id,
            new_name,
        } => {
            let trimmed = new_name.trim();
            if !trimmed.is_empty() {
                let mut engine = runtime.engine.write();
                if engine.rename_source(source_id, trimmed).is_err() {
                    if let Some(scene) = engine.get_scene_mut(scene_id) {
                        if let Some(item) = scene.get_item_mut(item_id) {
                            item.name = trimmed.to_owned();
                        }
                    }
                }
            }
            ui_state.rename_item_target = None;
        }
        SourceAction::CancelRename => {
            ui_state.rename_item_target = None;
        }
        SourceAction::GroupSelected => {
            let mut engine = runtime.engine.write();
            let existing: Vec<String> = engine
                .collection
                .sources
                .iter()
                .map(|s| s.name.clone())
                .collect();
            let group_name = next_unique_source_name(&existing, "Group");
            if let Ok(group_src_id) =
                engine.create_source("group", &group_name, SourceKind::Group, SourceCaps::VIDEO)
            {
                let sizes: HashMap<SourceId, (u32, u32)> = engine
                    .collection
                    .sources
                    .iter()
                    .map(|s| (s.id, (s.width, s.height)))
                    .collect();
                engine.push_undo(format!("Group Selected into '{group_name}'"));
                if let Some(scene) = engine.get_scene_mut(scene_id) {
                    let _ = scene.group_selected_items(group_name, group_src_id, &sizes);
                }
            }
        }
        SourceAction::CreateEmptyGroup => {
            let lang = active_language(ui.ctx());
            let group_name = {
                let mut engine = runtime.engine.write();
                let existing: Vec<String> = engine
                    .collection
                    .sources
                    .iter()
                    .map(|s| s.name.clone())
                    .collect();
                let name = next_unique_source_name(&existing, tr(lang, "Group"));
                if let Ok(group_src_id) =
                    engine.create_source("group", &name, SourceKind::Group, SourceCaps::VIDEO)
                {
                    if let Ok(item_id) = engine.add_source_to_scene(scene_id, group_src_id) {
                        if let Some(scene) = engine.get_scene_mut(scene_id) {
                            if let Some(item) = scene.get_item_mut(item_id) {
                                item.group_children = Some(Vec::new());
                            }
                            scene.select_item(item_id, false);
                        }
                    }
                    Some(name)
                } else {
                    None
                }
            };
            if let Some(name) = group_name {
                ui_state.set_status(if lang.is_zh() {
                    format!("已创建分组：{name}")
                } else {
                    format!("Created group: {name}")
                });
            }
        }
        SourceAction::Ungroup(item_id) => {
            let mut engine = runtime.engine.write();
            engine.push_undo("Ungroup Items");
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                let _ = scene.ungroup_item(item_id);
            }
        }
        SourceAction::SetColorTag { item_id, color } => {
            let mut engine = runtime.engine.write();
            engine.push_undo("Set Source Color");
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(item_id) {
                    item.color_tag = color;
                }
            }
        }
        SourceAction::ToggleHideInMixer(source_id) => {
            let mut engine = runtime.engine.write();
            if let Some(src) = engine.get_source_mut(source_id) {
                src.audio.hidden_in_mixer = !src.audio.hidden_in_mixer;
            }
        }
        SourceAction::CopyItems(item_id) => {
            ensure_item_selected(runtime, scene_id, item_id);
            copy_selected_items(runtime, ui_state);
        }
        SourceAction::PasteReference => {
            paste_items_reference(runtime, ui_state);
        }
        SourceAction::PasteDuplicate => {
            paste_items_duplicate(runtime, ui_state);
        }
        SourceAction::CopyFilters(source_id) => {
            copy_source_filters(runtime, ui_state, source_id);
        }
        SourceAction::PasteFilters(source_id) => {
            paste_source_filters(runtime, ui_state, source_id);
        }
        SourceAction::CopyTransform(item_id) => {
            ensure_item_selected(runtime, scene_id, item_id);
            copy_selected_transform(runtime, ui_state);
        }
        SourceAction::PasteTransform(item_id) => {
            ensure_item_selected(runtime, scene_id, item_id);
            paste_transform_to_selected(runtime, ui_state);
        }
        SourceAction::ApplyTransform { item_id, transform } => {
            let lang = active_language(ui.ctx());
            ensure_item_selected(runtime, scene_id, item_id);
            let updated = {
                let mut engine = runtime.engine.write();
                apply_transform_action(&mut engine, transform)
            };
            if updated > 0 {
                ui_state.set_status(tr(lang, transform.status_label()));
            }
        }
        SourceAction::Reorder { item_id, movement } => {
            let mut engine = runtime.engine.write();
            let _ = engine.reorder_scene_item(scene_id, item_id, movement);
        }
        SourceAction::SetScaleFilter {
            item_id,
            scale_filter,
        } => {
            let mut engine = runtime.engine.write();
            engine.push_undo("Change Scale Filtering");
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(item_id) {
                    item.scale_filter = scale_filter;
                }
            }
        }
        SourceAction::SetBlendMode {
            item_id,
            blend_mode,
        } => {
            let mut engine = runtime.engine.write();
            engine.push_undo("Change Blending Mode");
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(item_id) {
                    item.blend_mode = blend_mode;
                }
            }
        }
        SourceAction::SetBlendMethod {
            item_id,
            blend_method,
        } => {
            let mut engine = runtime.engine.write();
            engine.push_undo("Change Blending Method");
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(item_id) {
                    item.blend_method = blend_method;
                }
            }
        }
        SourceAction::ScreenshotSource(source_id) => {
            let lang = active_language(ui.ctx());
            match runtime.save_source_screenshot(source_id) {
                Ok(path) => ui_state.set_status(if lang.is_zh() {
                    format!("已保存来源截图：{}", Path::new(&path).display())
                } else {
                    format!("Saved source screenshot: {}", Path::new(&path).display())
                }),
                Err(err) => ui_state.set_status(if lang.is_zh() {
                    format!("截图失败：{err}")
                } else {
                    format!("Screenshot failed: {err}")
                }),
            }
        }
        SourceAction::RemoveItem(item_id) => {
            let mut engine = runtime.engine.write();
            let _ = engine.remove_scene_item(scene_id, item_id);
            if ui_state
                .rename_item_target
                .as_ref()
                .is_some_and(|(target_id, _)| *target_id == item_id)
            {
                ui_state.rename_item_target = None;
            }
        }
        SourceAction::RemoveSelected => {
            let mut engine = runtime.engine.write();
            let selected_ids: Vec<SceneItemId> = engine
                .get_scene(scene_id)
                .map(|scene| {
                    scene
                        .items
                        .iter()
                        .filter(|item| item.selected)
                        .map(|item| item.id)
                        .collect()
                })
                .unwrap_or_default();
            for item_id in selected_ids {
                let _ = engine.remove_scene_item(scene_id, item_id);
            }
        }
        SourceAction::AddNewSource {
            type_id,
            display_name,
        } => {
            if let Some(source_id) = runtime.create_and_add_source(&type_id, &display_name) {
                // Select the newly appended top item in the active edit scene.
                {
                    let mut engine = runtime.engine.write();
                    if let Some(scene) = engine.get_scene_mut(scene_id) {
                        if let Some(last_id) = scene.items.last().map(|i| i.id) {
                            scene.select_item(last_id, false);
                        }
                    }
                }
                let lang = active_language(ui.ctx());
                ui_state.properties_source = Some(source_id);
                ui_state.set_status(if lang.is_zh() {
                    format!("已添加来源：{display_name}")
                } else {
                    format!("Added source: {display_name}")
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_type_glyph_covers_all_builtin_and_capture_types() {
        assert_eq!(source_type_glyph("color_source", false), "[C]");
        assert_eq!(source_type_glyph("image_source", false), "[I]");
        assert_eq!(source_type_glyph("text_source", false), "[T]");
        assert_eq!(source_type_glyph("slideshow", false), "[S]");
        assert_eq!(source_type_glyph("test_pattern", false), "[S]");
        assert_eq!(source_type_glyph("media_source", false), "[M]");
        assert_eq!(source_type_glyph("display_capture", false), "[D]");
        assert_eq!(source_type_glyph("window_capture", false), "[W]");
        assert_eq!(source_type_glyph("game_capture", false), "[G]");
        assert_eq!(source_type_glyph("browser_source", false), "[B]");
        assert_eq!(source_type_glyph("camera_capture", false), "[V]");
        assert_eq!(source_type_glyph("process_audio_capture", false), "[A]");
        assert_eq!(source_type_glyph("audio_input_capture", false), "[A]");
        assert_eq!(source_type_glyph("audio_output_capture", false), "[A]");
        assert_eq!(source_type_glyph("group", true), "[G]");

        // Every SourceRegistry descriptor produces a non-empty bracketed glyph.
        for desc in SourceRegistry::descriptors() {
            let g = source_type_glyph(desc.type_id, false);
            assert!(g.starts_with('[') && g.ends_with(']'));
        }
    }

    #[test]
    fn obs_add_source_menu_is_alphabetical_and_complete() {
        assert_eq!(OBS_ADD_SOURCE_ENTRIES.len(), 14);
        let labels: Vec<&str> = OBS_ADD_SOURCE_ENTRIES.iter().map(|(_, l)| *l).collect();
        let mut sorted = labels.clone();
        sorted.sort_by_key(|s| s.to_ascii_lowercase());
        assert_eq!(labels, sorted, "OBS + menu must be alphabetical");

        assert_eq!(OBS_ADD_SOURCE_EXTRA_ENTRIES.len(), 2);
        assert_eq!(OBS_ADD_SOURCE_EXTRA_ENTRIES[0], ("group", "Group"));
        assert_eq!(
            OBS_ADD_SOURCE_EXTRA_ENTRIES[1],
            ("test_pattern", "Test Pattern")
        );
    }

    #[test]
    fn color_tag_presets_expose_eight_translucent_obs_colors() {
        assert_eq!(OBS_COLOR_TAG_PRESETS.len(), 8);
        for (label, rgba) in OBS_COLOR_TAG_PRESETS {
            assert!(!label.is_empty());
            assert!(rgba[3] > 0 && rgba[3] < 255, "preset must be translucent");
        }
    }

    #[test]
    fn capture_source_entries_include_all_seven_platform_types() {
        let entries = capture_source_entries();
        assert_eq!(entries.len(), 7);
        let names: Vec<&str> = entries.iter().map(|(_, name, _)| *name).collect();
        assert_eq!(
            names,
            vec![
                "Application Audio Capture (BETA)",
                "Audio Input Capture",
                "Audio Output Capture",
                "Display Capture",
                "Game Capture",
                "Video Capture Device",
                "Window Capture",
            ]
        );
    }

    #[test]
    fn display_order_reverses_back_to_front_draw_order() {
        let order: Vec<usize> = display_order_indices(4).collect();
        assert_eq!(order, vec![3, 2, 1, 0]);
        assert!(display_order_indices(0).next().is_none());
    }

    #[test]
    fn next_unique_source_name_avoids_collisions() {
        let existing = vec![
            "Color Source".to_owned(),
            "Color Source 2".to_owned(),
        ];
        assert_eq!(
            next_unique_source_name(&existing, "Color Source"),
            "Color Source 3"
        );
        assert_eq!(next_unique_source_name(&existing, "Image"), "Image");
    }
}
