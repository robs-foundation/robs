//! `egui_dock` layout construction and [`egui_dock::TabViewer`] dispatcher for all ROBS Studio docks.
//!
//! By default, ROBS mirrors OBS Studio's classic bottom dock row beneath the central Preview canvas:
//!
//! `Scenes (18%) | Sources (20%) | Audio Mixer (34%) | Scene Transitions (14%) | Controls (14%)`
//!
//! Additional docks such as [`DockKind::Stats`] can be toggled on demand from the `Docks` menu.

pub mod controls;
pub mod mixer;
pub mod scenes;
pub mod sources;
pub mod stats;
pub mod transitions;

use egui_dock::{DockState, NodeIndex, TabViewer};

use crate::runtime::StudioRuntime;
use crate::state::{DockKind, UiState};

/// Default proportional horizontal weights for the 5 docks in OBS Studio's classic bottom row.
///
/// The weights sum to `1.0`:
/// - `Scenes`: `0.18`
/// - `Sources`: `0.20`
/// - `AudioMixer`: `0.34`
/// - `Transitions`: `0.14`
/// - `Controls`: `0.14`
pub const DEFAULT_BOTTOM_DOCK_WEIGHTS: [(DockKind, f32); 5] = [
    (DockKind::Scenes, 0.18),
    (DockKind::Sources, 0.20),
    (DockKind::AudioMixer, 0.34),
    (DockKind::Transitions, 0.14),
    (DockKind::Controls, 0.14),
];

/// Maps a canonical dock identifier string to its corresponding [`DockKind`].
///
/// Recognized keys:
/// - `"scenes"` -> [`DockKind::Scenes`]
/// - `"sources"` -> [`DockKind::Sources`]
/// - `"mixer"` -> [`DockKind::AudioMixer`]
/// - `"transitions"` -> [`DockKind::Transitions`]
/// - `"controls"` -> [`DockKind::Controls`]
/// - `"stats"` -> [`DockKind::Stats`]
#[must_use]
pub fn dock_kind_from_key(key: &str) -> Option<DockKind> {
    match key {
        "scenes" => Some(DockKind::Scenes),
        "sources" => Some(DockKind::Sources),
        "mixer" => Some(DockKind::AudioMixer),
        "transitions" => Some(DockKind::Transitions),
        "controls" => Some(DockKind::Controls),
        "stats" => Some(DockKind::Stats),
        _ => None,
    }
}

/// Renders the contents of a single ROBS Studio dock panel identified by `kind`.
pub fn render_dock_by_kind(
    ui: &mut egui::Ui,
    kind: DockKind,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    match kind {
        DockKind::Scenes => scenes::render(ui, runtime, ui_state),
        DockKind::Sources => sources::render(ui, runtime, ui_state),
        DockKind::AudioMixer => mixer::render(ui, runtime, ui_state),
        DockKind::Transitions => transitions::render(ui, runtime, ui_state),
        DockKind::Controls => controls::render(ui, runtime, ui_state),
        DockKind::Stats => stats::render(ui, runtime, ui_state),
    }
}

/// Builds OBS Studio's classic bottom dock row layout:
/// `Scenes | Sources | AudioMixer | Transitions | Controls`.
///
/// Each column is proportionally split to match OBS's ergonomic defaults
/// (`18% / 20% / 34% / 14% / 14%`). [`DockKind::Stats`] is intentionally omitted
/// from the initial layout so users can toggle it on demand without cluttering the
/// primary workspace.
#[must_use]
pub fn default_dock_state() -> DockState<DockKind> {
    let w_scenes = DEFAULT_BOTTOM_DOCK_WEIGHTS[0].1;
    let w_sources = DEFAULT_BOTTOM_DOCK_WEIGHTS[1].1;
    let w_mixer = DEFAULT_BOTTOM_DOCK_WEIGHTS[2].1;
    let w_transitions = DEFAULT_BOTTOM_DOCK_WEIGHTS[3].1;

    let mut dock_state = DockState::new(vec![DockKind::Scenes]);
    let surface = dock_state.main_surface_mut();

    // Split 1: Scenes (18%) | remaining (82%)
    let [_scenes_node, rest_after_scenes] =
        surface.split_right(NodeIndex::root(), w_scenes, vec![DockKind::Sources]);

    // Split 2: Sources (20% of total = 20/82 of remaining) | remaining (62%)
    let rem_after_scenes = 1.0 - w_scenes;
    let [_sources_node, rest_after_sources] = surface.split_right(
        rest_after_scenes,
        w_sources / rem_after_scenes,
        vec![DockKind::AudioMixer],
    );

    // Split 3: AudioMixer (34% of total = 34/62 of remaining) | remaining (28%)
    let rem_after_sources = rem_after_scenes - w_sources;
    let [_mixer_node, rest_after_mixer] = surface.split_right(
        rest_after_sources,
        w_mixer / rem_after_sources,
        vec![DockKind::Transitions],
    );

    // Split 4: Transitions (14% of total = 14/28 = 50% of remaining) | Controls (14%)
    let rem_after_mixer = rem_after_sources - w_mixer;
    let [_transitions_node, _controls_node] = surface.split_right(
        rest_after_mixer,
        w_transitions / rem_after_mixer,
        vec![DockKind::Controls],
    );

    dock_state
}

