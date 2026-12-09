//! Legacy OBS Studio Importer dialog, Add Source name prompt modal, and About ROBS dialog.
//!
//! - [`render_obs_import_dialog`]: Auto-detects legacy OBS Studio installations via
//!   [`detect_obs_installation`], allows inspecting any custom OBS config directory via
//!   [`inspect_obs_dir`], invokes [`StudioRuntime::run_obs_migration`] non-destructively,
//!   and displays the full [`MigrationReport`].
//! - [`render_add_source_modal`]: Prompts the user for a source name when adding a new
//!   source (`ui_state.add_source_modal` + `ui_state.add_source_name_buf`), delegates
//!   live instantiation to [`StudioRuntime::create_and_add_source`], and opens its Properties.
//! - [`render_about_dialog`]: Displays ROBS version, clean-room Rust architecture
//!   summary, and license information (`ui_state.show_about`).

use std::path::{Path, PathBuf};

use egui::{RichText, Vec2};
use robs_core::SourceRecord;
use robs_migrate::{MigrationReport, ObsInstallation, detect_obs_installation, inspect_obs_dir};
use robs_sources::SourceRegistry;

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, icon_for_source_type, paint_icon};
use crate::runtime::StudioRuntime;
use crate::state::UiState;
use crate::theme::{GREEN, PRIMARY, PRIMARY_LIGHTER, RED, TEXT_MUTED, YELLOW};

/// Transient discovery state cached in egui memory while the Legacy OBS Importer modal is open.
#[derive(Clone, Debug, Default)]
struct ObsImportScanState {
    initialized: bool,
    import_secrets: bool,
    installation: Option<ObsInstallation>,
    inspect_error: Option<String>,
    migrate_error: Option<String>,
}

/// Formats a byte count into a compact human-readable string (`B`, `KB`, `MB`).
#[must_use]
pub fn format_bytes_compact(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Returns a friendly base display name for a source `type_id`.
#[must_use]
pub fn default_source_display_name(type_id: &str) -> &'static str {
    for desc in SourceRegistry::descriptors() {
        if desc.type_id == type_id {
            return desc.display_name;
        }
    }
    match type_id {
        "display_capture" => "Display Capture",
        "window_capture" => "Window Capture",
        "game_capture" => "Game Capture",
        "camera_capture" => "Video Capture Device",
        "audio_input_capture" => "Audio Input Capture",
        "audio_output_capture" => "Audio Output Capture",
        "process_audio_capture" => "Application Audio Capture",
        "browser_source" => "Browser",
        _ => "Source",
    }
}

