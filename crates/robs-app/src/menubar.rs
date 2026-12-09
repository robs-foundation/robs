//! Top-level 8-menu OBS Studio 32.0.2 menu bar, clipboard helpers, and global keyboard shortcut dispatcher.
//!
//! Provides the complete OBS-compatible menu hierarchy (`File`, `Edit`, `View`, `Docks`,
//! `Profile`, `Scene Collection`, `Tools`, `Help`), shared clipboard operations for scene items,
//! transforms, and filters, OS folder-reveal utilities, and non-intrusive global keyboard
//! shortcuts that automatically yield when any text field has keyboard focus.

use std::path::Path;
use std::process::Command;

use glam::Vec2;
use robs_core::{
    FilterId, FilterRecord, OrderMove, ProfileConfig, SceneCollection, SceneId, SceneItem,
    SceneItemId, SourceCaps, SourceId, StudioEngine, load_json, load_toml, save_json_atomic,
    save_toml_atomic,
};
use robs_sources::SourceRegistry;

use crate::docks::default_dock_state;
use crate::i18n::{UiLanguage, active_language, tr};
use crate::icons::{Icon, paint_icon};
use crate::preview::{MAX_ZOOM_LEVEL, MIN_ZOOM_LEVEL};
use crate::runtime::StudioRuntime;
use crate::state::{DockKind, PreviewScaleMode, SettingsTab, UiState};
use crate::theme::{PRIMARY, PRIMARY_LIGHTER, TEXT};

/// Discrete zoom exponent step applied by `Edit -> Preview Scaling -> Zoom In / Out`.
const MENU_ZOOM_STEP: i32 = 4;

/// `egui::Context` temp-data key for the inline Profile / Scene Collection name prompt modal.
pub(crate) const NAME_PROMPT_DATA_KEY: &str = "robs_profile_collection_name_prompt";

/// Target operation for the inline Profile / Scene Collection name prompt modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePromptKind {
    /// Create a brand-new Profile with default settings.
    NewProfile,
    /// Duplicate the active Profile under a new name.
    DuplicateProfile,
    /// Rename the active Profile.
    RenameProfile,
    /// Create a brand-new Scene Collection with a default empty scene.
    NewCollection,
    /// Duplicate the active Scene Collection under a new name.
    DuplicateCollection,
    /// Rename the active Scene Collection.
    RenameCollection,
}

impl NamePromptKind {
    /// Window title displayed by the inline name prompt modal.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::NewProfile => "Add Profile",
            Self::DuplicateProfile => "Duplicate Profile",
            Self::RenameProfile => "Rename Profile",
            Self::NewCollection => "New Scene Collection",
            Self::DuplicateCollection => "Duplicate Scene Collection",
            Self::RenameCollection => "Rename Scene Collection",
        }
    }

    /// Descriptive prompt caption displayed above the text input.
    #[must_use]
    pub const fn prompt_label(self) -> &'static str {
        match self {
            Self::NewProfile | Self::DuplicateProfile => "Profile Name:",
            Self::RenameProfile => "New Profile Name:",
            Self::NewCollection | Self::DuplicateCollection => "Scene Collection Name:",
            Self::RenameCollection => "New Scene Collection Name:",
        }
    }
}

/// Transient state for the inline Profile / Scene Collection name prompt modal.
#[derive(Clone, Debug)]
pub struct NamePromptState {
    /// Operation to perform upon confirmation.
    pub kind: NamePromptKind,
    /// Editable name draft string.
    pub draft_name: String,
    /// Validation or runtime error message displayed inside the modal, if any.
    pub error: Option<String>,
    /// Whether the input field should request keyboard focus on its first frame.
    pub needs_focus: bool,
}

/// Opens the inline Profile / Scene Collection name prompt modal in `ctx`.
pub fn open_name_prompt(ctx: &egui::Context, kind: NamePromptKind, initial_name: impl Into<String>) {
    let state = NamePromptState {
        kind,
        draft_name: initial_name.into(),
        error: None,
        needs_focus: true,
    };
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique(NAME_PROMPT_DATA_KEY), Some(state));
    });
}

/// Normalizes a filesystem path for Windows Explorer (`/` -> `\`, collapsing accidental
/// INI-escaped double backslashes while preserving UNC `\\server\share` prefixes, and
/// stripping `\\?\` verbatim prefixes returned by `std::fs::canonicalize`).
#[cfg(target_os = "windows")]
fn normalize_windows_explorer_path(path: &Path) -> std::path::PathBuf {
    let raw = path.to_string_lossy();
    let is_unc = raw.starts_with(r"\\") && !raw.starts_with(r"\\?\");
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut normalized = String::with_capacity(stripped.len());
    let mut prev_sep = false;
    for ch in stripped.chars() {
        let is_sep = ch == '/' || ch == '\\';
        if is_sep {
            if !prev_sep {
                normalized.push('\\');
            }
            prev_sep = true;
        } else {
            normalized.push(ch);
            prev_sep = false;
        }
    }
    if is_unc {
        normalized.insert(0, '\\');
    }
    // Strip trailing backslash unless it is a drive root like `D:\`.
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    std::path::PathBuf::from(normalized)
}

/// Opens `path` in the host operating system's native file manager without spawning a console window.
///
/// Creates the directory first if it does not yet exist.
///
/// # Errors
///
/// Returns a human-readable error message if the OS file manager could not be launched.
pub fn open_folder_in_os(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let target = {
        let cleaned = normalize_windows_explorer_path(path);
        if !cleaned.exists() {
            let _ = std::fs::create_dir_all(&cleaned);
        }
        cleaned
            .canonicalize()
            .map(|p| normalize_windows_explorer_path(&p))
            .unwrap_or(cleaned)
    };
    #[cfg(not(target_os = "windows"))]
    let target = {
        if !path.exists() {
            let _ = std::fs::create_dir_all(path);
        }
        path.to_path_buf()
    };

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("explorer.exe")
            .arg(&target)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|err| format!("Failed to open folder {}: {err}", target.display()))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&target)
            .spawn()
            .map_err(|err| format!("Failed to open folder {}: {err}", target.display()))?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(&target)
            .spawn()
            .map_err(|err| format!("Failed to open folder {}: {err}", target.display()))?;
        Ok(())
    }
}

/// Discrete 2D transform operation triggered from `Edit -> Transform` or global hotkeys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformAction {
    /// Reset position, rotation, scale, alignment, bounds, and crop to defaults (`Ctrl+R`).
    Reset,
    /// Rotate 90 degrees clockwise.
    RotateCw90,
    /// Rotate 90 degrees counter-clockwise.
    RotateCcw90,
    /// Rotate 180 degrees.
    Rotate180,
    /// Mirror horizontally by negating `scale.x`.
    FlipHorizontal,
    /// Mirror vertically by negating `scale.y`.
    FlipVertical,
    /// Aspect-preserving fit inside the base canvas (`Ctrl+F`).
    FitToScreen,
    /// Non-uniform stretch to cover the entire base canvas (`Ctrl+S`).
    StretchToScreen,
    /// Center item AABB on both canvas axes (`Ctrl+D`).
    CenterToScreen,
    /// Center item AABB horizontally on the canvas.
    CenterHorizontally,
    /// Center item AABB vertically on the canvas.
    CenterVertically,
}

impl TransformAction {
    /// Human-readable ASCII status description for this transform action.
    #[must_use]
    pub const fn status_label(self) -> &'static str {
        match self {
            Self::Reset => "Transform reset",
            Self::RotateCw90 => "Rotated 90 deg CW",
            Self::RotateCcw90 => "Rotated 90 deg CCW",
            Self::Rotate180 => "Rotated 180 deg",
            Self::FlipHorizontal => "Flipped horizontally",
            Self::FlipVertical => "Flipped vertically",
            Self::FitToScreen => "Fit to screen",
            Self::StretchToScreen => "Stretched to screen",
            Self::CenterToScreen => "Centered to screen",
            Self::CenterHorizontally => "Centered horizontally",
            Self::CenterVertically => "Centered vertically",
        }
    }
}

/// Renders the full 8-menu OBS Studio 32.0.2 top menu bar.
///
/// Menus rendered left-to-right:
/// 1. **File**
/// 2. **Edit**
/// 3. **View**
/// 4. **Docks**
/// 5. **Profile**
/// 6. **Scene Collection**
/// 7. **Tools**
/// 8. **Help**
pub fn render_menu_bar(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    egui::MenuBar::new().ui(ui, |ui| {
        render_file_menu(ctx, ui, runtime, ui_state);
        render_edit_menu(ui, runtime, ui_state);
        render_view_menu(ctx, ui, runtime, ui_state);
        render_docks_menu(ui, runtime, ui_state);
        render_profile_menu(ctx, ui, runtime, ui_state);
        render_scene_collection_menu(ctx, ui, runtime, ui_state);
        render_tools_menu(ui, runtime, ui_state);
        render_help_menu(ctx, ui, runtime, ui_state);

        // Non-intrusive right-aligned update pill whenever a newer release or hotfix is available.
        if let Some(tag) = ui_state
            .updater
            .available_release()
            .map(|rel| rel.tag_name.clone())
        {
            let lang = active_language(ctx);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let pill_text = if lang.is_zh() {
                    format!("有可用更新 ({tag})")
                } else {
                    format!("Update available ({tag})")
                };
                let pill_resp = egui::Frame::new()
                    .fill(PRIMARY)
                    .stroke(egui::Stroke::new(1.0, PRIMARY_LIGHTER))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (icon_rect, _) = ui.allocate_exact_size(
                                egui::vec2(12.0, 12.0),
                                egui::Sense::hover(),
                            );
                            paint_icon(ui.painter(), icon_rect, Icon::Import, TEXT);
                            ui.label(
                                egui::RichText::new(pill_text)
                                    .size(11.5)
                                    .strong()
                                    .color(TEXT),
                            );
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tr(
                        lang,
                        "Click to review and install the latest ROBS Studio update",
                    ));

                if pill_resp.clicked() {
                    ui_state.show_updater = true;
                }
            });
        }
    });
}

/// Snapshot of global shortcut triggers captured in a single `ctx.input` pass.
#[derive(Default)]
struct GlobalShortcuts {
    toggle_fullscreen: bool,
    redo: bool,
    undo: bool,
    copy_items: bool,
    paste_reference: bool,
    copy_transform: bool,
    paste_transform: bool,
    fit: bool,
    stretch: bool,
    center: bool,
    reset: bool,
    edit_transform: bool,
    order_move: Option<OrderMove>,
    delete_selected: bool,
}