/// [`egui_dock::TabViewer`] implementation rendering each ROBS Studio dock panel.
pub struct RobsDockViewer<'a> {
    /// Live Studio runtime providing access to the engine, audio mixer, and outputs.
    pub runtime: &'a mut StudioRuntime,
    /// Shared transient UI state (selection, hover, inline rename, open dialogs).
    pub ui_state: &'a mut UiState,
}

impl TabViewer for RobsDockViewer<'_> {
    type Tab = DockKind;

    fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
        let stable_key = match tab {
            DockKind::Scenes => "scenes",
            DockKind::Sources => "sources",
            DockKind::AudioMixer => "mixer",
            DockKind::Transitions => "transitions",
            DockKind::Controls => "controls",
            DockKind::Stats => "stats",
        };
        egui::Id::unique(stable_key)
    }

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        let lang = crate::i18n::UiLanguage::from_code(&self.runtime.engine.read().global.language);
        crate::i18n::tr(lang, tab.title()).into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Self::Tab) {
        render_dock_by_kind(ui, *tab, self.runtime, self.ui_state);
    }

    fn is_closeable(&self, _tab: &Self::Tab) -> bool {
        !self.runtime.engine.read().global.ui.docks_locked
    }

    fn scroll_bars(&self, _tab: &Self::Tab) -> [bool; 2] {
        [false, false]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dock_state_contains_all_five_obs_docks() {
        let dock_state = default_dock_state();
        let main = dock_state.main_surface();

        assert_eq!(main.num_tabs(), 5);

        let tabs: Vec<DockKind> = main.tabs().copied().collect();
        assert!(tabs.contains(&DockKind::Scenes));
        assert!(tabs.contains(&DockKind::Sources));
        assert!(tabs.contains(&DockKind::AudioMixer));
        assert!(tabs.contains(&DockKind::Transitions));
        assert!(tabs.contains(&DockKind::Controls));
        assert!(
            !tabs.contains(&DockKind::Stats),
            "Stats dock should be toggleable on demand rather than open by default"
        );
    }

    #[test]
    fn default_dock_weights_sum_to_unity_and_create_five_leaves() {
        let sum: f32 = DEFAULT_BOTTOM_DOCK_WEIGHTS.iter().map(|(_, w)| *w).sum();
        assert!(
            (sum - 1.0).abs() < 1e-6,
            "default dock weights must sum to 1.0, got {sum}"
        );

        let dock_state = default_dock_state();
        let leaf_count = dock_state
            .main_surface()
            .iter()
            .filter(|node| node.is_leaf())
            .count();
        assert_eq!(
            leaf_count, 5,
            "classic OBS bottom row must place each of the 5 docks in its own leaf column"
        );
    }

    #[test]
    fn dock_kind_from_key_maps_all_six_docks_and_rejects_unknown() {
        assert_eq!(dock_kind_from_key("scenes"), Some(DockKind::Scenes));
        assert_eq!(dock_kind_from_key("sources"), Some(DockKind::Sources));
        assert_eq!(dock_kind_from_key("mixer"), Some(DockKind::AudioMixer));
        assert_eq!(
            dock_kind_from_key("transitions"),
            Some(DockKind::Transitions)
        );
        assert_eq!(dock_kind_from_key("controls"), Some(DockKind::Controls));
        assert_eq!(dock_kind_from_key("stats"), Some(DockKind::Stats));
        assert_eq!(dock_kind_from_key("unknown"), None);
        assert_eq!(dock_kind_from_key(""), None);
    }
}
