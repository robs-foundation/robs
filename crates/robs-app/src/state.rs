//! Transient frontend UI state, dock identifiers, settings tabs, and preview interaction models.
//!
//! All non-persisted editor state (active modals, inline rename buffers, preview zoom/pan/drag
//! state, status bar notifications, and `egui_dock` layout state) lives in [`UiState`] and its
//! companion types defined in this module.

use std::time::{Duration, Instant};

use egui_dock::DockState;
use glam::Vec2;
use robs_core::{
    FilterRecord, HandleKind, SceneId, SceneItem, SceneItemId, SnapGuide, SourceId, Transform2D,
};
use robs_migrate::MigrationReport;

use crate::updater::{DEFAULT_UPDATE_REPO, UpdateManager};

/// Lifetime of transient status bar messages before they automatically expire (matching OBS Studio).
const STATUS_MESSAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Identifiers for the six standard dockable panels in the ROBS Studio workspace.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DockKind {
    /// Scene list and scene management controls.
    Scenes,
    /// Sources list for the active scene.
    Sources,
    /// Multi-source audio faders, volmeters, and mute controls.
    AudioMixer,
    /// Scene transition selector, duration spinner, and quick transitions.
    Transitions,
    /// Streaming, recording, replay buffer, virtual camera, Studio Mode, and Settings buttons.
    Controls,
    /// Live CPU, memory, FPS, frame time, render/encode lag, and output telemetry table.
    Stats,
}

impl DockKind {
    /// All six built-in dock kinds in canonical OBS Studio order.
    pub const ALL: [DockKind; 6] = [
        Self::Scenes,
        Self::Sources,
        Self::AudioMixer,
        Self::Transitions,
        Self::Controls,
        Self::Stats,
    ];

    /// Returns the human-readable title displayed in the dock tab bar and View menu.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Scenes => "Scenes",
            Self::Sources => "Sources",
            Self::AudioMixer => "Audio Mixer",
            Self::Transitions => "Scene Transitions",
            Self::Controls => "Controls",
            Self::Stats => "Stats",
        }
    }
}

/// Category tabs inside the Studio Settings dialog.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    /// General application behavior, confirmations, and snapping preferences.
    #[default]
    General,
    /// Theme, UI density, and font scaling preferences.
    Appearance,
    /// Streaming service, ingest server, and stream key settings.
    Stream,
    /// Simple and Advanced output encoding, recording, and replay buffer settings.
    Output,
    /// Sample rate, channel layout, and global audio meter/monitoring settings.
    Audio,
    /// Base canvas resolution, scaled output resolution, FPS, and downscale filter.
    Video,
    /// Global and per-scene hotkey bindings.
    Hotkeys,
    /// Accessibility and visual contrast options.
    Accessibility,
    /// Color format/space/range, network reconnect/delay, and WebSocket server settings.
    Advanced,
}

impl SettingsTab {
    /// All nine settings tabs in OBS Studio sidebar order.
    pub const ALL: [SettingsTab; 9] = [
        Self::General,
        Self::Appearance,
        Self::Stream,
        Self::Output,
        Self::Audio,
        Self::Video,
        Self::Hotkeys,
        Self::Accessibility,
        Self::Advanced,
    ];

    /// Returns the human-readable sidebar label for this settings tab.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Stream => "Stream",
            Self::Output => "Output",
            Self::Audio => "Audio",
            Self::Video => "Video",
            Self::Hotkeys => "Hotkeys",
            Self::Accessibility => "Accessibility",
            Self::Advanced => "Advanced",
        }
    }
}

/// Viewport scaling policy for the central preview canvas.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PreviewScaleMode {
    /// Automatically fit the canvas inside the available viewport area.
    #[default]
    ScaleToWindow,
    /// Display at 1:1 base canvas pixels with optional pan/zoom.
    Canvas,
    /// Display at 1:1 scaled output pixels with optional pan/zoom.
    Output,
}

/// Active pointer drag operation manipulating a scene item inside the preview canvas.
#[derive(Clone, Debug)]
pub struct PreviewDrag {
    /// Scene item currently being translated, resized, cropped, or rotated.
    pub item_id: SceneItemId,
    /// Active bounding-box manipulation handle, or `None` when dragging the item body.
    pub handle: Option<HandleKind>,
    /// Pointer coordinates in base canvas pixels at the moment the drag began.
    pub start_pointer_canvas: Vec2,
    /// Snapshot of the item's [`Transform2D`] at drag start for delta math and undo.
    pub initial_transform: Transform2D,
    /// Intrinsic `(width, height)` of the dragged source in pixels.
    pub source_size: Vec2,
}

