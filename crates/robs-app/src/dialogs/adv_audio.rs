//! Advanced Audio Properties dialog matching OBS Studio's audio routing table.
//!
//! Renders a scrollable table over all audio-capable sources in the active
//! [`robs_core::SceneCollection`]:
//! `Name | Status | Volume (dB or %) | Mono | Balance (L-R) | Sync Offset (ms) | Monitoring | Tracks 1..6`,
//! paired with a `%` / `dB` volume display toggle and an `Active Sources Only` filter.

use std::collections::HashSet;

use egui::{RichText, Vec2};
use robs_audio::fader::{db_to_mul, mul_to_db};
use robs_core::{MonitoringType, SourceId, StudioEngine};

use crate::dialogs::settings::set_track_bit;
use crate::i18n::{active_language, tr};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{GREEN, RED, TEXT_MUTED};

/// Floor threshold in dB below which volume snaps to silent (`0.0` linear).
pub const SILENCE_FLOOR_DB: f32 = -96.0;

/// Maximum boost in dB exposed in Advanced Audio Properties (`+26 dB`, matching OBS).
pub const MAX_VOLUME_DB: f32 = 26.0;

/// Converts a linear volume multiplier to a clamped finite decibel readout in
/// `[SILENCE_FLOOR_DB, MAX_VOLUME_DB]`.
#[must_use]
pub fn linear_to_clamped_db(volume_mul: f32) -> f32 {
    let db = mul_to_db(volume_mul);
    if !db.is_finite() || db <= SILENCE_FLOOR_DB {
        SILENCE_FLOOR_DB
    } else {
        db.clamp(SILENCE_FLOOR_DB, MAX_VOLUME_DB)
    }
}

/// Converts a decibel value back into a linear multiplier, mapping values at or below
/// [`SILENCE_FLOOR_DB`] to exact `0.0`.
#[must_use]
pub fn clamped_db_to_linear(db: f32) -> f32 {
    if !db.is_finite() || db <= SILENCE_FLOOR_DB {
        0.0
    } else {
        db_to_mul(db.clamp(SILENCE_FLOOR_DB, MAX_VOLUME_DB))
    }
}

/// Returns the human-readable label for a [`MonitoringType`].
#[must_use]
pub const fn monitoring_label(mon: MonitoringType) -> &'static str {
    match mon {
        MonitoringType::None => "Monitor Off",
        MonitoringType::MonitorOnly => "Monitor Only (mute output)",
        MonitoringType::MonitorAndOutput => "Monitor and Output",
    }
}

/// Computes the set of [`SourceId`]s currently active in the Program or Preview scene.
#[must_use]
pub fn active_audio_source_ids(engine: &StudioEngine) -> HashSet<SourceId> {
    let mut active = HashSet::new();
    for scene_opt in [engine.program_scene(), engine.preview_scene()] {
        if let Some(scene) = scene_opt {
            for item in &scene.items {
                if item.visible {
                    active.insert(item.source_id);
                    if let Some(children) = &item.group_children {
                        for child in children {
                            if child.visible {
                                active.insert(child.source_id);
                            }
                        }
                    }
                }
            }
        }
    }
    // Global audio-only capture sources (not bound to video scene items) are always active
    // while enabled.
    for src in &engine.collection.sources {
        if src.enabled && src.has_audio() && !src.has_video() {
            active.insert(src.id);
        }
    }
    active
}

/// Row snapshot extracted from [`StudioEngine`] for rendering the table without holding locks.
struct AudioRowSnapshot {
    id: SourceId,
    name: String,
    active: bool,
    muted: bool,
    volume: f32,
    force_mono: bool,
    balance: f32,
    sync_offset_ms: i64,
    monitoring: MonitoringType,
    mixers_mask: u8,
}

/// Pending per-source audio mutation queued during UI rendering.
enum AudioMutation {
    Volume(SourceId, f32),
    ForceMono(SourceId, bool),
    Balance(SourceId, f32),
    SyncOffset(SourceId, i64),
    Monitoring(SourceId, MonitoringType),
    Mixers(SourceId, u8),
}