/// Handles global Studio keyboard shortcuts when no text input owns keyboard focus.
///
/// Supported shortcuts:
/// - `Ctrl+Z` - Undo
/// - `Ctrl+Shift+Z` / `Ctrl+Y` - Redo
/// - `Ctrl+C` - Copy selected scene item(s)
/// - `Ctrl+V` - Paste (Reference)
/// - `Ctrl+Shift+C` - Copy Transform
/// - `Ctrl+Shift+V` - Paste Transform
/// - `Ctrl+F` - Fit selected source(s) to screen
/// - `Ctrl+S` - Stretch selected source(s) to screen
/// - `Ctrl+D` - Center selected source(s) to screen
/// - `Ctrl+R` - Reset selected source(s) transform
/// - `Ctrl+E` - Open Edit Transform dialog
/// - `Ctrl+Up` / `Ctrl+Down` / `Ctrl+Home` / `Ctrl+End` - Layer order controls
/// - `Delete` - Remove selected scene item(s)
/// - `F11` - Toggle Fullscreen Interface
pub fn handle_global_shortcuts(
    ctx: &egui::Context,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    if ctx.egui_wants_keyboard_input() {
        return;
    }

    let keys = ctx.input(|i| {
        let cmd = i.modifiers.command;
        let shift = i.modifiers.shift;
        let alt = i.modifiers.alt;

        let order_move = if cmd && !shift && !alt {
            if i.key_pressed(egui::Key::ArrowUp) {
                Some(OrderMove::Up)
            } else if i.key_pressed(egui::Key::ArrowDown) {
                Some(OrderMove::Down)
            } else if i.key_pressed(egui::Key::Home) {
                Some(OrderMove::Top)
            } else if i.key_pressed(egui::Key::End) {
                Some(OrderMove::Bottom)
            } else {
                None
            }
        } else {
            None
        };

        GlobalShortcuts {
            toggle_fullscreen: !cmd && !alt && i.key_pressed(egui::Key::F11),
            redo: cmd
                && !alt
                && ((shift && i.key_pressed(egui::Key::Z))
                    || (!shift && i.key_pressed(egui::Key::Y))),
            undo: cmd && !shift && !alt && i.key_pressed(egui::Key::Z),
            copy_items: cmd && !shift && !alt && i.key_pressed(egui::Key::C),
            paste_reference: cmd && !shift && !alt && i.key_pressed(egui::Key::V),
            copy_transform: cmd && shift && !alt && i.key_pressed(egui::Key::C),
            paste_transform: cmd && shift && !alt && i.key_pressed(egui::Key::V),
            fit: cmd && !shift && !alt && i.key_pressed(egui::Key::F),
            stretch: cmd && !shift && !alt && i.key_pressed(egui::Key::S),
            center: cmd && !shift && !alt && i.key_pressed(egui::Key::D),
            reset: cmd && !shift && !alt && i.key_pressed(egui::Key::R),
            edit_transform: cmd && !shift && !alt && i.key_pressed(egui::Key::E),
            order_move,
            delete_selected: !cmd && !shift && !alt && i.key_pressed(egui::Key::Delete),
        }
    });

    if keys.toggle_fullscreen {
        toggle_fullscreen_interface(ctx, ui_state);
    }

    if keys.redo {
        execute_redo(runtime, ui_state);
    } else if keys.undo {
        execute_undo(runtime, ui_state);
    }

    if keys.copy_transform {
        copy_selected_transform(runtime, ui_state);
    } else if keys.paste_transform {
        paste_transform_to_selected(runtime, ui_state);
    } else if keys.copy_items {
        copy_selected_items(runtime, ui_state);
    } else if keys.paste_reference {
        paste_items_reference(runtime, ui_state);
    }

    if keys.fit {
        execute_transform(runtime, ui_state, TransformAction::FitToScreen);
    } else if keys.stretch {
        execute_transform(runtime, ui_state, TransformAction::StretchToScreen);
    } else if keys.center {
        execute_transform(runtime, ui_state, TransformAction::CenterToScreen);
    } else if keys.reset {
        execute_transform(runtime, ui_state, TransformAction::Reset);
    } else if keys.edit_transform && has_selected_scene_items(runtime) {
        ui_state.show_transform_dialog = true;
    }

    if let Some(movement) = keys.order_move {
        execute_order_move(runtime, ui_state, movement);
    }

    if keys.delete_selected && has_selected_scene_items(runtime) {
        remove_selected_items(runtime, ui_state);
    }
}

/// Renders the **File** menu.
fn render_file_menu(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ctx);
    ui.menu_button(tr(lang, "File"), |ui| {
        if ui.button(tr(lang, "Show Recordings")).clicked() {
            let dir = runtime.recordings_dir();
            match open_folder_in_os(&dir) {
                Ok(()) => ui_state.set_status(if lang.is_zh() {
                    format!("已打开录像文件夹：{}", dir.display())
                } else {
                    format!("Opened recordings folder: {}", dir.display())
                }),
                Err(err) => ui_state.set_status(err),
            }
            ui.close();
        }
        if ui.button(tr(lang, "Remux Recordings...")).clicked() {
            ui_state.show_remux = true;
            ui.close();
        }
        if ui
            .button(tr(lang, "Compress Clip to Target Size..."))
            .clicked()
        {
            ui_state.show_clip_compressor = true;
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Settings...")).clicked() {
            ui_state.show_settings = true;
            ui.close();
        }
        if ui.button(tr(lang, "Show Settings Folder")).clicked() {
            let dir = runtime.config_dir.clone();
            match open_folder_in_os(&dir) {
                Ok(()) => ui_state.set_status(if lang.is_zh() {
                    format!("已打开配置文件夹：{}", dir.display())
                } else {
                    format!("Opened settings folder: {}", dir.display())
                }),
                Err(err) => ui_state.set_status(err),
            }
            ui.close();
        }
        if ui.button(tr(lang, "Show Profile Folder")).clicked() {
            let dir = runtime.active_profile_dir();
            match open_folder_in_os(&dir) {
                Ok(()) => ui_state.set_status(if lang.is_zh() {
                    format!("已打开配置文件文件夹：{}", dir.display())
                } else {
                    format!("Opened profile folder: {}", dir.display())
                }),
                Err(err) => ui_state.set_status(err),
            }
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Import Legacy OBS Settings...")).clicked() {
            ui_state.show_obs_import = true;
            ui.close();
        }
        if ui.button(tr(lang, "Save Scene Collection")).clicked() {
            save_with_status(runtime, ui_state, tr(lang, "Scene collection saved"));
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Exit")).clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ui.close();
        }
    });
}

/// Renders the **Edit** menu.
fn render_edit_menu(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (
        can_undo,
        undo_label,
        can_redo,
        redo_label,
        has_selection,
        mut preview_locked,
        base_w,
        base_h,
        out_w,
        out_h,
    ) = {
        let engine = runtime.engine.read();
        let has_sel = active_scene_has_selection(&engine);
        let v = &engine.profile.video;
        (
            engine.undo_stack.can_undo(),
            engine.undo_stack.undo_label().map(str::to_owned),
            engine.undo_stack.can_redo(),
            engine.undo_stack.redo_label().map(str::to_owned),
            has_sel,
            engine.global.ui.preview_locked,
            v.base_width.max(1),
            v.base_height.max(1),
            v.output_width.max(1),
            v.output_height.max(1),
        )
    };

    let has_copied_items = !ui_state.copied_items.is_empty();
    let has_copied_transform = ui_state.copied_transform.is_some();
    let has_copied_filters = !ui_state.copied_filters.is_empty();

    let lang = active_language(ui.ctx());
    ui.menu_button(tr(lang, "Edit"), |ui| {
        let undo_text = match &undo_label {
            Some(label) => {
                let localized = tr(lang, label);
                if lang.is_zh() {
                    format!("撤销 {localized}")
                } else {
                    format!("Undo {label}")
                }
            }
            None => tr(lang, "Undo").to_owned(),
        };
        if ui
            .add_enabled(can_undo, egui::Button::new(undo_text).shortcut_text("Ctrl+Z"))
            .clicked()
        {
            execute_undo(runtime, ui_state);
            ui.close();
        }

        let redo_text = match &redo_label {
            Some(label) => {
                let localized = tr(lang, label);
                if lang.is_zh() {
                    format!("重做 {localized}")
                } else {
                    format!("Redo {label}")
                }
            }
            None => tr(lang, "Redo").to_owned(),
        };
        if ui
            .add_enabled(
                can_redo,
                egui::Button::new(redo_text).shortcut_text("Ctrl+Shift+Z"),
            )
            .clicked()
        {
            execute_redo(runtime, ui_state);
            ui.close();
        }

        ui.separator();

        if ui
            .add_enabled(
                has_selection,
                egui::Button::new(tr(lang, "Copy")).shortcut_text("Ctrl+C"),
            )
            .clicked()
        {
            copy_selected_items(runtime, ui_state);
            ui.close();
        }
        if ui
            .add_enabled(
                has_copied_items,
                egui::Button::new(tr(lang, "Paste (Reference)")).shortcut_text("Ctrl+V"),
            )
            .clicked()
        {
            paste_items_reference(runtime, ui_state);
            ui.close();
        }
        if ui
            .add_enabled(
                has_copied_items,
                egui::Button::new(tr(lang, "Paste (Duplicate)")),
            )
            .clicked()
        {
            paste_items_duplicate(runtime, ui_state);
            ui.close();
        }
        if ui
            .add_enabled(has_selection, egui::Button::new(tr(lang, "Copy Filters")))
            .clicked()
        {
            if let Some(src_id) = first_selected_source_id(&runtime.engine.read()) {
                copy_source_filters(runtime, ui_state, src_id);
            }
            ui.close();
        }
        if ui
            .add_enabled(
                has_selection && has_copied_filters,
                egui::Button::new(tr(lang, "Paste Filters")),
            )
            .clicked()
        {
            let target_ids = selected_unique_source_ids(&runtime.engine.read());
            for src_id in target_ids {
                paste_source_filters(runtime, ui_state, src_id);
            }
            ui.close();
        }

        ui.separator();

        // Transform submenu
        ui.menu_button(tr(lang, "Transform"), |ui| {
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Edit Transform...")).shortcut_text("Ctrl+E"),
                )
                .clicked()
            {
                ui_state.show_transform_dialog = true;
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Copy Transform")).shortcut_text("Ctrl+Shift+C"),
                )
                .clicked()
            {
                copy_selected_transform(runtime, ui_state);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection && has_copied_transform,
                    egui::Button::new(tr(lang, "Paste Transform")).shortcut_text("Ctrl+Shift+V"),
                )
                .clicked()
            {
                paste_transform_to_selected(runtime, ui_state);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Reset Transform")).shortcut_text("Ctrl+R"),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::Reset);
                ui.close();
            }

            ui.separator();

            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Rotate 90 degrees CW")),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::RotateCw90);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Rotate 90 degrees CCW")),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::RotateCcw90);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Rotate 180 degrees")),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::Rotate180);
                ui.close();
            }

            ui.separator();

            if ui
                .add_enabled(has_selection, egui::Button::new(tr(lang, "Flip Horizontal")))
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::FlipHorizontal);
                ui.close();
            }
            if ui
                .add_enabled(has_selection, egui::Button::new(tr(lang, "Flip Vertical")))
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::FlipVertical);
                ui.close();
            }

            ui.separator();

            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Fit to screen")).shortcut_text("Ctrl+F"),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::FitToScreen);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Stretch to screen")).shortcut_text("Ctrl+S"),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::StretchToScreen);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Center to screen")).shortcut_text("Ctrl+D"),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::CenterToScreen);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Center Horizontally")),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::CenterHorizontally);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Center Vertically")),
                )
                .clicked()
            {
                execute_transform(runtime, ui_state, TransformAction::CenterVertically);
                ui.close();
            }
        });

        // Order submenu
        ui.menu_button(tr(lang, "Order"), |ui| {
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Move Up")).shortcut_text("Ctrl+Up"),
                )
                .clicked()
            {
                execute_order_move(runtime, ui_state, OrderMove::Up);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Move Down")).shortcut_text("Ctrl+Down"),
                )
                .clicked()
            {
                execute_order_move(runtime, ui_state, OrderMove::Down);
                ui.close();
            }

            ui.separator();

            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Move to Top")).shortcut_text("Ctrl+Home"),
                )
                .clicked()
            {
                execute_order_move(runtime, ui_state, OrderMove::Top);
                ui.close();
            }
            if ui
                .add_enabled(
                    has_selection,
                    egui::Button::new(tr(lang, "Move to Bottom")).shortcut_text("Ctrl+End"),
                )
                .clicked()
            {
                execute_order_move(runtime, ui_state, OrderMove::Bottom);
                ui.close();
            }
        });

        ui.separator();

        // Preview Scaling submenu
        ui.menu_button(tr(lang, "Preview Scaling"), |ui| {
            if ui
                .radio_value(
                    &mut ui_state.preview.scale_mode,
                    PreviewScaleMode::ScaleToWindow,
                    tr(lang, "Scale to Window"),
                )
                .clicked()
            {
                ui_state.preview.zoom_level = 0;
                ui_state.preview.pan_offset = egui::Vec2::ZERO;
                ui.close();
            }
            let canvas_label = if lang.is_zh() {
                format!("画布 ({base_w}x{base_h})")
            } else {
                format!("Canvas ({base_w}x{base_h})")
            };
            if ui
                .radio_value(
                    &mut ui_state.preview.scale_mode,
                    PreviewScaleMode::Canvas,
                    canvas_label,
                )
                .clicked()
            {
                ui.close();
            }
            let output_label = if lang.is_zh() {
                format!("输出 ({out_w}x{out_h})")
            } else {
                format!("Output ({out_w}x{out_h})")
            };
            if ui
                .radio_value(
                    &mut ui_state.preview.scale_mode,
                    PreviewScaleMode::Output,
                    output_label,
                )
                .clicked()
            {
                ui.close();
            }

            ui.separator();

            if ui.button(tr(lang, "Zoom In")).clicked() {
                ui_state.preview.zoom_level = (ui_state.preview.zoom_level + MENU_ZOOM_STEP)
                    .clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL);
                ui.close();
            }
            if ui.button(tr(lang, "Zoom Out")).clicked() {
                ui_state.preview.zoom_level = (ui_state.preview.zoom_level - MENU_ZOOM_STEP)
                    .clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL);
                ui.close();
            }
            if ui.button(tr(lang, "Reset Zoom")).clicked() {
                ui_state.preview.zoom_level = 0;
                ui_state.preview.pan_offset = egui::Vec2::ZERO;
                ui.close();
            }
        });

        if ui
            .checkbox(&mut preview_locked, tr(lang, "Lock Preview"))
            .changed()
        {
            runtime.engine.write().global.ui.preview_locked = preview_locked;
            ui_state.set_status(tr(
                lang,
                if preview_locked {
                    "Preview locked"
                } else {
                    "Preview unlocked"
                },
            ));
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Advanced Audio Properties")).clicked() {
            ui_state.show_adv_audio = true;
            ui.close();
        }
    });
}

