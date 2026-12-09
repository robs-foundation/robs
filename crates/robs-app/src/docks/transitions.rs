//! OBS Studio 28+ Yami Scene Transitions dock for selecting, timing, adding,
//! removing, and configuring scene transition presets.

use egui::{
    Align, Button, ComboBox, DragValue, Frame, Layout, Popup, PopupCloseBehavior, RichText,
    ScrollArea, Vec2,
};
use robs_core::{TransitionId, TransitionRecord};

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, flat_icon_button};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme;

/// Minimum configurable scene transition duration in milliseconds (matches OBS).
pub const MIN_TRANSITION_DURATION_MS: u32 = 50;

/// Maximum configurable scene transition duration in milliseconds (matches OBS).
pub const MAX_TRANSITION_DURATION_MS: u32 = 20_000;

/// Default scene transition duration in milliseconds (`300 ms`).
const DEFAULT_TRANSITION_DURATION_MS: u32 = 300;

/// Configurable transition types offered in the `+` Add Transition popup menu.
pub const ADDABLE_TRANSITIONS: [(&str, &str); 6] = [
    ("fade_transition", "Fade"),
    ("swipe_transition", "Swipe"),
    ("slide_transition", "Slide"),
    ("fade_to_color_transition", "Fade to Color"),
    ("wipe_transition", "Luma Wipe"),
    ("obs_stinger_transition", "Stinger"),
];

/// Clamps a user-supplied transition duration in milliseconds to OBS's valid range (`50..=20_000`).
#[must_use]
pub const fn clamp_transition_duration(duration_ms: u32) -> u32 {
    if duration_ms < MIN_TRANSITION_DURATION_MS {
        MIN_TRANSITION_DURATION_MS
    } else if duration_ms > MAX_TRANSITION_DURATION_MS {
        MAX_TRANSITION_DURATION_MS
    } else {
        duration_ms
    }
}