/// Renders the Advanced Audio Properties dialog window when `ui_state.show_adv_audio` is `true`.
pub fn render_adv_audio_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let active_only = ui_state.adv_audio_active_only;
    let percent_mode = ui_state.adv_audio_percent_mode;

    let rows: Vec<AudioRowSnapshot> = {
        let engine = runtime.engine.read();
        let active_set = active_audio_source_ids(&engine);
        engine
            .collection
            .sources
            .iter()
            .filter(|s| s.has_audio())
            .map(|s| AudioRowSnapshot {
                id: s.id,
                name: s.name.clone(),
                active: active_set.contains(&s.id),
                muted: s.audio.muted,
                volume: s.audio.volume,
                force_mono: s.audio.force_mono,
                balance: s.audio.balance,
                sync_offset_ms: s.audio.sync_offset_ms,
                monitoring: s.audio.monitoring,
                mixers_mask: s.audio.mixers_mask,
            })
            .filter(|row| !active_only || row.active)
            .collect()
    };

    let lang = active_language(ctx);
    let mut open = ui_state.show_adv_audio;
    let mut close_clicked = false;
    let mut mutations: Vec<AudioMutation> = Vec::new();

    egui::Window::new(tr(lang, "Advanced Audio Properties"))
        .id(egui::Id::unique("robs_adv_audio_window"))
        .open(&mut open)
        .resizable(true)
        .constrain(true)
        .collapsible(false)
        .default_size(Vec2::new(980.0, 420.0))
        .min_size(Vec2::new(760.0, 260.0))
        .show(ctx, |ui| {
            let footer_height = crate::dialogs::dialog_footer_height(ui);

            // Footer strictly pinned to bottom with Active Sources Only, Volume % toggle, and Close.
            egui::Panel::bottom("robs_adv_audio_footer")
                .exact_size(footer_height)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.checkbox(
                            &mut ui_state.adv_audio_active_only,
                            tr(lang, "Active Sources Only"),
                        );
                        ui.add_space(12.0);
                        ui.checkbox(
                            &mut ui_state.adv_audio_percent_mode,
                            tr(lang, "Volume in % (instead of dB)"),
                        );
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
                if rows.is_empty() {
                    ui.centered_and_justified(|ui| {
                        let msg = if active_only {
                            tr(lang, "No active audio sources in the current scene.")
                        } else {
                            tr(lang, "No audio-capable sources in this scene collection.")
                        };
                        ui.label(RichText::new(msg).color(TEXT_MUTED));
                    });
                    return;
                }

                egui::ScrollArea::both()
                    .id_salt("robs_adv_audio_table_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("robs_adv_audio_table")
                            .num_columns(8)
                            .striped(true)
                            .spacing([14.0, 8.0])
                            .show(ui, |ui| {
                                ui.strong(tr(lang, "Name"));
                                ui.strong(tr(lang, "Status"));
                                ui.strong(if percent_mode {
                                    tr(lang, "Volume (%)")
                                } else {
                                    tr(lang, "Volume (dB)")
                                });
                                ui.strong(tr(lang, "Mono"));
                                ui.strong(tr(lang, "Balance"));
                                ui.strong(tr(lang, "Sync Offset"));
                                ui.strong(tr(lang, "Audio Monitoring"));
                                ui.strong(tr(lang, "Tracks"));
                                ui.end_row();

                                for row in &rows {
                                    // 1. Name
                                    ui.horizontal(|ui| {
                                        ui.label(&row.name);
                                        if row.muted {
                                            ui.label(
                                                RichText::new(tr(lang, "(Muted)")).small().color(RED),
                                            );
                                        }
                                    });

                                    // 2. Status
                                    if row.active {
                                        ui.label(RichText::new(tr(lang, "Active")).color(GREEN));
                                    } else {
                                        ui.label(
                                            RichText::new(tr(lang, "Inactive")).color(TEXT_MUTED),
                                        );
                                    }

                                    // 3. Volume (dB or %)
                                    if percent_mode {
                                        let mut pct = row.volume * 100.0;
                                        let old = pct;
                                        ui.add(
                                            egui::DragValue::new(&mut pct)
                                                .speed(1.0)
                                                .range(0.0..=2000.0)
                                                .fixed_decimals(1)
                                                .suffix(" %"),
                                        );
                                        if (pct - old).abs() > 1e-4 {
                                            mutations
                                                .push(AudioMutation::Volume(row.id, pct / 100.0));
                                        }
                                    } else {
                                        let mut db = linear_to_clamped_db(row.volume);
                                        let old = db;
                                        ui.add(
                                            egui::DragValue::new(&mut db)
                                                .speed(0.2)
                                                .range(SILENCE_FLOOR_DB..=MAX_VOLUME_DB)
                                                .fixed_decimals(1)
                                                .suffix(" dB"),
                                        );
                                        if (db - old).abs() > 1e-4 {
                                            mutations.push(AudioMutation::Volume(
                                                row.id,
                                                clamped_db_to_linear(db),
                                            ));
                                        }
                                    }

                                    // 4. Mono
                                    let mut mono = row.force_mono;
                                    if ui.checkbox(&mut mono, "").changed() {
                                        mutations.push(AudioMutation::ForceMono(row.id, mono));
                                    }

                                    // 5. Balance (L - R)
                                    let mut bal = row.balance;
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(tr(lang, "L")).small().color(TEXT_MUTED),
                                        );
                                        let resp = ui.add(
                                            egui::Slider::new(&mut bal, 0.0..=1.0)
                                                .show_value(false),
                                        );
                                        ui.label(
                                            RichText::new(tr(lang, "R")).small().color(TEXT_MUTED),
                                        );
                                        if resp.double_clicked() {
                                            bal = 0.5;
                                            mutations.push(AudioMutation::Balance(row.id, 0.5));
                                        } else if (bal - row.balance).abs() > 1e-4 {
                                            mutations.push(AudioMutation::Balance(row.id, bal));
                                        }
                                    });

                                    // 6. Sync Offset (ms)
                                    let mut offset = row.sync_offset_ms;
                                    let old_off = offset;
                                    ui.add(
                                        egui::DragValue::new(&mut offset)
                                            .speed(1)
                                            .range(-950..=20_000)
                                            .suffix(" ms"),
                                    );
                                    if offset != old_off {
                                        mutations.push(AudioMutation::SyncOffset(row.id, offset));
                                    }

                                    // 7. Monitoring
                                    let mut mon = row.monitoring;
                                    egui::ComboBox::from_id_salt(("adv_audio_mon", row.id))
                                        .selected_text(tr(lang, monitoring_label(mon)))
                                        .width(190.0)
                                        .show_ui(ui, |ui| {
                                            for opt in [
                                                MonitoringType::None,
                                                MonitoringType::MonitorOnly,
                                                MonitoringType::MonitorAndOutput,
                                            ] {
                                                if ui
                                                    .selectable_value(
                                                        &mut mon,
                                                        opt,
                                                        tr(lang, monitoring_label(opt)),
                                                    )
                                                    .changed()
                                                {
                                                    mutations.push(AudioMutation::Monitoring(
                                                        row.id, mon,
                                                    ));
                                                }
                                            }
                                        });

                                    // 8. Tracks 1..6
                                    let mut mask = row.mixers_mask;
                                    let old_mask = mask;
                                    ui.horizontal(|ui| {
                                        for idx in 0..6usize {
                                            let mut on = (mask & (1 << idx)) != 0;
                                            if ui.checkbox(&mut on, format!("{}", idx + 1)).changed()
                                            {
                                                mask = set_track_bit(mask, idx, on);
                                            }
                                        }
                                    });
                                    if mask != old_mask {
                                        mutations.push(AudioMutation::Mixers(row.id, mask));
                                    }

                                    ui.end_row();
                                }
                            });
                    });
            });
        });

    if !mutations.is_empty() {
        let mut dirty_sources = HashSet::new();
        {
            let mut engine = runtime.engine.write();
            for m in mutations {
                match m {
                    AudioMutation::Volume(id, v) => {
                        let _ = engine.set_source_volume(id, v);
                        dirty_sources.insert(id);
                    }
                    AudioMutation::ForceMono(id, mono) => {
                        let _ = engine.set_source_force_mono(id, mono);
                        dirty_sources.insert(id);
                    }
                    AudioMutation::Balance(id, bal) => {
                        let _ = engine.set_source_balance(id, bal);
                        dirty_sources.insert(id);
                    }
                    AudioMutation::SyncOffset(id, off) => {
                        let _ = engine.set_source_sync_offset(id, off);
                        dirty_sources.insert(id);
                    }
                    AudioMutation::Monitoring(id, mon) => {
                        let _ = engine.set_source_monitoring(id, mon);
                        dirty_sources.insert(id);
                    }
                    AudioMutation::Mixers(id, mask) => {
                        let _ = engine.set_source_mixers(id, mask);
                        dirty_sources.insert(id);
                    }
                }
            }
        }
        for id in dirty_sources {
            runtime.sync_source_audio(id);
        }
    }

    if !open || close_clicked {
        ui_state.show_adv_audio = false;
        runtime.save_all_async();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robs_core::{SourceCaps, SourceKind};

    #[test]
    fn db_linear_helpers_roundtrip_and_handle_silence() {
        assert_eq!(linear_to_clamped_db(0.0), SILENCE_FLOOR_DB);
        assert_eq!(clamped_db_to_linear(SILENCE_FLOOR_DB), 0.0);
        assert_eq!(clamped_db_to_linear(-120.0), 0.0);
        assert!((linear_to_clamped_db(1.0) - 0.0).abs() < 1e-4);
        assert!((clamped_db_to_linear(0.0) - 1.0).abs() < 1e-4);

        let half_db = linear_to_clamped_db(0.5);
        assert!((half_db - (-6.0206)).abs() < 1e-3);
        assert!((clamped_db_to_linear(half_db) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn active_audio_sources_detects_visible_scene_items_and_global_audio() {
        let mut engine = StudioEngine::new_default();
        let scene_id = engine.collection.current_scene.expect("default scene");

        let media_id = engine
            .create_source(
                "media_source",
                "Clip",
                SourceKind::Input,
                SourceCaps::VIDEO | SourceCaps::AUDIO,
            )
            .expect("create media");
        let item_id = engine
            .add_source_to_scene(scene_id, media_id)
            .expect("add media to scene");

        let mic_id = engine
            .create_source(
                "audio_input_capture",
                "Mic",
                SourceKind::Input,
                SourceCaps::AUDIO,
            )
            .expect("create mic");

        let active = active_audio_source_ids(&engine);
        assert!(active.contains(&media_id));
        assert!(active.contains(&mic_id));

        engine
            .set_item_visible(scene_id, item_id, false)
            .expect("hide media");
        let active_after = active_audio_source_ids(&engine);
        assert!(!active_after.contains(&media_id));
        assert!(active_after.contains(&mic_id));
    }

    #[test]
    fn adv_audio_window_panel_layout_has_zero_runaway_growth() {
        let ctx = egui::Context::default();
        let mut sizes: Vec<Vec2> = Vec::new();
        let mut active_only = false;
        let mut percent_mode = false;

        for _ in 0..8 {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 800.0),
            ));
            let mut out = ctx.run_ui(raw, |root_ui| {
                let win_resp = egui::Window::new("Advanced Audio Properties")
                    .id(egui::Id::unique("test_adv_audio_stability_window"))
                    .resizable(true)
                    .constrain(true)
                    .collapsible(false)
                    .default_size(Vec2::new(980.0, 420.0))
                    .min_size(Vec2::new(760.0, 260.0))
                    .show(root_ui.ctx(), |ui| {
                        let footer_h = crate::dialogs::dialog_footer_height(ui);
                        egui::Panel::bottom("test_adv_audio_footer")
                            .exact_size(footer_h)
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                            .show(ui, |ui| {
                                ui.horizontal_centered(|ui| {
                                    ui.checkbox(&mut active_only, "Active Sources Only");
                                    ui.add_space(12.0);
                                    ui.checkbox(&mut percent_mode, "Volume in % (instead of dB)");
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
                                egui::ScrollArea::both()
                                    .id_salt("test_adv_audio_scroll")
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.label("Audio table row");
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
                "Advanced Audio window drifted from {settled:?} to {sz:?}: all={sizes:?}"
            );
        }
    }
}