/// Renders the **View** menu.
fn render_view_menu(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let (
        mut always_on_top,
        mut scenes_grid_mode,
        mut show_context_bar,
        mut show_dock_toolbars,
        mut show_source_icons,
        mut show_status_bar,
        mut show_safe_areas,
        mut show_spacing_helpers,
        mut show_grid,
        mut snap_grid,
    ) = {
        let eng = runtime.engine.read();
        let ui_cfg = &eng.global.ui;
        (
            eng.global.always_on_top,
            ui_cfg.scenes_grid_mode,
            ui_cfg.show_context_bar,
            ui_cfg.show_dock_toolbars,
            ui_cfg.show_source_icons,
            ui_cfg.show_status_bar,
            ui_cfg.show_safe_areas,
            ui_cfg.show_spacing_helpers,
            ui_cfg.snap.show_grid,
            ui_cfg.snap.snap_grid,
        )
    };

    let lang = active_language(ctx);
    ui.menu_button(tr(lang, "View"), |ui| {
        if ui.button(tr(lang, "Reset UI")).clicked() {
            ui_state.dock_state = default_dock_state();
            ui_state.preview.scale_mode = PreviewScaleMode::ScaleToWindow;
            ui_state.preview.zoom_level = 0;
            ui_state.preview.pan_offset = egui::Vec2::ZERO;
            {
                let mut engine = runtime.engine.write();
                engine.global.ui.docks_locked = false;
                engine.global.ui.preview_locked = false;
                engine.global.ui.show_context_bar = true;
                engine.global.ui.show_dock_toolbars = true;
                engine.global.ui.show_source_icons = true;
                engine.global.ui.show_status_bar = true;
                engine.global.ui.scenes_grid_mode = false;
                engine.global.ui.side_docks = false;
            }
            ui_state.set_status(tr(lang, "UI layout reset to defaults"));
            ui.close();
        }

        let mut fullscreen = ui_state.fullscreen;
        if ui
            .checkbox(&mut fullscreen, tr(lang, "Fullscreen Interface (F11)"))
            .changed()
        {
            toggle_fullscreen_interface(ctx, ui_state);
            ui.close();
        }

        if ui
            .checkbox(&mut always_on_top, tr(lang, "Always On Top"))
            .changed()
        {
            runtime.engine.write().global.always_on_top = always_on_top;
            let level = if always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
            ui_state.set_status(tr(
                lang,
                if always_on_top {
                    "Window pinned Always On Top"
                } else {
                    "Window Always On Top disabled"
                },
            ));
            ui.close();
        }

        ui.separator();

        // Docks submenu shortcut inside View
        ui.menu_button(tr(lang, "Docks"), |ui| {
            render_docks_menu_entries(ui, runtime, ui_state);
        });

        // Toolbars submenu
        ui.menu_button(tr(lang, "Toolbars"), |ui| {
            if ui
                .checkbox(&mut show_context_bar, tr(lang, "Source Toolbar"))
                .changed()
            {
                runtime.engine.write().global.ui.show_context_bar = show_context_bar;
                ui.close();
            }
            if ui
                .checkbox(&mut show_dock_toolbars, tr(lang, "Dock Toolbars"))
                .changed()
            {
                runtime.engine.write().global.ui.show_dock_toolbars = show_dock_toolbars;
                ui.close();
            }
            if ui
                .checkbox(&mut show_status_bar, tr(lang, "Status Bar"))
                .changed()
            {
                runtime.engine.write().global.ui.show_status_bar = show_status_bar;
                ui.close();
            }
        });

        if ui
            .checkbox(&mut show_source_icons, tr(lang, "Source Icons"))
            .changed()
        {
            runtime.engine.write().global.ui.show_source_icons = show_source_icons;
            ui.close();
        }

        ui.menu_button(tr(lang, "Scene List Mode"), |ui| {
            if ui
                .radio_value(&mut scenes_grid_mode, false, tr(lang, "List"))
                .clicked()
            {
                runtime.engine.write().global.ui.scenes_grid_mode = false;
                ui.close();
            }
            if ui
                .radio_value(&mut scenes_grid_mode, true, tr(lang, "Grid"))
                .clicked()
            {
                runtime.engine.write().global.ui.scenes_grid_mode = true;
                ui.close();
            }
        });

        if ui
            .checkbox(&mut show_safe_areas, tr(lang, "Safe Areas"))
            .changed()
        {
            runtime.engine.write().global.ui.show_safe_areas = show_safe_areas;
            ui.close();
        }
        if ui
            .checkbox(&mut show_spacing_helpers, tr(lang, "Spacing Helpers"))
            .changed()
        {
            runtime.engine.write().global.ui.show_spacing_helpers = show_spacing_helpers;
            ui.close();
        }
        if ui.checkbox(&mut show_grid, "Alignment Grid").changed() {
            let mut eng = runtime.engine.write();
            eng.global.ui.snap.show_grid = show_grid;
            if show_grid {
                eng.global.ui.snap.snap_grid = true;
            }
            ui.close();
        }
        if ui.checkbox(&mut snap_grid, "Snap to Grid").changed() {
            runtime.engine.write().global.ui.snap.snap_grid = snap_grid;
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Open Multiview (Window)")).clicked() {
            ui_state.show_multiview = true;
            ui.close();
        }

        if ui.button(tr(lang, "Stats")).clicked() {
            ensure_dock_visible(&mut ui_state.dock_state, DockKind::Stats);
            ui.close();
        }
    });
}

/// Renders the shared Docks menu items for both the top-level **Docks** menu and `View -> Docks`.
fn render_docks_menu_entries(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ui.ctx());
    let (mut docks_locked, mut side_docks) = {
        let ui_cfg = &runtime.engine.read().global.ui;
        (ui_cfg.docks_locked, ui_cfg.side_docks)
    };

    if ui.button(tr(lang, "Reset Docks")).clicked() {
        ui_state.dock_state = default_dock_state();
        runtime.engine.write().global.ui.dock_layout.placements.clear();
        ui_state.set_status(tr(lang, "Dock layout reset to defaults"));
        ui.close();
    }
    if ui
        .checkbox(&mut docks_locked, tr(lang, "Lock Docks"))
        .changed()
    {
        runtime.engine.write().global.ui.docks_locked = docks_locked;
        ui_state.set_status(tr(
            lang,
            if docks_locked {
                "Docks locked"
            } else {
                "Docks unlocked"
            },
        ));
        ui.close();
    }
    if ui
        .checkbox(&mut side_docks, tr(lang, "Full-Height Docks"))
        .changed()
    {
        runtime.engine.write().global.ui.side_docks = side_docks;
        ui_state.set_status(tr(
            lang,
            if side_docks {
                "Full-Height side docks enabled"
            } else {
                "Full-Height side docks disabled"
            },
        ));
        ui.close();
    }

    ui.separator();

    for kind in DockKind::ALL {
        let mut is_open = ui_state.dock_state.find_tab(&kind).is_some();
        if ui.checkbox(&mut is_open, tr(lang, kind.title())).changed() {
            toggle_dock(&mut ui_state.dock_state, kind);
            ui.close();
        }
    }
}

/// Renders the **Docks** menu.
fn render_docks_menu(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ui.ctx());
    ui.menu_button(tr(lang, "Docks"), |ui| {
        render_docks_menu_entries(ui, runtime, ui_state);
    });
}