/// Deduplicates `base` against existing [`SourceRecord`] names (`"Color Source"`, `"Color Source 2"`, ...).
#[must_use]
pub fn unique_source_name(base: &str, existing: &[SourceRecord]) -> String {
    if !existing.iter().any(|s| s.name == base) {
        return base.to_owned();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base} {n}");
        if !existing.iter().any(|s| s.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Renders the non-destructive Legacy OBS Studio Importer modal window.
pub fn render_obs_import_dialog(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let state_id = egui::Id::unique("robs_obs_import_scan_state");
    let mut scan = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<ObsImportScanState>(state_id)
            .clone()
    });

    if !scan.initialized {
        scan.initialized = true;
        if ui_state.obs_import_custom_path.trim().is_empty() {
            if let Some(install) = detect_obs_installation() {
                ui_state.obs_import_custom_path = install.config_root.display().to_string();
                scan.installation = Some(install);
                scan.inspect_error = None;
            }
        } else {
            inspect_path_into_state(&ui_state.obs_import_custom_path, &mut scan);
        }
    }

    let lang = active_language(ctx);
    let mut open = ui_state.show_obs_import;
    let mut close_clicked = false;
    let mut run_migration = false;

    egui::Window::new(tr(lang, "Import Legacy OBS Studio Settings"))
        .id(egui::Id::unique("robs_obs_import_window"))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .constrain(true)
        .default_size(Vec2::new(640.0, 520.0))
        .min_size(Vec2::new(480.0, 380.0))
        .show(ctx, |ui| {
            let footer_h = crate::dialogs::dialog_footer_height(ui);
            egui::Panel::bottom("robs_obs_import_footer")
                .exact_size(footer_h)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
                .show(ui, |ui| {
                    ui.separator();
                    ui.horizontal_centered(|ui| {
                        let can_migrate = !ui_state.obs_import_custom_path.trim().is_empty();
                        let migrate_btn = egui::Button::new(
                            RichText::new(tr(
                                lang,
                                "Migrate OBS Settings to ROBS (Non-Destructive)",
                            ))
                            .strong(),
                        )
                        .fill(PRIMARY);
                        if ui.add_enabled(can_migrate, migrate_btn).clicked() {
                            run_migration = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr(lang, "Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_obs_import_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tr(
                                    lang,
                                    "Imports your existing OBS Studio global settings, profiles, and scene collections into ROBS. Your original OBS Studio folder is strictly read-only and will never be modified.",
                                ))
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(8.0);

                            // Folder selector + Auto-Detect + Browse
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (icon_rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(16.0),
                                        egui::Sense::hover(),
                                    );
                                    paint_icon(
                                        ui.painter(),
                                        icon_rect,
                                        Icon::Import,
                                        PRIMARY_LIGHTER,
                                    );
                                    ui.label(
                                        RichText::new(tr(lang, "OBS Studio Configuration Folder"))
                                            .strong(),
                                    );
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let edit_w = (ui.available_width() - 180.0).max(160.0);
                                    let changed = ui
                                        .add(
                                            egui::TextEdit::singleline(
                                                &mut ui_state.obs_import_custom_path,
                                            )
                                            .desired_width(edit_w)
                                            .hint_text(tr(
                                                lang,
                                                "Path to obs-studio config folder...",
                                            )),
                                        )
                                        .changed();
                                    if ui.button(tr(lang, "Browse...")).clicked() {
                                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                            ui_state.obs_import_custom_path =
                                                dir.display().to_string();
                                            inspect_path_into_state(
                                                &ui_state.obs_import_custom_path,
                                                &mut scan,
                                            );
                                        }
                                    }
                                    if ui.button(tr(lang, "Auto-Detect")).clicked() {
                                        if let Some(install) = detect_obs_installation() {
                                            ui_state.obs_import_custom_path =
                                                install.config_root.display().to_string();
                                            scan.installation = Some(install);
                                            scan.inspect_error = None;
                                        } else {
                                            scan.installation = None;
                                            scan.inspect_error = Some(
                                                tr(
                                                    lang,
                                                    "No standard legacy OBS Studio installation was found on this system. Use Browse... to pick a folder manually.",
                                                )
                                                .to_owned(),
                                            );
                                        }
                                    }
                                    if changed {
                                        inspect_path_into_state(
                                            &ui_state.obs_import_custom_path,
                                            &mut scan,
                                        );
                                    }
                                });
                                ui.add_space(4.0);
                                ui.checkbox(
                                    &mut scan.import_secrets,
                                    tr(
                                        lang,
                                        "Also import stream keys & WebSocket credentials (off by default for security)",
                                    ),
                                );
                            });

                            ui.add_space(8.0);

                            // Discovered installation summary
                            if let Some(err) = &scan.inspect_error {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(err).color(YELLOW));
                                });
                            } else if let Some(install) = &scan.installation {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(tr(lang, "Discovered Legacy OBS Content"))
                                            .strong(),
                                    );
                                    ui.add_space(4.0);

                                    ui.horizontal(|ui| {
                                        ui.label(tr(lang, "Config Files:"));
                                        badge(ui, "global.ini", install.has_global_ini);
                                        badge(ui, "user.ini", install.has_user_ini);
                                    });
                                    ui.add_space(4.0);

                                    ui.label(
                                        RichText::new(if lang.is_zh() {
                                            format!("配置文件 ({})：", install.profiles.len())
                                        } else {
                                            format!("Profiles ({}):", install.profiles.len())
                                        })
                                        .strong(),
                                    );
                                    if install.profiles.is_empty() {
                                        ui.label(
                                            RichText::new(format!("  {}", tr(lang, "None found")))
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for p in &install.profiles {
                                            let svc_tag = if p.has_service_json {
                                                " + service.json"
                                            } else {
                                                ""
                                            };
                                            ui.label(format!(
                                                "  - {} ({}{})",
                                                p.display_name, p.dir_name, svc_tag
                                            ));
                                        }
                                    }

                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(if lang.is_zh() {
                                            format!("场景集合 ({})：", install.collections.len())
                                        } else {
                                            format!(
                                                "Scene Collections ({}):",
                                                install.collections.len()
                                            )
                                        })
                                        .strong(),
                                    );
                                    if install.collections.is_empty() {
                                        ui.label(
                                            RichText::new(format!("  {}", tr(lang, "None found")))
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for c in &install.collections {
                                            ui.label(format!(
                                                "  - {} ({}.json - {})",
                                                c.display_name,
                                                c.file_stem,
                                                format_bytes_compact(c.size_bytes)
                                            ));
                                        }
                                    }
                                });
                            } else {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(tr(
                                            lang,
                                            "No legacy OBS Studio installation detected automatically. Click Browse... to choose an obs-studio configuration directory.",
                                        ))
                                        .color(TEXT_MUTED),
                                    );
                                });
                            }

                            // Migration result report / error
                            if let Some(err) = &scan.migrate_error {
                                ui.add_space(8.0);
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(if lang.is_zh() {
                                            format!("迁移错误：{err}")
                                        } else {
                                            format!("Migration Error: {err}")
                                        })
                                        .color(RED),
                                    );
                                });
                            }

                            if let Some(report) = ui_state
                                .last_migration_report
                                .as_ref()
                                .or(runtime.auto_migrated_report.as_ref())
                            {
                                ui.add_space(8.0);
                                render_migration_report(ui, report);
                            }
                        });
                });
        });

    if run_migration {
        let obs_path = PathBuf::from(ui_state.obs_import_custom_path.trim());
        match runtime.run_obs_migration_with_secrets(&obs_path, scan.import_secrets) {
            Ok(report) => {
                let summary = if lang.is_zh() {
                    format!(
                        "已从 OBS Studio 迁移 {} 个配置文件和 {} 个场景集合",
                        report.profiles_migrated.len(),
                        report.collections_migrated.len()
                    )
                } else {
                    format!(
                        "Migrated {} profile(s) and {} scene collection(s) from OBS Studio",
                        report.profiles_migrated.len(),
                        report.collections_migrated.len()
                    )
                };
                ui_state.last_migration_report = Some(report);
                ui_state.set_status(summary);
                scan.migrate_error = None;
            }
            Err(err) => {
                scan.migrate_error = Some(err);
            }
        }
    }

    if !open || close_clicked {
        ui_state.show_obs_import = false;
        scan.initialized = false;
    }

    ctx.data_mut(|d| d.insert_temp(state_id, scan));
}