/// Interactive camera, hover, snapping, drag, and marquee selection state for the preview viewport.
#[derive(Clone, Debug, Default)]
pub struct PreviewState {
    /// Discrete zoom step offset (`0` = fit/100%, positive zooms in, negative zooms out).
    pub zoom_level: i32,
    /// Current preview canvas scaling mode.
    pub scale_mode: PreviewScaleMode,
    /// Viewport pan translation offset in logical UI points.
    pub pan_offset: egui::Vec2,
    /// Scene item currently hovered under the preview cursor, if any.
    pub hovered_item: Option<SceneItemId>,
    /// Snap alignment guides computed during the active drag interaction.
    pub active_guides: Vec<SnapGuide>,
    /// Active rotation angle-grid overlay `(center_canvas, angle_deg, snapped)` while rotating.
    pub active_rotation_overlay: Option<(Vec2, f32, bool)>,
    /// Active item body/handle drag operation, if any.
    pub drag: Option<PreviewDrag>,
    /// Screen-space starting point of an active rubber-band marquee selection.
    pub marquee_start: Option<egui::Pos2>,
    /// Current screen-space endpoint of an active rubber-band marquee selection.
    pub marquee_current: Option<egui::Pos2>,
    /// Last computed screen-space rectangle enclosing the rendered canvas texture.
    pub last_canvas_rect: Option<egui::Rect>,
}

/// Live state for the OBS-compatible Output Timer tool (`Tools -> Output Timer`).
#[derive(Clone, Debug)]
pub struct OutputTimerState {
    /// Whether stopping streaming on a timer is enabled.
    pub stream_enabled: bool,
    /// Stream auto-stop duration in seconds.
    pub stream_secs: u32,
    /// Whether stopping recording on a timer is enabled.
    pub record_enabled: bool,
    /// Recording auto-stop duration in seconds.
    pub record_secs: u32,
    /// Automatically start the stream timer whenever streaming begins.
    pub auto_start_stream: bool,
    /// Automatically start the recording timer whenever recording begins.
    pub auto_start_record: bool,
    /// Pause the recording countdown whenever recording is paused.
    pub pause_with_record: bool,
    /// Active countdown seconds remaining for streaming (`None` when stopped).
    pub stream_remaining_secs: Option<f64>,
    /// Active countdown seconds remaining for recording (`None` when stopped).
    pub record_remaining_secs: Option<f64>,
}

impl Default for OutputTimerState {
    fn default() -> Self {
        Self {
            stream_enabled: false,
            stream_secs: 0,
            record_enabled: false,
            record_secs: 0,
            auto_start_stream: false,
            auto_start_record: false,
            pause_with_record: true,
            stream_remaining_secs: None,
            record_remaining_secs: None,
        }
    }
}

/// Live state for the OBS-compatible Automatic Scene Switcher tool.
#[derive(Clone, Debug)]
pub struct AutoSceneSwitcherState {
    /// Whether automatic window-title scene switching is currently active.
    pub active: bool,
    /// Poll interval in milliseconds (default `300`).
    pub check_interval_ms: u32,
    /// Ordered list of `(window_title_pattern, target_scene_name)` rules.
    pub rules: Vec<(String, String)>,
    /// Optional fallback scene when no rule matches.
    pub default_scene: Option<String>,
    /// Most recently observed active window title.
    pub last_matched_title: String,
    /// Accumulated seconds since last poll.
    pub poll_accum_secs: f32,
}

impl Default for AutoSceneSwitcherState {
    fn default() -> Self {
        Self {
            active: false,
            check_interval_ms: 300,
            rules: Vec::new(),
            default_scene: None,
            last_matched_title: String::new(),
            poll_accum_secs: 0.0,
        }
    }
}