/// Renders the **Profile** menu with full CRUD, import/export, and dynamic 1-click radio switcher.
fn render_profile_menu(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ctx);
    ui.menu_button(tr(lang, "Profile"), |ui| {
        let active_profile = runtime.engine.read().profile.name.clone();
        let profiles = runtime.list_profiles();
        let can_remove = profiles.len() > 1;
        if ui.button(tr(lang, "New...")).clicked() {
            open_name_prompt(ctx, NamePromptKind::NewProfile, "");
            ui.close();
        }
        if ui.button(tr(lang, "Duplicate...")).clicked() {
            open_name_prompt(
                ctx,
                NamePromptKind::DuplicateProfile,
                format!("{active_profile} Copy"),
            );
            ui.close();
        }
        if ui.button(tr(lang, "Rename...")).clicked() {
            open_name_prompt(ctx, NamePromptKind::RenameProfile, active_profile.clone());
            ui.close();
        }
        if ui
            .add_enabled(can_remove, egui::Button::new(tr(lang, "Remove")))
            .clicked()
        {
            match runtime.remove_current_profile() {
                Ok(()) => {
                    let next_name = runtime.engine.read().profile.name.clone();
                    ui_state.set_status(if lang.is_zh() {
                        format!("已移除配置文件“{active_profile}”，已切换至“{next_name}”")
                    } else {
                        format!("Removed profile '{active_profile}', switched to '{next_name}'")
                    });
                }
                Err(err) => ui_state.set_status(if lang.is_zh() {
                    format!("移除配置文件失败：{err}")
                } else {
                    format!("Failed to remove profile: {err}")
                }),
            }
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Import...")).clicked() {
            if let Some(src_path) = rfd::FileDialog::new()
                .add_filter(tr(lang, "ROBS Profile (TOML)"), &["toml"])
                .pick_file()
            {
                match import_profile_from_file(runtime, &src_path) {
                    Ok(name) => ui_state.set_status(if lang.is_zh() {
                        format!("已导入配置文件“{name}”")
                    } else {
                        format!("Imported profile '{name}'")
                    }),
                    Err(err) => ui_state.set_status(if lang.is_zh() {
                        format!("配置文件导入失败：{err}")
                    } else {
                        format!("Profile import failed: {err}")
                    }),
                }
            }
            ui.close();
        }
        if ui.button(tr(lang, "Export...")).clicked() {
            let suggested = format!("{}.toml", sanitize_export_stem(&active_profile));
            if let Some(dst_path) = rfd::FileDialog::new()
                .add_filter(tr(lang, "ROBS Profile (TOML)"), &["toml"])
                .set_file_name(&suggested)
                .save_file()
            {
                let res = runtime.engine.read().save_profile(&dst_path);
                match res {
                    Ok(()) => ui_state.set_status(if lang.is_zh() {
                        format!("已导出配置文件“{active_profile}”至 {}", dst_path.display())
                    } else {
                        format!(
                            "Exported profile '{active_profile}' to {}",
                            dst_path.display()
                        )
                    }),
                    Err(err) => ui_state.set_status(if lang.is_zh() {
                        format!("配置文件导出失败：{err}")
                    } else {
                        format!("Profile export failed: {err}")
                    }),
                }
            }
            ui.close();
        }

        ui.separator();

        for name in &profiles {
            let is_active = *name == active_profile;
            if ui.radio(is_active, name).clicked() {
                if !is_active {
                    match runtime.switch_profile(name) {
                        Ok(()) => ui_state.set_status(if lang.is_zh() {
                            format!("已切换至配置文件“{name}”")
                        } else {
                            format!("Switched to profile '{name}'")
                        }),
                        Err(err) => {
                            ui_state.set_status(if lang.is_zh() {
                                format!("切换配置文件失败：{err}")
                            } else {
                                format!("Failed to switch profile: {err}")
                            });
                        }
                    }
                }
                ui.close();
            }
        }
    });
}

/// Renders the **Scene Collection** menu with full CRUD, import/export, Missing Files, and dynamic 1-click radio switcher.
fn render_scene_collection_menu(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ctx);
    ui.menu_button(tr(lang, "Scene Collection"), |ui| {
        let active_collection = runtime.engine.read().collection.name.clone();
        let collections = runtime.list_scene_collections();
        let can_remove = collections.len() > 1;
        if ui.button(tr(lang, "New...")).clicked() {
            open_name_prompt(ctx, NamePromptKind::NewCollection, "");
            ui.close();
        }
        if ui.button(tr(lang, "Duplicate...")).clicked() {
            open_name_prompt(
                ctx,
                NamePromptKind::DuplicateCollection,
                format!("{active_collection} Copy"),
            );
            ui.close();
        }
        if ui.button(tr(lang, "Rename...")).clicked() {
            open_name_prompt(
                ctx,
                NamePromptKind::RenameCollection,
                active_collection.clone(),
            );
            ui.close();
        }
        if ui
            .add_enabled(can_remove, egui::Button::new(tr(lang, "Remove")))
            .clicked()
        {
            match runtime.remove_current_collection() {
                Ok(()) => {
                    let next_name = runtime.engine.read().collection.name.clone();
                    ui_state.set_status(if lang.is_zh() {
                        format!("已移除场景集合“{active_collection}”，已切换至“{next_name}”")
                    } else {
                        format!(
                            "Removed collection '{active_collection}', switched to '{next_name}'"
                        )
                    });
                }
                Err(err) => ui_state.set_status(if lang.is_zh() {
                    format!("移除场景集合失败：{err}")
                } else {
                    format!("Failed to remove collection: {err}")
                }),
            }
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Import...")).clicked() {
            if let Some(src_path) = rfd::FileDialog::new()
                .add_filter(tr(lang, "ROBS Scene Collection (JSON)"), &["json"])
                .pick_file()
            {
                match import_collection_from_file(runtime, &src_path) {
                    Ok(name) => ui_state.set_status(if lang.is_zh() {
                        format!("已导入场景集合“{name}”")
                    } else {
                        format!("Imported scene collection '{name}'")
                    }),
                    Err(err) => ui_state.set_status(if lang.is_zh() {
                        format!("场景集合导入失败：{err}")
                    } else {
                        format!("Collection import failed: {err}")
                    }),
                }
            }
            ui.close();
        }
        if ui.button(tr(lang, "Export...")).clicked() {
            let suggested = format!("{}.json", sanitize_export_stem(&active_collection));
            if let Some(dst_path) = rfd::FileDialog::new()
                .add_filter(tr(lang, "ROBS Scene Collection (JSON)"), &["json"])
                .set_file_name(&suggested)
                .save_file()
            {
                let res = runtime.engine.read().save_collection(&dst_path);
                match res {
                    Ok(()) => ui_state.set_status(if lang.is_zh() {
                        format!(
                            "已导出场景集合“{active_collection}”至 {}",
                            dst_path.display()
                        )
                    } else {
                        format!(
                            "Exported collection '{active_collection}' to {}",
                            dst_path.display()
                        )
                    }),
                    Err(err) => ui_state.set_status(if lang.is_zh() {
                        format!("场景集合导出失败：{err}")
                    } else {
                        format!("Collection export failed: {err}")
                    }),
                }
            }
            ui.close();
        }
        if ui.button(tr(lang, "Import from OBS Studio...")).clicked() {
            ui_state.show_obs_import = true;
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "Show Missing Files")).clicked() {
            ui_state.show_missing_files = true;
            ui.close();
        }
        if ui.button(tr(lang, "Save Collection")).clicked() {
            save_with_status(
                runtime,
                ui_state,
                if lang.is_zh() {
                    format!("场景集合“{active_collection}”已保存")
                } else {
                    format!("Collection '{active_collection}' saved")
                },
            );
            ui.close();
        }

        ui.separator();

        for name in &collections {
            let is_active = *name == active_collection;
            if ui.radio(is_active, name).clicked() {
                if !is_active {
                    match runtime.switch_scene_collection(name) {
                        Ok(()) => ui_state.set_status(if lang.is_zh() {
                            format!("已切换至场景集合“{name}”")
                        } else {
                            format!("Switched to scene collection '{name}'")
                        }),
                        Err(err) => {
                            ui_state.set_status(if lang.is_zh() {
                                format!("切换场景集合失败：{err}")
                            } else {
                                format!("Failed to switch collection: {err}")
                            });
                        }
                    }
                }
                ui.close();
            }
        }
    });
}

/// Renders the **Tools** menu.
fn render_tools_menu(
    ui: &mut egui::Ui,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ui.ctx());
    ui.menu_button(tr(lang, "Tools"), |ui| {
        if ui.button(tr(lang, "Auto-Configuration Wizard...")).clicked() {
            ui_state.show_auto_config = true;
            ui.close();
        }
        if ui.button(tr(lang, "Output Timer...")).clicked() {
            ui_state.show_output_timer = true;
            ui.close();
        }
        if ui.button(tr(lang, "Automatic Scene Switcher...")).clicked() {
            ui_state.show_scene_switcher = true;
            ui.close();
        }
        if ui
            .button(tr(lang, "Compress Clip to Target Size..."))
            .clicked()
        {
            ui_state.show_clip_compressor = true;
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "WebSocket Server Settings...")).clicked() {
            ui_state.settings_tab = SettingsTab::Advanced;
            ui_state.show_settings = true;
            ui.close();
        }

        let ws_label = tr(
            lang,
            if runtime.websocket_running {
                "Stop WebSocket Server"
            } else {
                "Start WebSocket Server"
            },
        );
        if ui.button(ws_label).clicked() {
            match runtime.toggle_websocket_server() {
                Ok(true) => {
                    let addr = runtime
                        .websocket_addr
                        .as_deref()
                        .unwrap_or("127.0.0.1:4455");
                    ui_state.set_status(if lang.is_zh() {
                        format!("WebSocket 服务器已启动：{addr}")
                    } else {
                        format!("WebSocket server started on {addr}")
                    });
                }
                Ok(false) => {
                    ui_state.set_status(tr(lang, "WebSocket server stopped"));
                }
                Err(err) => {
                    ui_state.set_status(if lang.is_zh() {
                        format!("WebSocket 错误：{err}")
                    } else {
                        format!("WebSocket error: {err}")
                    });
                }
            }
            ui.close();
        }

        let mcp_label = if runtime.mcp_running {
            let addr = runtime
                .mcp_addr
                .as_deref()
                .unwrap_or("127.0.0.1:4456");
            if lang.is_zh() {
                format!("停止 MCP 服务器 ({addr})")
            } else {
                format!("Stop MCP Server ({addr})")
            }
        } else {
            tr(lang, "Start MCP Server (AI Control)").to_owned()
        };
        if ui.button(mcp_label).clicked() {
            match runtime.toggle_mcp_server() {
                Ok(true) => {
                    let addr = runtime
                        .mcp_addr
                        .as_deref()
                        .unwrap_or("127.0.0.1:4456");
                    ui_state.set_status(if lang.is_zh() {
                        format!("MCP 服务器正在监听 http://{addr}/mcp（需要 Bearer 令牌，可在“工具”菜单复制）")
                    } else {
                        format!(
                            "MCP server listening on http://{addr}/mcp (Bearer token required — copy via Tools menu)"
                        )
                    });
                }
                Ok(false) => {
                    ui_state.set_status(tr(lang, "MCP server stopped"));
                }
                Err(err) => {
                    ui_state.set_status(if lang.is_zh() {
                        format!("MCP 服务器错误：{err}")
                    } else {
                        format!("MCP server error: {err}")
                    });
                }
            }
            ui.close();
        }
        if runtime.mcp_running {
            if let Some(token) = runtime.mcp_token.clone() {
                if ui.button(tr(lang, "Copy MCP Bearer Token")).clicked() {
                    ui.ctx().copy_text(token);
                    ui_state.set_status(tr(lang, "MCP Bearer token copied to clipboard"));
                    ui.close();
                }
            }
        }

        ui.separator();

        if ui.button(tr(lang, "Reset Telemetry Stats")).clicked() {
            runtime.reset_stats();
            ui_state.set_status(tr(lang, "Telemetry stats reset"));
            ui.close();
        }
    });
}