fn inspect_path_into_state(path_str: &str, scan: &mut ObsImportScanState) {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        scan.installation = None;
        scan.inspect_error = None;
        return;
    }
    match inspect_obs_dir(Path::new(trimmed)) {
        Ok(install) => {
            scan.installation = Some(install);
            scan.inspect_error = None;
        }
        Err(err) => {
            scan.installation = None;
            scan.inspect_error = Some(err.to_string());
        }
    }
}

fn badge(ui: &mut egui::Ui, label: &str, present: bool) {
    let color = if present { GREEN } else { TEXT_MUTED };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
        let p = ui.painter();
        let stroke = egui::Stroke::new(1.6, color);
        if present {
            let a = egui::pos2(rect.left() + 2.0, rect.center().y + 0.5);
            let b = egui::pos2(rect.left() + 4.8, rect.bottom() - 2.5);
            let c = egui::pos2(rect.right() - 1.8, rect.top() + 2.5);
            p.line_segment([a, b], stroke);
            p.line_segment([b, c], stroke);
        } else {
            let m = 2.5;
            p.line_segment(
                [
                    egui::pos2(rect.left() + m, rect.top() + m),
                    egui::pos2(rect.right() - m, rect.bottom() - m),
                ],
                stroke,
            );
            p.line_segment(
                [
                    egui::pos2(rect.right() - m, rect.top() + m),
                    egui::pos2(rect.left() + m, rect.bottom() - m),
                ],
                stroke,
            );
        }
        ui.label(RichText::new(label).small().color(color));
    });
}