/// Top-level transient UI state shared across docks, menus, preview, and modal dialogs.
pub struct UiState {
    /// `egui_dock` tree describing the position and visibility of all docks.
    pub dock_state: DockState<DockKind>,
    /// Preview viewport zoom, pan, hover, drag, and marquee state.
    pub preview: PreviewState,
    /// Whether the Settings dialog is open.
    pub show_settings: bool,
    /// Currently selected tab in the Settings dialog.
    pub settings_tab: SettingsTab,
    /// Source currently open in the Properties modal dialog, if any.
    pub properties_source: Option<SourceId>,
    /// Source currently open in the Filters modal dialog, if any.
    pub filters_source: Option<SourceId>,
    /// Whether the Advanced Audio Properties dialog is open.
    pub show_adv_audio: bool,
    /// Whether the Edit Transform dialog is open for the selected scene item.
    pub show_transform_dialog: bool,
    /// Whether the OBS Studio Migration / Import dialog is open.
    pub show_obs_import: bool,
    /// Whether the About ROBS Studio dialog is open.
    pub show_about: bool,
    /// Whether the ROBS Studio Updates dialog is open.
    pub show_updater: bool,
    /// Non-blocking GitHub Releases auto-updater controller and live status.
    pub updater: UpdateManager,
    /// Active "Create/Select Source" modal storing the pending source `type_id`.
    pub add_source_modal: Option<String>,
    /// Editable name buffer used inside the Add Source modal.
    pub add_source_name_buf: String,
    /// Active inline scene rename target `(scene_id, draft_name)`.
    pub rename_scene_target: Option<(SceneId, String)>,
    /// Active inline scene-item rename target `(item_id, draft_name)`.
    pub rename_item_target: Option<(SceneItemId, String)>,
    /// Latest transient status bar message paired with the instant it was posted.
    pub status_message: Option<(String, Instant)>,
    /// Whether sources marked `hidden_in_mixer` are revealed in the Audio Mixer dock.
    pub show_hidden_mixer_sources: bool,
    /// Custom filesystem path text buffer inside the OBS Studio Import dialog.
    pub obs_import_custom_path: String,
    /// Most recent OBS migration report displayed in the import summary dialog.
    pub last_migration_report: Option<MigrationReport>,
    /// Search/filter query string inside the Hotkeys settings tab.
    pub hotkey_filter: String,
    /// Currently selected filter row index inside the Filters dialog.
    pub filter_selected_idx: usize,
    /// Whether the Advanced Audio Properties dialog filters to active-scene sources only.
    pub adv_audio_active_only: bool,
    /// Whether the Advanced Audio Properties dialog displays volume in percent instead of dB.
    pub adv_audio_percent_mode: bool,
    /// Whether the application window is currently in fullscreen mode.
    pub fullscreen: bool,
    /// Quick-transition buttons shown in Studio Mode as `(label, type_id, duration_ms)`.
    pub quick_transitions: Vec<(String, String, u32)>,
    /// Whether Studio Mode swaps Preview and Program scenes after a transition finishes.
    pub studio_swap_scenes: bool,
    /// Clipboard buffer holding copied [`SceneItem`]s for Copy/Paste (Reference or Duplicate).
    pub copied_items: Vec<SceneItem>,
    /// Clipboard buffer holding a copied [`Transform2D`] for Copy/Paste Transform.
    pub copied_transform: Option<Transform2D>,
    /// Clipboard buffer holding copied [`FilterRecord`]s for Copy/Paste Filters.
    pub copied_filters: Vec<FilterRecord>,
    /// Whether the Remux Recordings dialog (`File -> Remux Recordings`) is open.
    pub show_remux: bool,
    /// Whether the Clip Compressor dialog (`Tools -> Compress Clip to Target Size...`) is open.
    pub show_clip_compressor: bool,
    /// Whether the Output Timer tool dialog (`Tools -> Output Timer`) is open.
    pub show_output_timer: bool,
    /// Whether the Auto-Configuration Wizard dialog (`Tools -> Auto-Configuration Wizard`) is open.
    pub show_auto_config: bool,
    /// Whether the Automatic Scene Switcher dialog (`Tools -> Automatic Scene Switcher`) is open.
    pub show_scene_switcher: bool,
    /// Whether the Missing Files dialog is open.
    pub show_missing_files: bool,
    /// Whether the Multiview window (`View -> Multiview`) is open.
    pub show_multiview: bool,
    /// Whether the Log Viewer dialog (`Help -> Log Files`) is open.
    pub show_log_viewer: bool,
    /// Live state and countdowns for the Output Timer tool.
    pub output_timer: OutputTimerState,
    /// Live rules and polling state for the Automatic Scene Switcher tool.
    pub scene_switcher: AutoSceneSwitcherState,
}

impl UiState {
    /// Creates a new [`UiState`] wrapping `dock_state` with default dialog flags and
    /// standard OBS quick-transition presets (`Cut` 0 ms, `Fade` 300 ms, `Fade to Color` 300 ms).
    #[must_use]
    pub fn new(dock_state: DockState<DockKind>) -> Self {
        Self {
            dock_state,
            preview: PreviewState::default(),
            show_settings: false,
            settings_tab: SettingsTab::default(),
            properties_source: None,
            filters_source: None,
            show_adv_audio: false,
            show_transform_dialog: false,
            show_obs_import: false,
            show_about: false,
            show_updater: false,
            updater: UpdateManager::new(DEFAULT_UPDATE_REPO),
            add_source_modal: None,
            add_source_name_buf: String::new(),
            rename_scene_target: None,
            rename_item_target: None,
            status_message: None,
            show_hidden_mixer_sources: false,
            obs_import_custom_path: String::new(),
            last_migration_report: None,
            hotkey_filter: String::new(),
            filter_selected_idx: 0,
            adv_audio_active_only: false,
            adv_audio_percent_mode: false,
            fullscreen: false,
            quick_transitions: vec![
                ("Cut".to_owned(), "cut_transition".to_owned(), 0),
                ("Fade".to_owned(), "fade_transition".to_owned(), 300),
                (
                    "Fade to Color".to_owned(),
                    "fade_to_color_transition".to_owned(),
                    300,
                ),
            ],
            studio_swap_scenes: true,
            copied_items: Vec::new(),
            copied_transform: None,
            copied_filters: Vec::new(),
            show_remux: false,
            show_clip_compressor: false,
            show_output_timer: false,
            show_auto_config: false,
            show_scene_switcher: false,
            show_missing_files: false,
            show_multiview: false,
            show_log_viewer: false,
            output_timer: OutputTimerState::default(),
            scene_switcher: AutoSceneSwitcherState::default(),
        }
    }