/// Renders the **Help** menu.
fn render_help_menu(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    runtime: &StudioRuntime,
    ui_state: &mut UiState,
) {
    let lang = active_language(ctx);
    ui.menu_button(tr(lang, "Help"), |ui| {
        if ui.button(tr(lang, "Help Portal")).clicked() {
            ctx.open_url(egui::OpenUrl::new_tab(
                "https://github.com/robs-foundation/robs#readme",
            ));
            ui.close();
        }
        if ui.button(tr(lang, "Visit Website")).clicked() {
            ctx.open_url(egui::OpenUrl::new_tab(
                "https://github.com/robs-foundation/robs",
            ));
            ui.close();
        }

        ui.menu_button(tr(lang, "Log Files"), |ui| {
            if ui.button(tr(lang, "Show Log Files")).clicked() {
                let logs_dir = runtime.config_dir.join("logs");
                match open_folder_in_os(&logs_dir) {
                    Ok(()) => {
                        ui_state.set_status(if lang.is_zh() {
                            format!("已打开日志文件夹：{}", logs_dir.display())
                        } else {
                            format!("Opened log folder: {}", logs_dir.display())
                        });
                    }
                    Err(err) => ui_state.set_status(err),
                }
                ui.close();
            }
            if ui.button(tr(lang, "View Current Log")).clicked() {
                ui_state.show_log_viewer = true;
                ui.close();
            }
        });

        if ui.button(tr(lang, "Check for Updates...")).clicked() {
            ui_state.show_updater = true;
            ui_state.updater.check_for_updates(false);
            ui.close();
        }

        ui.separator();

        if ui.button(tr(lang, "About ROBS")).clicked() {
            ui_state.show_about = true;
            ui.close();
        }
    });
}

// =============================================================================
// Public Shared Clipboard Helpers (shared by menubar, preview, and sources dock)
// =============================================================================

/// Copies all currently selected [`SceneItem`]s in the active edit scene into
/// `ui_state.copied_items` and returns the number of items copied.
pub fn copy_selected_items(runtime: &StudioRuntime, ui_state: &mut UiState) -> usize {
    let copied: Vec<SceneItem> = {
        let engine = runtime.engine.read();
        let Some(scene_id) = engine.active_edit_scene_id() else {
            return 0;
        };
        let Some(scene) = engine.get_scene(scene_id) else {
            return 0;
        };
        scene
            .items
            .iter()
            .filter(|item| item.selected)
            .cloned()
            .collect()
    };

    let count = copied.len();
    if count > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.copied_items = copied;
        ui_state.set_status(if lang.is_zh() {
            format!("已复制 {count} 个来源")
        } else {
            format!(
                "Copied {count} {}",
                if count == 1 { "source" } else { "sources" }
            )
        });
    }
    count
}

/// Pastes `ui_state.copied_items` into the active edit scene as **references** to the
/// original underlying sources, preserving transforms, crop, blend, and color tags.
///
/// Returns the number of scene items pasted.
pub fn paste_items_reference(runtime: &mut StudioRuntime, ui_state: &mut UiState) -> usize {
    if ui_state.copied_items.is_empty() {
        return 0;
    }

    let items_to_paste = ui_state.copied_items.clone();
    let pasted = {
        let mut engine = runtime.engine.write();
        paste_items_reference_in_engine(&mut engine, &items_to_paste)
    };

    if pasted > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.set_status(if lang.is_zh() {
            format!("已粘贴 {pasted} 个来源（引用）")
        } else {
            format!(
                "Pasted {pasted} {} (Reference)",
                if pasted == 1 { "source" } else { "sources" }
            )
        });
    }
    pasted
}

/// Core engine-level reference paste implementation (also directly unit-testable).
fn paste_items_reference_in_engine(engine: &mut StudioEngine, copied: &[SceneItem]) -> usize {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return 0;
    };

    let mut new_item_ids: Vec<SceneItemId> = Vec::new();
    for template in copied {
        if engine.get_source(template.source_id).is_none() {
            continue;
        }
        if let Ok(new_id) = engine.add_source_to_scene(scene_id, template.source_id) {
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(new_id) {
                    apply_copied_item_attributes(item, template);
                }
            }
            new_item_ids.push(new_id);
        }
    }

    if !new_item_ids.is_empty() {
        if let Some(scene) = engine.get_scene_mut(scene_id) {
            scene.clear_selection();
            for &id in &new_item_ids {
                scene.select_item(id, true);
            }
        }
    }

    new_item_ids.len()
}

/// Pastes `ui_state.copied_items` into the active edit scene as independent **duplicated**
/// sources (cloning settings, audio config, and filters), falling back to reference paste for
/// sources marked [`SourceCaps::DO_NOT_DUPLICATE`].
///
/// Returns the number of scene items pasted.
pub fn paste_items_duplicate(runtime: &mut StudioRuntime, ui_state: &mut UiState) -> usize {
    if ui_state.copied_items.is_empty() {
        return 0;
    }

    let items_to_paste = ui_state.copied_items.clone();
    let (pasted, newly_created_sources) = {
        let mut engine = runtime.engine.write();
        paste_items_duplicate_in_engine(&mut engine, &items_to_paste)
    };

    // Instantiate live runtimes and audio/filter chains for each duplicated source.
    for new_source_id in newly_created_sources {
        let maybe_meta = runtime
            .engine
            .read()
            .get_source(new_source_id)
            .map(|r| (r.type_id.clone(), r.settings.clone(), r.has_audio()));

        if let Some((type_id, settings, has_audio)) = maybe_meta {
            if let Some(rt) = SourceRegistry::create_with_settings(&type_id, &settings) {
                if let Some(frame) = rt.video_frame() {
                    if frame.is_valid() {
                        if let Some(rec) = runtime.engine.write().get_source_mut(new_source_id) {
                            rec.width = frame.width;
                            rec.height = frame.height;
                        }
                        if let Some(compositor) = &mut runtime.compositor {
                            let _ = compositor.upload_source_rgba(
                                new_source_id,
                                frame.width,
                                frame.height,
                                frame.generation,
                                &frame.data,
                            );
                        }
                    }
                }
                runtime.source_runtimes.insert(new_source_id, rt);
            } else {
                runtime.sync_source_settings(new_source_id);
            }
            if has_audio {
                runtime.sync_source_audio(new_source_id);
                runtime.sync_source_filters(new_source_id);
            }
        }
    }

    if pasted > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.set_status(if lang.is_zh() {
            format!("已粘贴 {pasted} 个来源（副本）")
        } else {
            format!(
                "Pasted {pasted} {} (Duplicate)",
                if pasted == 1 { "source" } else { "sources" }
            )
        });
    }
    pasted
}

/// Core engine-level duplicate paste implementation returning `(pasted_count, new_source_ids)`.
fn paste_items_duplicate_in_engine(
    engine: &mut StudioEngine,
    copied: &[SceneItem],
) -> (usize, Vec<SourceId>) {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return (0, Vec::new());
    };

    let mut new_item_ids: Vec<SceneItemId> = Vec::new();
    let mut new_source_ids: Vec<SourceId> = Vec::new();

    for template in copied {
        let Some(orig_source) = engine.get_source(template.source_id).cloned() else {
            continue;
        };

        // Respect OBS DO_NOT_DUPLICATE capability (e.g. hardware capture devices).
        let target_source_id = if orig_source.caps.contains(SourceCaps::DO_NOT_DUPLICATE) {
            orig_source.id
        } else {
            let unique_name = next_unique_source_name_in_engine(engine, &orig_source.name);
            let Ok(new_src_id) = engine.create_source(
                orig_source.type_id.clone(),
                unique_name,
                orig_source.kind,
                orig_source.caps,
            ) else {
                continue;
            };
            if let Some(new_rec) = engine.get_source_mut(new_src_id) {
                new_rec.width = orig_source.width;
                new_rec.height = orig_source.height;
                new_rec.enabled = orig_source.enabled;
                new_rec.deinterlace = orig_source.deinterlace;
                new_rec.settings = orig_source.settings.clone();
                new_rec.audio = orig_source.audio.clone();
                new_rec.filters = orig_source
                    .filters
                    .iter()
                    .map(|f| {
                        let mut cloned = f.clone();
                        cloned.id = FilterId::new();
                        cloned
                    })
                    .collect();
            }
            new_source_ids.push(new_src_id);
            new_src_id
        };

        if let Ok(new_id) = engine.add_source_to_scene(scene_id, target_source_id) {
            if let Some(scene) = engine.get_scene_mut(scene_id) {
                if let Some(item) = scene.get_item_mut(new_id) {
                    apply_copied_item_attributes(item, template);
                }
            }
            new_item_ids.push(new_id);
        }
    }

    if !new_item_ids.is_empty() {
        if let Some(scene) = engine.get_scene_mut(scene_id) {
            scene.clear_selection();
            for &id in &new_item_ids {
                scene.select_item(id, true);
            }
        }
    }

    (new_item_ids.len(), new_source_ids)
}

/// Copies the [`robs_core::Transform2D`] of the first selected scene item into
/// `ui_state.copied_transform`. Returns `true` if a transform was copied.
pub fn copy_selected_transform(runtime: &StudioRuntime, ui_state: &mut UiState) -> bool {
    let tf = {
        let engine = runtime.engine.read();
        let Some(scene_id) = engine.active_edit_scene_id() else {
            return false;
        };
        let Some(scene) = engine.get_scene(scene_id) else {
            return false;
        };
        scene
            .items
            .iter()
            .find(|item| item.selected)
            .map(|item| item.transform.clone())
    };

    if let Some(transform) = tf {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.copied_transform = Some(transform);
        ui_state.set_status(lang.pick("Copied transform", "已复制变换"));
        true
    } else {
        false
    }
}