fn render_migration_report(ui: &mut egui::Ui, report: &MigrationReport) {
    let lang = active_language(ui.ctx());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(tr(lang, "Migration Complete")).strong().color(GREEN));
        ui.label(
            RichText::new(if lang.is_zh() {
                format!("目标路径：{}", report.robs_root.display())
            } else {
                format!("Destination: {}", report.robs_root.display())
            })
            .small()
            .color(TEXT_MUTED),
        );
        ui.add_space(4.0);

        let global_status = if report.global_migrated {
            tr(lang, "Migrated")
        } else {
            tr(lang, "Skipped / Unchanged")
        };
        ui.label(if lang.is_zh() {
            format!("- 全局配置：{global_status}")
        } else {
            format!("- Global Config: {global_status}")
        });
        let prof_list = if report.profiles_migrated.is_empty() {
            tr(lang, "none").to_owned()
        } else {
            report.profiles_migrated.join(", ")
        };
        ui.label(if lang.is_zh() {
            format!("- 已迁移配置文件：{} ({prof_list})", report.profiles_migrated.len())
        } else {
            format!("- Profiles Migrated: {} ({prof_list})", report.profiles_migrated.len())
        });
        ui.label(if lang.is_zh() {
            format!("- 已迁移场景集合：{}", report.collections_migrated.len())
        } else {
            format!("- Scene Collections Migrated: {}", report.collections_migrated.len())
        });

        for (name, stats) in &report.collections_migrated {
            let line = if lang.is_zh() {
                format!(
                    "    - {name}：{} 个场景、{} 个来源、{} 个编组、{} 个滤镜、{} 个转场",
                    stats.scenes_imported,
                    stats.sources_imported,
                    stats.groups_imported,
                    stats.filters_imported,
                    stats.transitions_imported
                )
            } else {
                format!(
                    "    - {name}: {} scenes, {} sources, {} groups, {} filters, {} transitions",
                    stats.scenes_imported,
                    stats.sources_imported,
                    stats.groups_imported,
                    stats.filters_imported,
                    stats.transitions_imported
                )
            };
            ui.label(RichText::new(line).small());
            if !stats.unmapped_plugin_sources.is_empty() {
                ui.label(
                    RichText::new(if lang.is_zh() {
                        format!(
                            "      已保留的插件来源 ID：{}",
                            stats.unmapped_plugin_sources.join(", ")
                        )
                    } else {
                        format!(
                            "      Preserved plugin source IDs: {}",
                            stats.unmapped_plugin_sources.join(", ")
                        )
                    })
                    .small()
                    .color(YELLOW),
                );
            }
        }

        if !report.warnings.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(if lang.is_zh() {
                    format!("警告 ({})：", report.warnings.len())
                } else {
                    format!("Warnings ({}):", report.warnings.len())
                })
                .strong()
                .color(YELLOW),
            );
            for w in &report.warnings {
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.0, YELLOW);
                    ui.label(RichText::new(w).small().color(YELLOW));
                });
            }
        }
    });
}

/// Renders the Add Source name prompt modal when `ui_state.add_source_modal` is `Some`.
pub fn render_add_source_modal(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let Some(type_id) = ui_state.add_source_modal.clone() else {
        return;
    };
    let lang = active_language(ctx);

    if ui_state.add_source_name_buf.trim().is_empty() {
        let engine = runtime.engine.read();
        let base = tr(lang, default_source_display_name(&type_id));
        ui_state.add_source_name_buf = unique_source_name(base, &engine.collection.sources);
    }

    let type_label = tr(lang, default_source_display_name(&type_id));
    let trimmed = ui_state.add_source_name_buf.trim().to_owned();
    let is_duplicate = {
        let engine = runtime.engine.read();
        engine.collection.sources.iter().any(|s| s.name == trimmed)
    };
    let can_confirm = !trimmed.is_empty() && !is_duplicate;

    let mut open = true;
    let mut confirmed = false;
    let mut cancelled = false;

    let win_title = if lang.is_zh() {
        format!("创建 / 选择来源 - {type_label}")
    } else {
        format!("Create / Select Source - {type_label}")
    };

    egui::Window::new(win_title)
        .id(egui::Id::unique("robs_add_source_modal"))
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .constrain(true)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(380.0, 150.0))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (icon_rect, _) =
                    ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                paint_icon(
                    ui.painter(),
                    icon_rect,
                    icon_for_source_type(&type_id),
                    PRIMARY_LIGHTER,
                );
                ui.label(tr(lang, "Create new:"));
            });
            let resp = ui.add(
                egui::TextEdit::singleline(&mut ui_state.add_source_name_buf)
                    .desired_width(f32::INFINITY)
                    .hint_text(tr(lang, "Enter source name...")),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && can_confirm {
                confirmed = true;
            }

            if trimmed.is_empty() {
                ui.label(
                    RichText::new(tr(lang, "Source name cannot be empty."))
                        .small()
                        .color(RED),
                );
            } else if is_duplicate {
                ui.label(
                    RichText::new(tr(lang, "A source with this name already exists."))
                        .small()
                        .color(RED),
                );
            } else {
                ui.add_space(16.0);
            }

            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr(lang, "Cancel")).clicked() {
                    cancelled = true;
                }
                let ok_btn =
                    egui::Button::new(RichText::new(tr(lang, "OK")).strong()).fill(PRIMARY);
                if ui.add_enabled(can_confirm, ok_btn).clicked() {
                    confirmed = true;
                }
            });
        });

    if confirmed {
        if let Some(src_id) = runtime.create_and_add_source(&type_id, &trimmed) {
            ui_state.properties_source = Some(src_id);
            ui_state.set_status(if lang.is_zh() {
                format!("已添加来源“{trimmed}”")
            } else {
                format!("Added source '{trimmed}'")
            });
        }
        ui_state.add_source_modal = None;
        ui_state.add_source_name_buf.clear();
    } else if !open || cancelled {
        ui_state.add_source_modal = None;
        ui_state.add_source_name_buf.clear();
    }
}