/// Computes a unique transition preset name based on `base` that does not collide with `existing`.
#[must_use]
pub fn next_unique_transition_name(existing: &[String], base: &str) -> String {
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

/// Snapshot of transition presets captured under a short read lock.
struct TransitionsSnapshot {
    transitions: Vec<(TransitionId, String, String, Option<u32>)>,
    current_id: Option<TransitionId>,
    duration_ms: u32,
}

/// Deferred user mutation queued from the Scene Transitions dock.
enum TransitionAction {
    Select(TransitionId),
    SetDuration(u32),
    Add {
        type_id: &'static str,
        base_name: &'static str,
    },
    Remove(TransitionId),
    ShowPropertiesStatus(String),
}

/// Renders the OBS Studio 32.0.2 Yami Scene Transitions dock.
///
/// Matches OBS Studio's exact compact vertical layout:
/// 1. Full-width active transition preset ComboBox (`Fade`, `Cut`, custom transitions).
/// 2. Right-aligned flat borderless icon row (`Plus`, `Trash`, `MoreVert`) directly below.
/// 3. Compact `Duration` label + `[ 300 ms ]` [`DragValue`] row right below (hidden for
///    fixed-duration transitions such as `Cut`).
pub fn render(ui: &mut egui::Ui, runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let snap = {
        let engine = runtime.engine.read();
        TransitionsSnapshot {
            transitions: engine
                .collection
                .transitions
                .iter()
                .map(|t| (t.id, t.name.clone(), t.type_id.clone(), t.fixed_duration_ms))
                .collect(),
            current_id: engine.collection.current_transition,
            duration_ms: engine.collection.transition_duration_ms,
        }
    };

    let selected_record = snap
        .current_id
        .and_then(|id| snap.transitions.iter().find(|(tid, _, _, _)| *tid == id))
        .or_else(|| snap.transitions.first());

    let selected_name = selected_record
        .map(|(_, name, _, _)| name.as_str())
        .unwrap_or("None");
    let selected_type_id = selected_record
        .map(|(_, _, type_id, _)| type_id.as_str())
        .unwrap_or("");
    let selected_fixed_duration = selected_record.and_then(|(_, _, _, fixed)| *fixed);
    let selected_id = selected_record.map(|(id, _, _, _)| *id);

    let can_remove = selected_id.is_some()
        && snap.transitions.len() > 1
        && selected_fixed_duration.is_none();

    let palette = theme::active_palette(ui.ctx());
    let lang = active_language(ui.ctx());
    let mut action: Option<TransitionAction> = None;

    egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("robs_transitions_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(2.0);

                    // 1. Full-width active transition preset dropdown.
                    let combo_w = (ui.available_width() - 4.0).max(60.0);
                    ComboBox::from_id_salt("robs_scene_transition_combo")
                        .selected_text(tr(lang, selected_name))
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            for (id, name, _, _) in &snap.transitions {
                                let is_selected = selected_id == Some(*id);
                                if ui.selectable_label(is_selected, tr(lang, name)).clicked() {
                                    action = Some(TransitionAction::Select(*id));
                                }
                            }
                        });

                    // 2. Right-aligned flat icon row directly below ComboBox: [Plus] [Trash] [MoreVert].
                    ui.add_space(4.0);
                    let btn_size = Vec2::new(24.0, 22.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), btn_size.y),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        // Rightmost: MoreVert — Properties & transition options popup.
                        let more_btn = flat_icon_button(
                            ui,
                            btn_size,
                            Icon::MoreVert,
                            palette.text,
                            tr(lang, "Transition Properties & Options"),
                        );
                        let more_popup_id = ui.scope_id().with("robs_transition_more_popup");
                        Popup::from_toggle_button_response(&more_btn)
                            .id(more_popup_id)
                            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(164.0);
                                if ui.button(tr(lang, "Properties")).clicked() {
                                    let display_name = tr(lang, selected_name);
                                    let desc = if let Some(fixed) = selected_fixed_duration {
                                        if lang.is_zh() {
                                            format!(
                                                "转场“{display_name}”({selected_type_id}，固定 {fixed} ms)"
                                            )
                                        } else {
                                            format!(
                                                "Transition '{selected_name}' ({selected_type_id}, fixed {fixed} ms)"
                                            )
                                        }
                                    } else if lang.is_zh() {
                                        format!(
                                            "转场“{display_name}”({selected_type_id}，{} ms)",
                                            snap.duration_ms
                                        )
                                    } else {
                                        format!(
                                            "Transition '{selected_name}' ({selected_type_id}, {} ms)",
                                            snap.duration_ms
                                        )
                                    };
                                    action = Some(TransitionAction::ShowPropertiesStatus(desc));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        selected_fixed_duration.is_none(),
                                        Button::new(tr(lang, "Reset Duration (300 ms)")),
                                    )
                                    .clicked()
                                {
                                    action = Some(TransitionAction::SetDuration(
                                        DEFAULT_TRANSITION_DURATION_MS,
                                    ));
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(can_remove, Button::new(tr(lang, "Remove")))
                                    .clicked()
                                {
                                    if let Some(id) = selected_id {
                                        action = Some(TransitionAction::Remove(id));
                                    }
                                    ui.close();
                                }
                            });

                        // Middle: Trash — Remove Selected Transition.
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
                                    tr(lang, "Remove Selected Transition"),
                                )
                            })
                            .inner
                            .clicked()
                        {
                            if let Some(id) = selected_id {
                                action = Some(TransitionAction::Remove(id));
                            }
                        }

                        // Leftmost of trio: Plus — Add Transition popup.
                        let add_btn = flat_icon_button(
                            ui,
                            btn_size,
                            Icon::Plus,
                            palette.text,
                            tr(lang, "Add Transition"),
                        );
                        let add_popup_id = ui.scope_id().with("robs_add_transition_popup");
                        Popup::from_toggle_button_response(&add_btn)
                            .id(add_popup_id)
                            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(148.0);
                                for &(type_id, label) in &ADDABLE_TRANSITIONS {
                                    if ui.button(tr(lang, label)).clicked() {
                                        action = Some(TransitionAction::Add {
                                            type_id,
                                            base_name: label,
                                        });
                                        ui.close();
                                    }
                                }
                            });
                    });

                    // 3. Compact Duration label + [ 300 ms ] DragValue row (hidden for fixed-duration like Cut).
                    if selected_fixed_duration.is_none() {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(tr(lang, "Duration"))
                                    .color(palette.text)
                                    .size(12.5),
                            );

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut duration = clamp_transition_duration(snap.duration_ms);
                                let resp = ui.add(
                                    DragValue::new(&mut duration)
                                        .range(
                                            MIN_TRANSITION_DURATION_MS..=MAX_TRANSITION_DURATION_MS,
                                        )
                                        .speed(10.0)
                                        .suffix(" ms"),
                                );
                                if resp.changed() {
                                    action = Some(TransitionAction::SetDuration(
                                        clamp_transition_duration(duration),
                                    ));
                                }
                            });
                        });
                    }
                });
        });

    if let Some(act) = action {
        match act {
            TransitionAction::Select(id) => {
                let mut engine = runtime.engine.write();
                let _ = engine.set_current_transition(id);
            }
            TransitionAction::SetDuration(ms) => {
                let mut engine = runtime.engine.write();
                engine.set_transition_duration(ms);
            }
            TransitionAction::Add { type_id, base_name } => {
                let mut engine = runtime.engine.write();
                let existing: Vec<String> = engine
                    .collection
                    .transitions
                    .iter()
                    .map(|t| t.name.clone())
                    .collect();
                let name = next_unique_transition_name(&existing, base_name);
                let record = TransitionRecord::new(type_id, name, None);
                if let Ok(new_id) = engine.add_transition(record) {
                    let _ = engine.set_current_transition(new_id);
                }
            }
            TransitionAction::Remove(id) => {
                let mut engine = runtime.engine.write();
                let _ = engine.remove_transition(id);
            }
            TransitionAction::ShowPropertiesStatus(msg) => {
                ui_state.set_status(msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addable_transitions_cover_all_six_configurable_types() {
        let labels: Vec<&str> = ADDABLE_TRANSITIONS.iter().map(|(_, l)| *l).collect();
        assert_eq!(
            labels,
            vec![
                "Fade",
                "Swipe",
                "Slide",
                "Fade to Color",
                "Luma Wipe",
                "Stinger",
            ]
        );
    }

    #[test]
    fn clamp_transition_duration_enforces_obs_bounds() {
        assert_eq!(clamp_transition_duration(0), MIN_TRANSITION_DURATION_MS);
        assert_eq!(clamp_transition_duration(49), MIN_TRANSITION_DURATION_MS);
        assert_eq!(clamp_transition_duration(300), 300);
        assert_eq!(
            clamp_transition_duration(20_000),
            MAX_TRANSITION_DURATION_MS
        );
        assert_eq!(
            clamp_transition_duration(99_999),
            MAX_TRANSITION_DURATION_MS
        );
    }

    #[test]
    fn next_unique_transition_name_generates_numbered_suffixes() {
        let existing = vec!["Fade".to_owned(), "Fade 2".to_owned()];
        assert_eq!(next_unique_transition_name(&existing, "Fade"), "Fade 3");
        assert_eq!(next_unique_transition_name(&existing, "Swipe"), "Swipe");
    }
}