/// Applies `ui_state.copied_transform` to every unlocked selected item in the active edit scene.
///
/// Returns the number of scene items whose transform was updated.
pub fn paste_transform_to_selected(runtime: &mut StudioRuntime, ui_state: &mut UiState) -> usize {
    let Some(tf) = ui_state.copied_transform.clone() else {
        return 0;
    };

    let updated = {
        let mut engine = runtime.engine.write();
        paste_transform_in_engine(&mut engine, &tf)
    };

    if updated > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.set_status(lang.pick("Pasted transform", "已粘贴变换"));
    }
    updated
}

/// Core engine-level transform paste implementation respecting item locks.
fn paste_transform_in_engine(
    engine: &mut StudioEngine,
    transform: &robs_core::Transform2D,
) -> usize {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return 0;
    };
    let targets: Vec<SceneItemId> = {
        let Some(scene) = engine.get_scene(scene_id) else {
            return 0;
        };
        scene
            .items
            .iter()
            .filter(|item| item.selected && !item.locked)
            .map(|item| item.id)
            .collect()
    };

    let mut updated = 0;
    for item_id in targets {
        if engine
            .set_item_transform(scene_id, item_id, transform.clone())
            .is_ok()
        {
            updated += 1;
        }
    }
    updated
}

/// Copies all filters attached to `source_id` into `ui_state.copied_filters`.
///
/// Returns the number of filters copied.
pub fn copy_source_filters(
    runtime: &StudioRuntime,
    ui_state: &mut UiState,
    source_id: SourceId,
) -> usize {
    let filters: Vec<FilterRecord> = {
        let engine = runtime.engine.read();
        engine
            .get_source(source_id)
            .map(|src| src.filters.clone())
            .unwrap_or_default()
    };

    let count = filters.len();
    let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
    ui_state.copied_filters = filters;
    if count > 0 {
        ui_state.set_status(if lang.is_zh() {
            format!("已复制 {count} 个滤镜")
        } else {
            format!(
                "Copied {count} {}",
                if count == 1 { "filter" } else { "filters" }
            )
        });
    } else {
        ui_state.set_status(lang.pick("Source has no filters to copy", "该来源没有可复制的滤镜"));
    }
    count
}

/// Pastes `ui_state.copied_filters` onto `source_id`, assigning fresh [`FilterId`]s and
/// avoiding filter name collisions.
///
/// Returns the total number of filters appended.
pub fn paste_source_filters(
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    source_id: SourceId,
) -> usize {
    if ui_state.copied_filters.is_empty() {
        return 0;
    }

    let filters_to_paste = ui_state.copied_filters.clone();
    let (added, touched_sources) = {
        let mut engine = runtime.engine.write();
        paste_filters_in_engine(&mut engine, Some(source_id), &filters_to_paste)
    };

    for id in touched_sources {
        runtime.sync_source_filters(id);
    }

    if added > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.set_status(if lang.is_zh() {
            format!("已粘贴 {added} 个滤镜")
        } else {
            format!(
                "Pasted {added} {}",
                if added == 1 { "filter" } else { "filters" }
            )
        });
    }
    added
}

/// Core engine-level filter paste returning `(filters_added, touched_source_ids)`.
fn paste_filters_in_engine(
    engine: &mut StudioEngine,
    explicit_source: Option<SourceId>,
    copied: &[FilterRecord],
) -> (usize, Vec<SourceId>) {
    let target_sources: Vec<SourceId> = if let Some(id) = explicit_source {
        vec![id]
    } else {
        selected_unique_source_ids(engine)
    };

    let mut total_added = 0;
    let mut touched = Vec::new();

    for target_id in target_sources {
        let Some(existing_names) = engine
            .get_source(target_id)
            .map(|src| src.filters.iter().map(|f| f.name.clone()).collect::<Vec<_>>())
        else {
            continue;
        };

        let mut names = existing_names;
        let mut added_for_source = 0;
        for tmpl in copied {
            let mut cloned = tmpl.clone();
            cloned.id = FilterId::new();
            cloned.name = next_unique_label(&names, &tmpl.name);
            names.push(cloned.name.clone());
            if engine.add_filter(target_id, cloned).is_ok() {
                added_for_source += 1;
                total_added += 1;
            }
        }
        if added_for_source > 0 {
            touched.push(target_id);
        }
    }

    (total_added, touched)
}

/// Removes all currently selected scene items in the active edit scene and reports status.
///
/// Returns the number of scene items removed.
pub fn remove_selected_items(runtime: &mut StudioRuntime, ui_state: &mut UiState) -> usize {
    let removed = {
        let mut engine = runtime.engine.write();
        remove_selected_items_in_engine(&mut engine)
    };

    if removed > 0 {
        let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
        ui_state.set_status(if lang.is_zh() {
            format!("已移除 {removed} 个来源")
        } else {
            format!(
                "Removed {removed} {}",
                if removed == 1 { "source" } else { "sources" }
            )
        });
    }
    removed
}

/// Core engine-level removal of all selected items in the active edit scene.
fn remove_selected_items_in_engine(engine: &mut StudioEngine) -> usize {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return 0;
    };
    let selected_ids: Vec<SceneItemId> = {
        let Some(scene) = engine.get_scene(scene_id) else {
            return 0;
        };
        scene
            .items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.id)
            .collect()
    };

    let mut removed = 0;
    for item_id in selected_ids {
        if engine.remove_scene_item(scene_id, item_id).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Copies transform, visibility, blend, scale filter, transitions, and color tag from `src` onto `dst`.
fn apply_copied_item_attributes(dst: &mut SceneItem, src: &SceneItem) {
    dst.visible = src.visible;
    dst.color_tag = src.color_tag;
    dst.transform = src.transform.clone();
    dst.scale_filter = src.scale_filter;
    dst.blend_mode = src.blend_mode;
    dst.blend_method = src.blend_method;
    dst.show_transition = src.show_transition.clone();
    dst.hide_transition = src.hide_transition.clone();
}

/// Returns the first selected item's [`SourceId`] in `engine`'s active edit scene.
fn first_selected_source_id(engine: &StudioEngine) -> Option<SourceId> {
    let scene_id = engine.active_edit_scene_id()?;
    let scene = engine.get_scene(scene_id)?;
    scene.items.iter().find(|item| item.selected).map(|i| i.source_id)
}

/// Collects deduplicated [`SourceId`]s for all selected items in `engine`'s active edit scene.
fn selected_unique_source_ids(engine: &StudioEngine) -> Vec<SourceId> {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return Vec::new();
    };
    let Some(scene) = engine.get_scene(scene_id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in &scene.items {
        if item.selected && !out.contains(&item.source_id) {
            out.push(item.source_id);
        }
    }
    out
}

/// Generates a unique source name in `engine` based on `base` (`"Base"`, `"Base 2"`, ...).
fn next_unique_source_name_in_engine(engine: &StudioEngine, base: &str) -> String {
    let names: Vec<String> = engine
        .collection
        .sources
        .iter()
        .map(|s| s.name.clone())
        .collect();
    next_unique_label(&names, base)
}

/// Deduplicates `base` against `existing` using `"<base> 2"`, `"<base> 3"`, ...
fn next_unique_label(existing: &[String], base: &str) -> String {
    if !existing.iter().any(|n| n == base) {
        return base.to_owned();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base} {n}");
        if !existing.iter().any(|existing_name| existing_name == &candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Sanitizes a profile or collection name for use as a default exported filename stem.
fn sanitize_export_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Untitled".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Imports a ROBS TOML profile file into `runtime.config_dir/profiles/` and activates it.
fn import_profile_from_file(runtime: &mut StudioRuntime, src_path: &Path) -> Result<String, String> {
    let mut profile =
        load_toml::<ProfileConfig>(src_path).map_err(|e| format!("Invalid profile TOML: {e}"))?;
    if profile.name.trim().is_empty() {
        profile.name = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported Profile")
            .to_owned();
    }

    let existing = runtime.list_profiles();
    if existing.iter().any(|n| n == &profile.name) {
        profile.name = next_unique_label(&existing, &profile.name);
    }

    let name = profile.name.clone();
    let dst_dir = runtime.config_dir.join("profiles");
    std::fs::create_dir_all(&dst_dir).map_err(|e| format!("Failed to create profiles dir: {e}"))?;
    let dst_path = dst_dir.join(format!("{}.toml", sanitize_export_stem(&name)));
    save_toml_atomic(&dst_path, &profile).map_err(|e| format!("Failed to write profile: {e}"))?;
    runtime.switch_profile(&name)?;
    Ok(name)
}

/// Imports a ROBS JSON scene collection file into `runtime.config_dir/scenes/` and activates it.
fn import_collection_from_file(
    runtime: &mut StudioRuntime,
    src_path: &Path,
) -> Result<String, String> {
    let mut collection = load_json::<SceneCollection>(src_path)
        .map_err(|e| format!("Invalid scene collection JSON: {e}"))?;
    if collection.name.trim().is_empty() {
        collection.name = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported Collection")
            .to_owned();
    }

    let existing = runtime.list_scene_collections();
    if existing.iter().any(|n| n == &collection.name) {
        collection.name = next_unique_label(&existing, &collection.name);
    }

    let name = collection.name.clone();
    let dst_dir = runtime.config_dir.join("scenes");
    std::fs::create_dir_all(&dst_dir).map_err(|e| format!("Failed to create scenes dir: {e}"))?;
    let dst_path = dst_dir.join(format!("{}.json", sanitize_export_stem(&name)));
    save_json_atomic(&dst_path, &collection)
        .map_err(|e| format!("Failed to write scene collection: {e}"))?;
    runtime.switch_scene_collection(&name)?;
    Ok(name)
}

// =============================================================================
// Internal Menu / Shortcut Helpers
// =============================================================================

/// Toggles fullscreen viewport state and updates `ui_state.fullscreen`.
fn toggle_fullscreen_interface(ctx: &egui::Context, ui_state: &mut UiState) {
    let lang = active_language(ctx);
    ui_state.fullscreen = !ui_state.fullscreen;
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(ui_state.fullscreen));
    ui_state.set_status(tr(
        lang,
        if ui_state.fullscreen {
            "Entered fullscreen interface"
        } else {
            "Exited fullscreen interface"
        },
    ));
}

/// Saves profile, global config, and scene collection and posts a status bar notification.
fn save_with_status(runtime: &StudioRuntime, ui_state: &mut UiState, ok_msg: impl Into<String>) {
    let lang = UiLanguage::from_code(&runtime.engine.read().global.language);
    match runtime.save_all() {
        Ok(()) => ui_state.set_status(ok_msg),
        Err(err) => ui_state.set_status(if lang.is_zh() {
            format!("保存失败：{err}")
        } else {
            format!("Save failed: {err}")
        }),
    }
}

/// Performs an engine undo and reports the reverted action label in the status bar.
fn execute_undo(runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let (undone, lang) = {
        let mut eng = runtime.engine.write();
        let lang = UiLanguage::from_code(&eng.global.language);
        (eng.undo(), lang)
    };
    if let Some(label) = undone {
        let localized = tr(lang, &label);
        ui_state.set_status(if lang.is_zh() {
            format!("已撤销：{localized}")
        } else {
            format!("Undid: {label}")
        });
    }
}

/// Performs an engine redo and reports the reapplied action label in the status bar.
fn execute_redo(runtime: &mut StudioRuntime, ui_state: &mut UiState) {
    let (redone, lang) = {
        let mut eng = runtime.engine.write();
        let lang = UiLanguage::from_code(&eng.global.language);
        (eng.redo(), lang)
    };
    if let Some(label) = redone {
        let localized = tr(lang, &label);
        ui_state.set_status(if lang.is_zh() {
            format!("已重做：{localized}")
        } else {
            format!("Redid: {label}")
        });
    }
}

/// Applies `action` to all unlocked selected items in the active edit scene and updates status.
fn execute_transform(
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    action: TransformAction,
) {
    let (updated, lang) = {
        let mut engine = runtime.engine.write();
        let lang = UiLanguage::from_code(&engine.global.language);
        (apply_transform_action(&mut engine, action), lang)
    };
    if updated > 0 {
        ui_state.set_status(tr(lang, action.status_label()));
    }
}

/// Applies `movement` to selected items in the active edit scene and updates status.
fn execute_order_move(runtime: &mut StudioRuntime, ui_state: &mut UiState, movement: OrderMove) {
    let (moved, lang) = {
        let mut engine = runtime.engine.write();
        let lang = UiLanguage::from_code(&engine.global.language);
        (apply_order_move(&mut engine, movement), lang)
    };
    if moved > 0 {
        let msg = match movement {
            OrderMove::Up => "Moved source up",
            OrderMove::Down => "Moved source down",
            OrderMove::Top => "Moved source to top",
            OrderMove::Bottom => "Moved source to bottom",
        };
        ui_state.set_status(tr(lang, msg));
    }
}

/// Returns `true` if the active edit scene currently has at least one selected item.
fn has_selected_scene_items(runtime: &StudioRuntime) -> bool {
    let engine = runtime.engine.read();
    active_scene_has_selection(&engine)
}

/// Returns `true` if `engine`'s active edit scene has at least one selected item.
fn active_scene_has_selection(engine: &StudioEngine) -> bool {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return false;
    };
    engine
        .get_scene(scene_id)
        .is_some_and(|scene| scene.items.iter().any(|item| item.selected))
}

/// Applies a [`TransformAction`] to every unlocked selected item in `engine`'s active edit scene.
///
/// Returns the number of scene items whose transform was updated.
pub fn apply_transform_action(engine: &mut StudioEngine, action: TransformAction) -> usize {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return 0;
    };

    let canvas_size = Vec2::new(
        engine.profile.video.base_width.max(1) as f32,
        engine.profile.video.base_height.max(1) as f32,
    );

    let targets: Vec<(SceneItemId, Vec2, robs_core::Transform2D)> = {
        let Some(scene) = engine.get_scene(scene_id) else {
            return 0;
        };
        scene
            .items
            .iter()
            .filter(|item| item.selected && !item.locked)
            .map(|item| {
                let src_size = resolve_source_size(engine, item.source_id, canvas_size);
                (item.id, src_size, item.transform.clone())
            })
            .collect()
    };

    let mut updated = 0;
    for (item_id, src_size, mut transform) in targets {
        match action {
            TransformAction::Reset => transform.reset(),
            TransformAction::RotateCw90 => transform.rotate_by(90.0),
            TransformAction::RotateCcw90 => transform.rotate_by(-90.0),
            TransformAction::Rotate180 => transform.rotate_by(180.0),
            TransformAction::FlipHorizontal => transform.flip_horizontal(),
            TransformAction::FlipVertical => transform.flip_vertical(),
            TransformAction::FitToScreen => transform.fit_to_screen(src_size, canvas_size),
            TransformAction::StretchToScreen => transform.stretch_to_screen(src_size, canvas_size),
            TransformAction::CenterToScreen => transform.center_to_screen(src_size, canvas_size),
            TransformAction::CenterHorizontally => {
                transform.center_horizontally(src_size, canvas_size);
            }
            TransformAction::CenterVertically => {
                transform.center_vertically(src_size, canvas_size);
            }
        }
        if engine.set_item_transform(scene_id, item_id, transform).is_ok() {
            updated += 1;
        }
    }

    updated
}