/// Renders the About ROBS modal dialog when `ui_state.show_about` is `true`.
pub fn render_about_dialog(ctx: &egui::Context, ui_state: &mut UiState) {
    let lang = active_language(ctx);
    let mut open = ui_state.show_about;
    let mut close_clicked = false;

    egui::Window::new(tr(lang, "About ROBS"))
        .id(egui::Id::unique("robs_about_window"))
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .constrain(true)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(440.0, 290.0))
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.heading(RichText::new("ROBS - Rust Open Broadcaster Studio").strong());
                ui.label(
                    RichText::new(if lang.is_zh() {
                        format!("版本 {}", env!("CARGO_PKG_VERSION"))
                    } else {
                        format!("Version {}", env!("CARGO_PKG_VERSION"))
                    })
                    .color(PRIMARY_LIGHTER),
                );
                ui.add_space(8.0);
            });

            ui.separator();
            ui.add_space(6.0);

            ui.label(tr(
                lang,
                "Clean-room, memory-safe rewrite of OBS Studio written entirely in Rust with zero libobs C linkage.",
            ));
            ui.add_space(6.0);
            ui.label(
                RichText::new(if lang.is_zh() {
                    "- 基于 wgpu + WGSL 的 GPU 优先合成器、混合模式、滤镜与转场\n\
                     - 6 音轨平面 f32 音频混音器，内置 9 种 DSP 滤镜与真峰值电平表\n\
                     - 混合分段 MP4/MOV、FLV、回放缓存与纯 Rust RTMP 推流\n\
                     - 内置 OBS WebSocket v5 远程控制服务器\n\
                     - 无损 1:1 旧版 OBS Studio 配置迁移工具"
                } else {
                    "- GPU-first wgpu + WGSL compositor, blend modes, filters & transitions\n\
                     - 6-track planar f32 audio mixer with 9 DSP filters & true-peak metering\n\
                     - Hybrid Fragmented MP4/MOV, FLV, Replay Buffer & pure-Rust RTMP\n\
                     - Embedded OBS WebSocket v5 remote-control server\n\
                     - Non-destructive 1:1 legacy OBS Studio configuration migrator"
                })
                .small()
                .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr(lang, "License: GPL-2.0-or-later")).small());
                ui.separator();
                ui.hyperlink_to(
                    tr(lang, "GitHub Repository"),
                    "https://github.com/robs-foundation/robs",
                );
            });

            ui.add_space(10.0);
            ui.separator();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr(lang, "Close")).clicked() {
                    close_clicked = true;
                }
            });
        });

    if !open || close_clicked {
        ui_state.show_about = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robs_core::{SourceCaps, SourceKind};

    #[test]
    fn format_bytes_compact_scales_units() {
        assert_eq!(format_bytes_compact(512), "512 B");
        assert_eq!(format_bytes_compact(2048), "2.0 KB");
        assert_eq!(format_bytes_compact(2 * 1_048_576), "2.0 MB");
    }

    #[test]
    fn default_display_names_cover_builtin_and_capture_types() {
        assert_eq!(default_source_display_name("color_source"), "Color Source");
        assert_eq!(default_source_display_name("display_capture"), "Display Capture");
        assert_eq!(
            default_source_display_name("audio_input_capture"),
            "Audio Input Capture"
        );
        assert_eq!(default_source_display_name("unknown_xyz"), "Source");
    }

    #[test]
    fn unique_source_name_avoids_collisions() {
        let mut sources = Vec::new();
        let a = unique_source_name("Color Source", &sources);
        assert_eq!(a, "Color Source");
        sources.push(SourceRecord::new(
            "color_source",
            a,
            SourceKind::Input,
            SourceCaps::VIDEO,
        ));

        let b = unique_source_name("Color Source", &sources);
        assert_eq!(b, "Color Source 2");
        sources.push(SourceRecord::new(
            "color_source",
            b,
            SourceKind::Input,
            SourceCaps::VIDEO,
        ));

        let c = unique_source_name("Color Source", &sources);
        assert_eq!(c, "Color Source 3");
    }
}