    /// Posts a transient notification message to the bottom status bar for 10 seconds.
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), Instant::now()));
    }

    /// Returns the currently active status bar message if it was posted within the last 10 seconds.
    #[must_use]
    pub fn current_status_text(&self) -> Option<&str> {
        let (msg, posted_at) = self.status_message.as_ref()?;
        if posted_at.elapsed() < STATUS_MESSAGE_TIMEOUT {
            Some(msg.as_str())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_kind_all_and_titles() {
        assert_eq!(DockKind::ALL.len(), 6);
        let titles: Vec<&str> = DockKind::ALL.iter().map(|d| d.title()).collect();
        assert_eq!(
            titles,
            vec![
                "Scenes",
                "Sources",
                "Audio Mixer",
                "Scene Transitions",
                "Controls",
                "Stats",
            ]
        );
    }

    #[test]
    fn settings_tab_all_and_labels() {
        assert_eq!(SettingsTab::default(), SettingsTab::General);
        assert_eq!(SettingsTab::ALL.len(), 9);
        let labels: Vec<&str> = SettingsTab::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(
            labels,
            vec![
                "General",
                "Appearance",
                "Stream",
                "Output",
                "Audio",
                "Video",
                "Hotkeys",
                "Accessibility",
                "Advanced",
            ]
        );
    }

    #[test]
    fn ui_state_defaults_and_status_timeout() {
        let dock_state = DockState::new(vec![DockKind::Scenes, DockKind::Sources]);
        let mut ui = UiState::new(dock_state);

        assert!(ui.studio_swap_scenes);
        assert_eq!(ui.quick_transitions.len(), 3);
        assert_eq!(ui.quick_transitions[0].0, "Cut");
        assert_eq!(ui.quick_transitions[0].2, 0);
        assert_eq!(ui.quick_transitions[1].0, "Fade");
        assert_eq!(ui.quick_transitions[1].2, 300);
        assert_eq!(ui.quick_transitions[2].0, "Fade to Color");
        assert_eq!(ui.quick_transitions[2].2, 300);
        assert_eq!(ui.preview.scale_mode, PreviewScaleMode::ScaleToWindow);
        assert!(ui.current_status_text().is_none());

        ui.set_status("Recording started");
        assert_eq!(ui.current_status_text(), Some("Recording started"));

        // Simulate a message posted 11 seconds ago -> expired.
        ui.status_message = Some((
            "Stale message".to_owned(),
            Instant::now()
                .checked_sub(Duration::from_secs(11))
                .expect("instant subtraction"),
        ));
        assert!(ui.current_status_text().is_none());

        // Verify clipboard and tool state defaults.
        assert!(ui.copied_items.is_empty());
        assert!(ui.copied_transform.is_none());
        assert!(ui.copied_filters.is_empty());
        assert!(!ui.show_remux);
        assert!(!ui.show_clip_compressor);
        assert!(!ui.show_output_timer);
        assert!(!ui.show_auto_config);
        assert!(!ui.show_scene_switcher);
        assert!(!ui.show_missing_files);
        assert!(!ui.show_multiview);
        assert!(!ui.show_log_viewer);
        assert!(!ui.output_timer.stream_enabled);
        assert!(!ui.output_timer.record_enabled);
        assert!(ui.output_timer.pause_with_record);
        assert!(ui.output_timer.stream_remaining_secs.is_none());
        assert!(ui.output_timer.record_remaining_secs.is_none());
        assert!(!ui.scene_switcher.active);
        assert_eq!(ui.scene_switcher.check_interval_ms, 300);
        assert!(ui.scene_switcher.rules.is_empty());
        assert!(ui.scene_switcher.default_scene.is_none());
        assert!(ui.scene_switcher.last_matched_title.is_empty());
        assert_eq!(ui.scene_switcher.poll_accum_secs, 0.0);
    }
}