/// Resolves a source's nominal pixel dimensions from its settings, falling back to `canvas_size`.
fn resolve_source_size(
    engine: &StudioEngine,
    source_id: robs_core::SourceId,
    canvas_size: Vec2,
) -> Vec2 {
    if let Some(source) = engine.get_source(source_id) {
        let w = source.settings.get_i64("width");
        let h = source.settings.get_i64("height");
        if w > 0 && h > 0 {
            return Vec2::new(w as f32, h as f32);
        }
        if source.width > 0 && source.height > 0 {
            return Vec2::new(source.width as f32, source.height as f32);
        }
    }
    canvas_size
}

/// Reorders all selected items in `engine`'s active edit scene according to `movement`.
///
/// Preserves relative ordering among multi-selected items when shifting up or down.
/// Returns the number of reordered items.
pub fn apply_order_move(engine: &mut StudioEngine, movement: OrderMove) -> usize {
    let Some(scene_id) = engine.active_edit_scene_id() else {
        return 0;
    };

    let mut selected_ids: Vec<SceneItemId> = {
        let Some(scene) = engine.get_scene(scene_id) else {
            return 0;
        };
        scene
            .items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.id)
            .collect()
    };

    // When moving upward or to the bottom, iterate in the order that preserves multi-selection order.
    if matches!(movement, OrderMove::Up | OrderMove::Bottom) {
        selected_ids.reverse();
    }

    let mut moved = 0;
    for item_id in selected_ids {
        if engine
            .reorder_scene_item(scene_id, item_id, movement)
            .is_ok()
        {
            moved += 1;
        }
    }
    moved
}

/// Toggles the visibility of `kind` inside `dock_state`.
///
/// If the dock tab is currently open, it is removed and `false` is returned.
/// Otherwise, it is appended to the focused leaf and `true` is returned.
pub fn toggle_dock(dock_state: &mut egui_dock::DockState<DockKind>, kind: DockKind) -> bool {
    if let Some(path) = dock_state.find_tab(&kind) {
        dock_state.remove_tab(path);
        false
    } else {
        dock_state.push_to_focused_leaf(kind);
        true
    }
}

/// Ensures `kind` is open and active inside `dock_state`.
pub fn ensure_dock_visible(dock_state: &mut egui_dock::DockState<DockKind>, kind: DockKind) {
    if let Some(path) = dock_state.find_tab(&kind) {
        let _ = dock_state.set_active_tab(path);
    } else {
        dock_state.push_to_focused_leaf(kind);
    }
}

/// Generates the next unique default scene name (`"Scene 2"`, `"Scene 3"`, ...).
#[must_use]
pub fn next_scene_name(engine: &StudioEngine) -> String {
    let mut index = engine.collection.scenes.len().saturating_add(1).max(1);
    loop {
        let candidate = if index == 1 {
            "Scene".to_owned()
        } else {
            format!("Scene {index}")
        };
        if !engine.collection.scenes.iter().any(|s| s.name == candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Helper for tests and callers wanting the active scene ID if present.
#[allow(dead_code)]
fn active_scene_id(engine: &StudioEngine) -> Option<SceneId> {
    engine.active_edit_scene_id()
}

#[cfg(test)]
mod tests {
    use super::*;
    use robs_core::{BoundsType, SourceCaps, SourceKind, Transform2D};

    fn engine_with_single_selected_item(
        width: i64,
        height: i64,
    ) -> (StudioEngine, SceneId, SceneItemId) {
        let mut engine = StudioEngine::new_default();
        let scene_id = engine.active_edit_scene_id().expect("default scene");
        let src_id = engine
            .create_source("color_source", "Color", SourceKind::Input, SourceCaps::VIDEO)
            .expect("create source");
        if let Some(src) = engine.get_source_mut(src_id) {
            src.settings.set_i64("width", width);
            src.settings.set_i64("height", height);
        }
        let item_id = engine
            .add_source_to_scene(scene_id, src_id)
            .expect("add item");
        engine
            .get_scene_mut(scene_id)
            .expect("scene")
            .select_item(item_id, false);
        (engine, scene_id, item_id)
    }

    #[test]
    fn transform_actions_update_selected_item_and_respect_locks() {
        let (mut engine, scene_id, item_id) = engine_with_single_selected_item(640, 360);

        // Rotate CW 90, CCW 90, 180.
        assert_eq!(apply_transform_action(&mut engine, TransformAction::RotateCw90), 1);
        assert_eq!(
            engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform.rot_deg,
            90.0
        );
        assert_eq!(apply_transform_action(&mut engine, TransformAction::RotateCcw90), 1);
        assert_eq!(
            engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform.rot_deg,
            0.0
        );
        assert_eq!(apply_transform_action(&mut engine, TransformAction::Rotate180), 1);
        assert_eq!(
            engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform.rot_deg,
            180.0
        );

        // Flip horizontal & vertical.
        assert_eq!(
            apply_transform_action(&mut engine, TransformAction::FlipHorizontal),
            1
        );
        assert_eq!(
            apply_transform_action(&mut engine, TransformAction::FlipVertical),
            1
        );
        let tf = &engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform;
        assert_eq!(tf.scale, Vec2::new(-1.0, -1.0));

        // Reset restores identity.
        assert_eq!(apply_transform_action(&mut engine, TransformAction::Reset), 1);
        let tf = &engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform;
        assert_eq!(tf.pos, Vec2::ZERO);
        assert_eq!(tf.rot_deg, 0.0);
        assert_eq!(tf.scale, Vec2::ONE);

        // Center horizontally, vertically, and to screen on 1920x1080 canvas with 640x360 source.
        assert_eq!(
            apply_transform_action(&mut engine, TransformAction::CenterHorizontally),
            1
        );
        let tf = &engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform;
        assert!((tf.pos.x - 640.0).abs() < 1e-3);
        assert!((tf.pos.y - 0.0).abs() < 1e-3);

        assert_eq!(
            apply_transform_action(&mut engine, TransformAction::CenterVertically),
            1
        );
        let tf = &engine.get_scene(scene_id).unwrap().get_item(item_id).unwrap().transform;
        assert!((tf.pos.x - 640.0).abs() < 1e-3);
        assert!((tf.pos.y - 360.0).abs() < 1e-3);

        // Fit & Stretch set expected bounds types.
        assert_eq!(apply_transform_action(&mut engine, TransformAction::FitToScreen), 1);
        assert_eq!(
            engine
                .get_scene(scene_id)
                .unwrap()
                .get_item(item_id)
                .unwrap()
                .transform
                .bounds_type,
            BoundsType::ScaleInner
        );
        assert_eq!(
            apply_transform_action(&mut engine, TransformAction::StretchToScreen),
            1
        );
        assert_eq!(
            engine
                .get_scene(scene_id)
                .unwrap()
                .get_item(item_id)
                .unwrap()
                .transform
                .bounds_type,
            BoundsType::Stretch
        );

        // Locked items are never mutated by transform actions.
        engine.set_item_locked(scene_id, item_id, true).expect("lock");
        assert_eq!(apply_transform_action(&mut engine, TransformAction::Reset), 0);
        assert_eq!(
            engine
                .get_scene(scene_id)
                .unwrap()
                .get_item(item_id)
                .unwrap()
                .transform
                .bounds_type,
            BoundsType::Stretch
        );
    }

    #[test]
    fn transform_status_labels_are_strictly_ascii() {
        let actions = [
            TransformAction::Reset,
            TransformAction::RotateCw90,
            TransformAction::RotateCcw90,
            TransformAction::Rotate180,
            TransformAction::FlipHorizontal,
            TransformAction::FlipVertical,
            TransformAction::FitToScreen,
            TransformAction::StretchToScreen,
            TransformAction::CenterToScreen,
            TransformAction::CenterHorizontally,
            TransformAction::CenterVertically,
        ];
        for action in actions {
            assert!(
                action.status_label().is_ascii(),
                "status label for {action:?} must be ASCII"
            );
        }
    }

    #[test]
    fn order_move_reorders_selected_items_in_scene() {
        let mut engine = StudioEngine::new_default();
        let scene_id = active_scene_id(&engine).expect("scene");
        let s1 = engine
            .create_source("color_source", "S1", SourceKind::Input, SourceCaps::VIDEO)
            .unwrap();
        let s2 = engine
            .create_source("color_source", "S2", SourceKind::Input, SourceCaps::VIDEO)
            .unwrap();
        let s3 = engine
            .create_source("color_source", "S3", SourceKind::Input, SourceCaps::VIDEO)
            .unwrap();

        let id1 = engine.add_source_to_scene(scene_id, s1).unwrap();
        let id2 = engine.add_source_to_scene(scene_id, s2).unwrap();
        let id3 = engine.add_source_to_scene(scene_id, s3).unwrap();

        // Select bottommost item (id1) and move it up -> [id2, id1, id3].
        engine.get_scene_mut(scene_id).unwrap().select_item(id1, false);
        assert_eq!(apply_order_move(&mut engine, OrderMove::Up), 1);
        let ids: Vec<_> = engine
            .get_scene(scene_id)
            .unwrap()
            .items
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, vec![id2, id1, id3]);

        // Move to Top -> [id2, id3, id1].
        assert_eq!(apply_order_move(&mut engine, OrderMove::Top), 1);
        let ids: Vec<_> = engine
            .get_scene(scene_id)
            .unwrap()
            .items
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, vec![id2, id3, id1]);

        // Move Down -> [id2, id1, id3].
        assert_eq!(apply_order_move(&mut engine, OrderMove::Down), 1);
        let ids: Vec<_> = engine
            .get_scene(scene_id)
            .unwrap()
            .items
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, vec![id2, id1, id3]);

        // Move to Bottom -> [id1, id2, id3].
        assert_eq!(apply_order_move(&mut engine, OrderMove::Bottom), 1);
        let ids: Vec<_> = engine
            .get_scene(scene_id)
            .unwrap()
            .items
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, vec![id1, id2, id3]);
    }

    #[test]
    fn toggle_and_ensure_dock_visibility_work_for_all_docks() {
        let mut dock_state = default_dock_state();

        // Default layout opens the 5 classic OBS bottom docks and omits Stats until toggled.
        assert!(dock_state.find_tab(&DockKind::Stats).is_none());
        for kind in [
            DockKind::Scenes,
            DockKind::Sources,
            DockKind::AudioMixer,
            DockKind::Transitions,
            DockKind::Controls,
        ] {
            assert!(
                dock_state.find_tab(&kind).is_some(),
                "default layout should include {kind:?}"
            );
            // Toggle off.
            assert!(!toggle_dock(&mut dock_state, kind));
            assert!(dock_state.find_tab(&kind).is_none());
            // Toggle back on.
            assert!(toggle_dock(&mut dock_state, kind));
            assert!(dock_state.find_tab(&kind).is_some());
        }

        // Toggle Stats on, off, then restore via ensure_dock_visible.
        assert!(toggle_dock(&mut dock_state, DockKind::Stats));
        assert!(dock_state.find_tab(&DockKind::Stats).is_some());
        assert!(!toggle_dock(&mut dock_state, DockKind::Stats));
        assert!(dock_state.find_tab(&DockKind::Stats).is_none());
        ensure_dock_visible(&mut dock_state, DockKind::Stats);
        assert!(dock_state.find_tab(&DockKind::Stats).is_some());
    }

    #[test]
    fn next_scene_name_skips_existing_names() {
        let mut engine = StudioEngine::new_default();
        assert_eq!(next_scene_name(&engine), "Scene 2");
        engine.create_scene("Scene 2").unwrap();
        assert_eq!(next_scene_name(&engine), "Scene 3");
        engine.create_scene("Scene 4").unwrap();
        let candidate = next_scene_name(&engine);
        assert!(!engine.collection.scenes.iter().any(|s| s.name == candidate));
    }

    #[test]
    fn clipboard_reference_and_duplicate_paste_preserve_attributes_and_respect_caps() {
        let (mut engine, scene_id, item_id) = engine_with_single_selected_item(800, 450);
        let orig_source_id = engine
            .get_scene(scene_id)
            .unwrap()
            .get_item(item_id)
            .unwrap()
            .source_id;

        // Attach a custom transform and a filter to the original item/source.
        let mut custom_tf = Transform2D::default();
        custom_tf.pos = Vec2::new(120.0, 80.0);
        custom_tf.rot_deg = 15.0;
        engine
            .set_item_transform(scene_id, item_id, custom_tf.clone())
            .unwrap();

        let mut gain = FilterRecord::new("gain_filter", "Boost", true);
        gain.settings.set_f64("db", 4.5);
        engine.add_filter(orig_source_id, gain).unwrap();

        let copied = vec![
            engine
                .get_scene(scene_id)
                .unwrap()
                .get_item(item_id)
                .unwrap()
                .clone(),
        ];

        // 1. Paste (Reference) shares the same SourceId and copies transform.
        let ref_count = paste_items_reference_in_engine(&mut engine, &copied);
        assert_eq!(ref_count, 1);
        assert_eq!(engine.collection.sources.len(), 1);
        assert_eq!(engine.get_scene(scene_id).unwrap().items.len(), 2);
        let pasted_ref = &engine.get_scene(scene_id).unwrap().items[1];
        assert_eq!(pasted_ref.source_id, orig_source_id);
        assert_eq!(pasted_ref.transform.pos, Vec2::new(120.0, 80.0));
        assert!(pasted_ref.selected);

        // 2. Paste (Duplicate) creates a distinct SourceRecord with cloned filters and fresh FilterId.
        let (dup_count, new_sources) = paste_items_duplicate_in_engine(&mut engine, &copied);
        assert_eq!(dup_count, 1);
        assert_eq!(new_sources.len(), 1);
        let dup_src_id = new_sources[0];
        assert_ne!(dup_src_id, orig_source_id);
        assert_eq!(engine.collection.sources.len(), 2);
        let dup_src = engine.get_source(dup_src_id).unwrap();
        assert_eq!(dup_src.name, "Color 2");
        assert_eq!(dup_src.filters.len(), 1);
        assert_eq!(dup_src.filters[0].name, "Boost");
        assert_ne!(
            dup_src.filters[0].id,
            engine.get_source(orig_source_id).unwrap().filters[0].id
        );

        // 3. DO_NOT_DUPLICATE source falls back to reference paste.
        let locked_src = engine
            .create_source(
                "display_capture",
                "Monitor",
                SourceKind::Input,
                SourceCaps::VIDEO | SourceCaps::DO_NOT_DUPLICATE,
            )
            .unwrap();
        let locked_item_id = engine.add_source_to_scene(scene_id, locked_src).unwrap();
        let locked_copy = vec![
            engine
                .get_scene(scene_id)
                .unwrap()
                .get_item(locked_item_id)
                .unwrap()
                .clone(),
        ];
        let (dup2_count, new_sources2) = paste_items_duplicate_in_engine(&mut engine, &locked_copy);
        assert_eq!(dup2_count, 1);
        assert!(new_sources2.is_empty());
    }

    #[test]
    fn clipboard_transform_and_filter_paste_and_delete_selected() {
        let (mut engine, scene_id, item1_id) = engine_with_single_selected_item(640, 360);
        let src1 = engine
            .get_scene(scene_id)
            .unwrap()
            .get_item(item1_id)
            .unwrap()
            .source_id;
        let src2 = engine
            .create_source("color_source", "Color B", SourceKind::Input, SourceCaps::VIDEO)
            .unwrap();
        let item2_id = engine.add_source_to_scene(scene_id, src2).unwrap();

        // Paste transform to unlocked item2, skipping locked item1.
        engine.set_item_locked(scene_id, item1_id, true).unwrap();
        engine.get_scene_mut(scene_id).unwrap().select_item(item1_id, true);
        engine.get_scene_mut(scene_id).unwrap().select_item(item2_id, true);

        let mut tf = Transform2D::default();
        tf.pos = Vec2::new(333.0, 222.0);
        tf.scale = Vec2::new(1.5, 1.5);
        assert_eq!(paste_transform_in_engine(&mut engine, &tf), 1);
        assert_eq!(
            engine.get_scene(scene_id).unwrap().get_item(item1_id).unwrap().transform.pos,
            Vec2::ZERO
        );
        assert_eq!(
            engine.get_scene(scene_id).unwrap().get_item(item2_id).unwrap().transform.pos,
            Vec2::new(333.0, 222.0)
        );

        // Paste filters onto src2 twice -> verifies fresh FilterId and deduplicated names.
        let mut f = FilterRecord::new("color_filter", "Color Correction", false);
        f.settings.set_f64("gamma", 0.5);
        let orig_fid = f.id;
        let (added1, touched1) = paste_filters_in_engine(&mut engine, Some(src2), &[f.clone()]);
        assert_eq!(added1, 1);
        assert_eq!(touched1, vec![src2]);
        let (added2, _) = paste_filters_in_engine(&mut engine, Some(src2), &[f]);
        assert_eq!(added2, 1);
        let src2_filters = &engine.get_source(src2).unwrap().filters;
        assert_eq!(src2_filters.len(), 2);
        assert_ne!(src2_filters[0].id, orig_fid);
        assert_ne!(src2_filters[0].id, src2_filters[1].id);
        assert_eq!(src2_filters[0].name, "Color Correction");
        assert_eq!(src2_filters[1].name, "Color Correction 2");

        // Remove all selected items (both item1 and item2 are selected).
        let _ = src1;
        assert_eq!(remove_selected_items_in_engine(&mut engine), 2);
        assert!(engine.get_scene(scene_id).unwrap().items.is_empty());
    }
}
