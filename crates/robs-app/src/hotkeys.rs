//! OS-wide and in-app OBS-compatible hotkey polling and action dispatcher.
//!
//! [`HotkeyDispatcher`] monitors all bindings registered in
//! `StudioEngine::profile.hotkeys`, honoring [`HotkeyFocusType`] focus policies,
//! rising-edge and falling-edge transitions (preventing OS key-repeat flooding
//! while enabling hold-to-mute / push-to-talk), and OBS Studio's atomic
//! same-key toggle semantics (so binding the same key to both `StartRecording`
//! and `StopRecording`, or `PauseRecording` and `UnpauseRecording`, cleanly
//! toggles state on each keypress without cancelling itself on the same frame).
//!
//! On Windows, live global key state is polled via `user32!GetAsyncKeyState`
//! and foreground ownership via `user32!GetForegroundWindow` /
//! `GetWindowThreadProcessId`, allowing hotkeys such as `NumpadAdd` and
//! `NumpadSubtract` to work globally even while full-screen games or other
//! windows hold focus. On non-Windows platforms, polling falls back cleanly to
//! `egui::Context` keyboard state.

use std::collections::{HashMap, HashSet};

use robs_core::{
    HotkeyAction, HotkeyBinding, HotkeyFocusType, KeyModifiers, SceneId, SceneItemId, SourceId,
};

use crate::runtime::StudioRuntime;
use crate::state::{SettingsTab, UiState};

/// Windows Virtual-Key code for Shift (`VK_SHIFT`).
#[cfg(target_os = "windows")]
const VK_SHIFT: u16 = 0x10;
/// Windows Virtual-Key code for Control (`VK_CONTROL`).
#[cfg(target_os = "windows")]
const VK_CONTROL: u16 = 0x11;
/// Windows Virtual-Key code for Alt (`VK_MENU`).
#[cfg(target_os = "windows")]
const VK_MENU: u16 = 0x12;
/// Windows Virtual-Key code for Left Windows key (`VK_LWIN`).
#[cfg(target_os = "windows")]
const VK_LWIN: u16 = 0x5B;
/// Windows Virtual-Key code for Right Windows key (`VK_RWIN`).
#[cfg(target_os = "windows")]
const VK_RWIN: u16 = 0x5C;

/// Snapshot of live [`robs_core::StudioEngine`] state captured prior to executing
/// a frame's triggered hotkey actions so paired OBS toggle bindings (e.g.
/// `StartRecording` + `StopRecording` on the same key) evaluate against identical
/// pre-dispatch state and never cancel each other out on a single keypress.
#[derive(Debug, Default)]
struct EngineStateSnapshot {
    was_recording: bool,
    was_paused: bool,
    was_streaming: bool,
    was_replay: bool,
    was_vcam: bool,
    was_studio_mode: bool,
    was_preview_enabled: bool,
    source_muted: HashMap<SourceId, bool>,
    item_visible: HashMap<(SceneId, SceneItemId), bool>,
}

/// Stateful edge-detecting global and in-app OBS hotkey dispatcher.
///
/// Retains the set of active bindings, held primary keys, and modifier mask from
/// the previous poll tick so each physical keypress triggers exactly one rising
/// edge (and one falling edge on release for `PushToMute` / `PushToTalk`).
#[derive(Debug, Default)]
pub struct HotkeyDispatcher {
    /// Binding IDs whose key chord was actively held on the previous poll.
    prev_active_bindings: HashSet<String>,
    /// Canonical uppercase primary key names that were physically down on the previous poll.
    prev_down_keys: HashSet<String>,
    /// Modifier flags active on the previous poll.
    prev_modifiers: KeyModifiers,
}

impl HotkeyDispatcher {
    /// Creates a new [`HotkeyDispatcher`] with empty edge-detection state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Polls live keyboard state (OS-wide on Windows, `egui` input elsewhere) and
    /// dispatches any newly triggered or released hotkey actions against `runtime`
    /// and `ui_state`.
    ///
    /// Automatically suppresses action firing (while still synchronizing tracked
    /// key state) when:
    /// - The Settings dialog is open on the Hotkeys tab (preventing newly recorded
    ///   chords from immediately firing Recording/Streaming),
    /// - ROBS is the foreground window and `egui` wants keyboard input (e.g. an
    ///   active text box or inline rename field), or
    /// - The configured [`HotkeyFocusType`] policy disables hotkeys for the current
    ///   foreground focus state.
    pub fn poll_and_dispatch(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut StudioRuntime,
        ui_state: &mut UiState,
    ) {
        let focus_type = runtime.engine.read().global.hotkey_focus_type;
        let is_foreground = is_robs_foreground(ctx);

        let recording_in_settings =
            ui_state.show_settings && ui_state.settings_tab == SettingsTab::Hotkeys;
        let typing_in_robs = is_foreground && ctx.egui_wants_keyboard_input();
        let blocked_by_focus = match focus_type {
            HotkeyFocusType::NeverDisable => false,
            HotkeyFocusType::DisableInFocus => is_foreground,
            HotkeyFocusType::DisableOutOfFocus => !is_foreground,
        };
        let suppressed = recording_in_settings || typing_in_robs || blocked_by_focus;

        #[cfg(target_os = "windows")]
        {
            let mods = poll_windows_modifiers();
            self.poll_with_state(runtime, ui_state, suppressed, is_windows_key_name_down, mods);
        }

        #[cfg(not(target_os = "windows"))]
        {
            let (down_keys, mods) = poll_egui_keyboard_state(ctx);
            self.poll_with_state(
                runtime,
                ui_state,
                suppressed,
                |key| {
                    key_name_to_egui_key(key)
                        .is_some_and(|ek| down_keys.contains(&ek))
                },
                mods,
            );
        }
    }

    /// Polls Windows global OS-wide hotkeys from the background video thread while ROBS is
    /// unfocused or minimized so hotkeys like `Numpad+` / `Numpad-` work reliably even when
    /// another fullscreen game has focus or ROBS is minimized to the taskbar/tray.
    ///
    /// Returns immediately without polling if ROBS is currently the foreground window (the UI
    /// thread handles foreground hotkeys with full `egui` text-input awareness).
    pub fn poll_background(&mut self, runtime: &mut StudioRuntime) {
        #[cfg(target_os = "windows")]
        {
            if is_robs_foreground_windows() {
                return;
            }
            let focus_type = runtime.engine.read().global.hotkey_focus_type;
            let suppressed = matches!(focus_type, HotkeyFocusType::DisableOutOfFocus);
            let mods = poll_windows_modifiers();
            self.poll_with_optional_state(
                runtime,
                None,
                suppressed,
                is_windows_key_name_down,
                mods,
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = runtime;
        }
    }

    /// Core edge-detection and dispatch driver parameterized by a key-state probe
    /// closure and current modifier snapshot.
    ///
    /// Used both by [`Self::poll_and_dispatch`] and by deterministic cross-platform
    /// unit tests.
    pub(crate) fn poll_with_state<F>(
        &mut self,
        runtime: &mut StudioRuntime,
        ui_state: &mut UiState,
        suppressed: bool,
        is_key_down: F,
        mods_now: KeyModifiers,
    ) where
        F: FnMut(&str) -> bool,
    {
        self.poll_with_optional_state(runtime, Some(ui_state), suppressed, is_key_down, mods_now);
    }

    fn poll_with_optional_state<F>(
        &mut self,
        runtime: &mut StudioRuntime,
        ui_state: Option<&mut UiState>,
        suppressed: bool,
        mut is_key_down: F,
        mods_now: KeyModifiers,
    ) where
        F: FnMut(&str) -> bool,
    {
        // Zero-allocation fast path: when no keys or bindings were held on the previous tick,
        // probe bound keys directly under `engine.read()` without cloning any `HotkeyBinding`s
        // or allocating `HashSet`/`String`s. If zero bound keys are pressed (99.99% of ticks),
        // return immediately with zero heap allocations.
        if self.prev_active_bindings.is_empty() && self.prev_down_keys.is_empty() {
            let any_down = {
                let eng = runtime.engine.read();
                let mut found = false;
                'probe: for b in eng.profile.hotkeys.bindings() {
                    for combo in &b.combos {
                        if !combo.key.trim().is_empty() && is_key_down(&combo.key) {
                            found = true;
                            break 'probe;
                        }
                    }
                }
                found
            };
            if !any_down {
                self.prev_modifiers = mods_now;
                return;
            }
        }

        let bindings: Vec<HotkeyBinding> = {
            let eng = runtime.engine.read();
            eng.profile
                .hotkeys
                .bindings()
                .filter(|b| !b.combos.is_empty())
                .cloned()
                .collect()
        };

        if bindings.is_empty() {
            self.prev_active_bindings.clear();
            self.prev_down_keys.clear();
            self.prev_modifiers = mods_now;
            return;
        }

        // Probe every distinct referenced key name once for this frame.
        let mut current_down_keys: HashSet<String> = HashSet::new();
        for binding in &bindings {
            for combo in &binding.combos {
                let canon = combo.key.trim().to_ascii_uppercase();
                if !canon.is_empty() && !current_down_keys.contains(&canon) && is_key_down(&combo.key)
                {
                    current_down_keys.insert(canon);
                }
            }
        }

        let mods_strictly_reduced = is_strict_modifier_subset(mods_now, self.prev_modifiers);

        let mut next_active_bindings: HashSet<String> = HashSet::new();
        let mut rising_actions: Vec<HotkeyAction> = Vec::new();
        let mut falling_actions: Vec<HotkeyAction> = Vec::new();

        for binding in &bindings {
            let was_active = self.prev_active_bindings.contains(&binding.id);

            let mut any_combo_held = false;
            let mut valid_rising_edge = false;

            for combo in &binding.combos {
                let canon = combo.key.trim().to_ascii_uppercase();
                if canon.is_empty() {
                    continue;
                }
                let primary_down = current_down_keys.contains(&canon);
                if primary_down && combo.modifiers == mods_now {
                    any_combo_held = true;
                    let primary_was_down = self.prev_down_keys.contains(&canon);
                    // Guard against spurious triggers when releasing a modifier (e.g.
                    // releasing Ctrl while still holding F9 should not trigger bare F9).
                    if !(primary_was_down && mods_strictly_reduced) {
                        valid_rising_edge = true;
                    }
                }
            }

            if any_combo_held {
                if was_active || valid_rising_edge {
                    next_active_bindings.insert(binding.id.clone());
                }
                if !was_active && valid_rising_edge && !suppressed {
                    rising_actions.push(binding.action.clone());
                }
            } else if was_active && !suppressed {
                falling_actions.push(binding.action.clone());
            }
        }

        self.prev_active_bindings = next_active_bindings;
        self.prev_down_keys = current_down_keys;
        self.prev_modifiers = mods_now;

        if suppressed || (rising_actions.is_empty() && falling_actions.is_empty()) {
            return;
        }

        // Snapshot live engine state BEFORE dispatching any action so same-key
        // paired bindings (Start/Stop, Pause/Unpause, Mute/Unmute, Show/Hide)
        // evaluate atomically without cancelling each other on the same frame.
        let snapshot = capture_engine_snapshot(runtime);
        let mut fallback_ui;
        let ui_state = match ui_state {
            Some(state) => state,
            None => {
                fallback_ui = UiState::new(crate::docks::default_dock_state());
                &mut fallback_ui
            }
        };

        for action in &rising_actions {
            dispatch_rising_action(action, &snapshot, runtime, ui_state);
        }

        for action in &falling_actions {
            dispatch_falling_action(action, runtime, ui_state);
        }
    }
}

/// Maps a ROBS, `egui`, or legacy `OBS_KEY_*` key identifier to one or more
/// Windows Virtual-Key (`VK_*`) codes.
///
/// Notably, `"Plus"` / `"Add"` / `"+"` matches both `VK_ADD` (`0x6B`, Numpad `+`)
/// and `VK_OEM_PLUS` (`0xBB`, main keyboard `+/=`), and `"Minus"` / `"Subtract"` /
/// `"-"` matches both `VK_SUBTRACT` (`0x6D`, Numpad `-`) and `VK_OEM_MINUS`
/// (`0xBD`, main keyboard `-/_`) so existing migrated profiles continue working
/// immediately without requiring re-migration.
#[must_use]
pub fn key_name_to_windows_vks(key: &str) -> &'static [u16] {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return &[];
    }

    let stripped = trimmed
        .strip_prefix("OBS_KEY_")
        .or_else(|| trimmed.strip_prefix("obs_key_"))
        .unwrap_or(trimmed);

    match stripped.to_ascii_uppercase().as_str() {
        // Numpad operators & punctuation
        "NUMPADADD" | "NUMPLUS" => &[0x6B],
        "PLUS" | "ADD" | "+" => &[0x6B, 0xBB],
        "NUMPADSUBTRACT" | "NUMMINUS" => &[0x6D],
        "MINUS" | "SUBTRACT" | "-" => &[0x6D, 0xBD],
        "NUMPADMULTIPLY" | "NUMASTERISK" | "MULTIPLY" | "ASTERISK" | "*" => &[0x6A],
        "NUMPADDIVIDE" | "NUMSLASH" | "DIVIDE" | "/" => &[0x6F, 0xBF],
        "NUMPADDECIMAL" | "NUMPERIOD" | "NUMPADCOMMA" | "NUMCOMMA" => &[0x6E],

        // Numpad digits 0..9
        "NUMPAD0" | "NUM0" => &[0x60],
        "NUMPAD1" | "NUM1" => &[0x61],
        "NUMPAD2" | "NUM2" => &[0x62],
        "NUMPAD3" | "NUM3" => &[0x63],
        "NUMPAD4" | "NUM4" => &[0x64],
        "NUMPAD5" | "NUM5" => &[0x65],
        "NUMPAD6" | "NUM6" => &[0x66],
        "NUMPAD7" | "NUM7" => &[0x67],
        "NUMPAD8" | "NUM8" => &[0x68],
        "NUMPAD9" | "NUM9" => &[0x69],

        // Function keys F1..F24
        "F1" => &[0x70],
        "F2" => &[0x71],
        "F3" => &[0x72],
        "F4" => &[0x73],
        "F5" => &[0x74],
        "F6" => &[0x75],
        "F7" => &[0x76],
        "F8" => &[0x77],
        "F9" => &[0x78],
        "F10" => &[0x79],
        "F11" => &[0x7A],
        "F12" => &[0x7B],
        "F13" => &[0x7C],
        "F14" => &[0x7D],
        "F15" => &[0x7E],
        "F16" => &[0x7F],
        "F17" => &[0x80],
        "F18" => &[0x81],
        "F19" => &[0x82],
        "F20" => &[0x83],
        "F21" => &[0x84],
        "F22" => &[0x85],
        "F23" => &[0x86],
        "F24" => &[0x87],

        // Letters A..Z
        "A" => &[0x41],
        "B" => &[0x42],
        "C" => &[0x43],
        "D" => &[0x44],
        "E" => &[0x45],
        "F" => &[0x46],
        "G" => &[0x47],
        "H" => &[0x48],
        "I" => &[0x49],
        "J" => &[0x4A],
        "K" => &[0x4B],
        "L" => &[0x4C],
        "M" => &[0x4D],
        "N" => &[0x4E],
        "O" => &[0x4F],
        "P" => &[0x50],
        "Q" => &[0x51],
        "R" => &[0x52],
        "S" => &[0x53],
        "T" => &[0x54],
        "U" => &[0x55],
        "V" => &[0x56],
        "W" => &[0x57],
        "X" => &[0x58],
        "Y" => &[0x59],
        "Z" => &[0x5A],

        // Top-row digits 0..9
        "0" => &[0x30],
        "1" => &[0x31],
        "2" => &[0x32],
        "3" => &[0x33],
        "4" => &[0x34],
        "5" => &[0x35],
        "6" => &[0x36],
        "7" => &[0x37],
        "8" => &[0x38],
        "9" => &[0x39],

        // Whitespace, editing & navigation keys
        "SPACE" => &[0x20],
        "ENTER" | "RETURN" | "NUMPADENTER" | "NUMENTER" => &[0x0D],
        "ESCAPE" | "ESC" => &[0x1B],
        "TAB" => &[0x09],
        "BACKSPACE" | "BACK" => &[0x08],
        "INSERT" | "INS" => &[0x2D],
        "DELETE" | "DEL" => &[0x2E],
        "HOME" => &[0x24],
        "END" => &[0x23],
        "PAGEUP" | "PGUP" => &[0x21],
        "PAGEDOWN" | "PGDOWN" | "PGDN" => &[0x22],
        "ARROWUP" | "UP" => &[0x26],
        "ARROWDOWN" | "DOWN" => &[0x28],
        "ARROWLEFT" | "LEFT" => &[0x25],
        "ARROWRIGHT" | "RIGHT" => &[0x27],

        // System / lock keys
        "PAUSE" | "BREAK" => &[0x13],
        "PRINTSCREEN" | "PRINT" | "PRTSC" | "SNAPSHOT" => &[0x2C],
        "SCROLLLOCK" | "SCROLL" => &[0x91],
        "CAPSLOCK" | "CAPITAL" => &[0x14],
        "NUMLOCK" => &[0x90],
        "CLEAR" => &[0x0C],
        "MENU" | "APPS" => &[0x5D],

        // OEM punctuation keys
        "SEMICOLON" | "COLON" | ";" | ":" => &[0xBA],
        "EQUALS" | "EQUAL" | "=" => &[0xBB],
        "COMMA" | "," => &[0xBC],
        "PERIOD" | "DOT" | "." => &[0xBE],
        "SLASH" | "QUESTIONMARK" | "?" => &[0xBF],
        "BACKTICK" | "GRAVE" | "TILDE" | "ASCIITILDE" | "QUOTELEFT" | "BACKQUOTE" | "`" | "~" => {
            &[0xC0]
        }
        "OPENBRACKET" | "BRACKETLEFT" | "OPENCURLYBRACKET" | "[" | "{" => &[0xDB],
        "BACKSLASH" | "PIPE" | "\\" | "|" => &[0xDC],
        "CLOSEBRACKET" | "BRACKETRIGHT" | "CLOSECURLYBRACKET" | "]" | "}" => &[0xDD],
        "QUOTE" | "APOSTROPHE" | "'" | "\"" => &[0xDE],
        "OEM102" | "LESS" | "GREATER" => &[0xE2],

        // Media keys
        "MEDIAPLAYPAUSE" => &[0xB3],
        "MEDIASTOP" => &[0xB2],
        "MEDIANEXTTRACK" => &[0xB0],
        "MEDIAPREVTRACK" => &[0xB1],
        "VOLUMEMUTE" => &[0xAD],
        "VOLUMEDOWN" => &[0xAE],
        "VOLUMEUP" => &[0xAF],

        // Auxiliary mouse buttons (supported by OBS hotkeys)
        "MOUSE3" | "MOUSEMIDDLE" => &[0x04],
        "MOUSE4" | "MOUSEX1" => &[0x05],
        "MOUSE5" | "MOUSEX2" => &[0x06],

        _ => &[],
    }
}

/// Returns `true` if `current` has strictly fewer active modifier keys than `previous`
/// (i.e. `current` is a proper subset of `previous`).
const fn is_strict_modifier_subset(current: KeyModifiers, previous: KeyModifiers) -> bool {
    let subset = (!current.ctrl || previous.ctrl)
        && (!current.alt || previous.alt)
        && (!current.shift || previous.shift)
        && (!current.meta || previous.meta);
    let equal = current.ctrl == previous.ctrl
        && current.alt == previous.alt
        && current.shift == previous.shift
        && current.meta == previous.meta;
    subset && !equal
}

/// Captures an atomic pre-dispatch snapshot of output, Studio Mode, source mute,
/// and scene item visibility flags from `runtime.engine`.
fn capture_engine_snapshot(runtime: &StudioRuntime) -> EngineStateSnapshot {
    let eng = runtime.engine.read();
    let mut source_muted = HashMap::with_capacity(eng.collection.sources.len());
    for src in &eng.collection.sources {
        source_muted.insert(src.id, src.audio.muted);
    }

    let mut item_visible = HashMap::new();
    for scene in &eng.collection.scenes {
        for item in &scene.items {
            item_visible.insert((scene.id, item.id), item.visible);
            if let Some(children) = &item.group_children {
                for child in children {
                    item_visible.insert((scene.id, child.id), child.visible);
                }
            }
        }
    }

    EngineStateSnapshot {
        was_recording: eng.recording,
        was_paused: eng.recording_paused,
        was_streaming: eng.streaming,
        was_replay: eng.replay_buffer_active,
        was_vcam: eng.virtual_cam_active,
        was_studio_mode: eng.global.ui.studio_mode,
        was_preview_enabled: eng.global.ui.preview_enabled,
        source_muted,
        item_visible,
    }
}

/// Dispatches a single rising-edge [`HotkeyAction`] against `runtime` and `ui_state`
/// using the pre-dispatch [`EngineStateSnapshot`] to guarantee OBS toggle semantics.
fn dispatch_rising_action(
    action: &HotkeyAction,
    snap: &EngineStateSnapshot,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) {
    match action {
        HotkeyAction::StartRecording => {
            if !snap.was_recording && !runtime.engine.read().recording {
                match runtime.start_recording() {
                    Ok(path) => {
                        ui_state.set_status(format!("Recording started: {}", path.display()));
                    }
                    Err(err) => {
                        ui_state.set_status(format!("Failed to start recording: {err}"));
                    }
                }
            }
        }
        HotkeyAction::StopRecording => {
            if snap.was_recording && runtime.engine.read().recording {
                match runtime.stop_recording() {
                    Ok(summary) => ui_state.set_status(summary),
                    Err(err) => {
                        ui_state.set_status(format!("Failed to stop recording: {err}"));
                    }
                }
            }
        }
        HotkeyAction::PauseRecording => {
            if snap.was_recording && !snap.was_paused {
                let can_pause = {
                    let eng = runtime.engine.read();
                    eng.recording && !eng.recording_paused
                };
                if can_pause {
                    runtime.toggle_pause_recording();
                    ui_state.set_status("Recording paused");
                }
            }
        }
        HotkeyAction::UnpauseRecording => {
            if snap.was_recording && snap.was_paused {
                let can_unpause = {
                    let eng = runtime.engine.read();
                    eng.recording && eng.recording_paused
                };
                if can_unpause {
                    runtime.toggle_pause_recording();
                    ui_state.set_status("Recording resumed");
                }
            }
        }
        HotkeyAction::TogglePauseRecording => {
            if snap.was_recording && runtime.engine.read().recording {
                runtime.toggle_pause_recording();
                let now_paused = runtime.engine.read().recording_paused;
                ui_state.set_status(if now_paused {
                    "Recording paused"
                } else {
                    "Recording resumed"
                });
            }
        }
        HotkeyAction::StartStreaming => {
            if !snap.was_streaming && !runtime.engine.read().streaming {
                match runtime.start_streaming() {
                    Ok(()) => ui_state.set_status("Streaming started"),
                    Err(err) => ui_state.set_status(format!("Failed to start streaming: {err}")),
                }
            }
        }
        HotkeyAction::StopStreaming => {
            if snap.was_streaming && runtime.engine.read().streaming {
                runtime.stop_streaming();
                ui_state.set_status("Streaming stopped");
            }
        }
        HotkeyAction::SaveReplayBuffer => {
            if snap.was_replay && runtime.engine.read().replay_buffer_active {
                match runtime.save_replay_buffer() {
                    Ok(path) => {
                        let fname = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("replay.mp4");
                        if runtime.is_finalizing_recording() {
                            ui_state.set_status(format!("Saving replay clip: {fname}..."));
                        } else {
                            ui_state.set_status(format!("Replay saved: {}", path.display()));
                        }
                    }
                    Err(err) => ui_state.set_status(format!("Failed to save replay: {err}")),
                }
            }
        }
        HotkeyAction::ToggleStudioMode => {
            let next_enabled = !snap.was_studio_mode;
            runtime.engine.write().set_studio_mode(next_enabled);
            ui_state.set_status(if next_enabled {
                "Studio Mode enabled"
            } else {
                "Studio Mode disabled"
            });
        }
        HotkeyAction::TriggerTransition => {
            trigger_transition_with_swap(runtime, ui_state, None);
        }
        HotkeyAction::TriggerSpecificTransition(tr_id) => {
            trigger_transition_with_swap(runtime, ui_state, Some(*tr_id));
        }
        HotkeyAction::TogglePreview => {
            let next = !snap.was_preview_enabled;
            runtime.engine.write().global.ui.preview_enabled = next;
            ui_state.set_status(if next {
                "Preview enabled"
            } else {
                "Preview disabled"
            });
        }
        HotkeyAction::ScreenshotPreview => match runtime.save_preview_screenshot() {
            Ok(path) => ui_state.set_status(format!("Screenshot saved: {}", path.display())),
            Err(err) => ui_state.set_status(format!("Screenshot failed: {err}")),
        },
        HotkeyAction::ScreenshotSource => {
            let selected_src = {
                let eng = runtime.engine.read();
                eng.active_edit_scene_id()
                    .and_then(|sid| eng.get_scene(sid))
                    .and_then(|scene| scene.items.iter().find(|it| it.selected))
                    .map(|it| it.source_id)
            };
            if let Some(src_id) = selected_src {
                match runtime.save_source_screenshot(src_id) {
                    Ok(path) => {
                        ui_state.set_status(format!("Source screenshot saved: {}", path.display()));
                    }
                    Err(err) => {
                        ui_state.set_status(format!("Source screenshot failed: {err}"));
                    }
                }
            }
        }
        HotkeyAction::SwitchScene(scene_id) => {
            let scene_name = {
                let mut eng = runtime.engine.write();
                let name = eng.get_scene(*scene_id).map(|s| s.name.clone());
                let res = if snap.was_studio_mode {
                    eng.set_preview_scene(*scene_id)
                } else {
                    eng.set_program_scene(*scene_id)
                };
                if res.is_ok() { name } else { None }
            };
            if let Some(name) = scene_name {
                ui_state.set_status(format!("Switched to scene '{name}'"));
            }
        }
        HotkeyAction::ToggleMute(source_id) => {
            let was_muted = snap.source_muted.get(source_id).copied().unwrap_or(false);
            let next_muted = !was_muted;
            let ok = runtime
                .engine
                .write()
                .set_source_muted(*source_id, next_muted)
                .is_ok();
            if ok {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::MuteSource(source_id) => {
            let was_muted = snap.source_muted.get(source_id).copied().unwrap_or(false);
            if !was_muted
                && runtime
                    .engine
                    .write()
                    .set_source_muted(*source_id, true)
                    .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::UnmuteSource(source_id) => {
            let was_muted = snap.source_muted.get(source_id).copied().unwrap_or(false);
            if was_muted
                && runtime
                    .engine
                    .write()
                    .set_source_muted(*source_id, false)
                    .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::PushToMute(source_id) => {
            if runtime
                .engine
                .write()
                .set_source_muted(*source_id, true)
                .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::PushToTalk(source_id) => {
            if runtime
                .engine
                .write()
                .set_source_muted(*source_id, false)
                .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::ToggleItemVisible(scene_id, item_id) => {
            let was_visible = snap
                .item_visible
                .get(&(*scene_id, *item_id))
                .copied()
                .unwrap_or(true);
            let _ = runtime
                .engine
                .write()
                .set_item_visible(*scene_id, *item_id, !was_visible);
        }
        HotkeyAction::ShowSceneItem { scene_id, item_id } => {
            let was_visible = snap
                .item_visible
                .get(&(*scene_id, *item_id))
                .copied()
                .unwrap_or(false);
            if !was_visible {
                let _ = runtime
                    .engine
                    .write()
                    .set_item_visible(*scene_id, *item_id, true);
            }
        }
        HotkeyAction::HideSceneItem { scene_id, item_id } => {
            let was_visible = snap
                .item_visible
                .get(&(*scene_id, *item_id))
                .copied()
                .unwrap_or(false);
            if was_visible {
                let _ = runtime
                    .engine
                    .write()
                    .set_item_visible(*scene_id, *item_id, false);
            }
        }
        HotkeyAction::Custom(cmd) => match cmd.as_str() {
            "studio.start_replay_buffer" | "OBSBasic.StartReplayBuffer" => {
                if !snap.was_replay && !runtime.engine.read().replay_buffer_active {
                    runtime.toggle_replay_buffer();
                    ui_state.set_status("Replay Buffer started");
                }
            }
            "studio.stop_replay_buffer" | "OBSBasic.StopReplayBuffer" => {
                if snap.was_replay && runtime.engine.read().replay_buffer_active {
                    runtime.toggle_replay_buffer();
                    ui_state.set_status("Replay Buffer stopped");
                }
            }
            "studio.start_virtual_cam" | "OBSBasic.StartVirtualCam" => {
                if !snap.was_vcam && !runtime.engine.read().virtual_cam_active {
                    runtime.toggle_virtual_camera();
                    ui_state.set_status("Virtual Camera started");
                }
            }
            "studio.stop_virtual_cam" | "OBSBasic.StopVirtualCam" => {
                if snap.was_vcam && runtime.engine.read().virtual_cam_active {
                    runtime.toggle_virtual_camera();
                    ui_state.set_status("Virtual Camera stopped");
                }
            }
            "OBSBasic.Screenshot" | "studio.screenshot_preview" => {
                match runtime.save_preview_screenshot() {
                    Ok(path) => {
                        ui_state.set_status(format!("Screenshot saved: {}", path.display()));
                    }
                    Err(err) => ui_state.set_status(format!("Screenshot failed: {err}")),
                }
            }
            _ => {}
        },
    }
}

/// Dispatches a falling-edge (key-release) [`HotkeyAction`] for hold-mode bindings
/// (`PushToMute` and `PushToTalk`).
fn dispatch_falling_action(
    action: &HotkeyAction,
    runtime: &mut StudioRuntime,
    _ui_state: &mut UiState,
) {
    match action {
        HotkeyAction::PushToMute(source_id) => {
            if runtime
                .engine
                .write()
                .set_source_muted(*source_id, false)
                .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        HotkeyAction::PushToTalk(source_id) => {
            if runtime
                .engine
                .write()
                .set_source_muted(*source_id, true)
                .is_ok()
            {
                runtime.sync_source_audio(*source_id);
            }
        }
        _ => {}
    }
}

/// Executes a Studio Mode scene transition, optionally selecting `specific_transition`
/// first and honoring `ui_state.studio_swap_scenes`.
fn trigger_transition_with_swap(
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
    specific_transition: Option<robs_core::TransitionId>,
) {
    let transitioned = {
        let mut eng = runtime.engine.write();
        if let Some(tr_id) = specific_transition {
            let _ = eng.set_current_transition(tr_id);
        }
        let prev_program = eng.collection.current_scene;
        let prev_preview = eng.collection.current_preview_scene;
        if eng.trigger_studio_transition().is_ok() {
            if ui_state.studio_swap_scenes && eng.global.ui.studio_mode {
                if let (Some(old_prog), Some(old_prev)) = (prev_program, prev_preview) {
                    if old_prog != old_prev {
                        let _ = eng.set_preview_scene(old_prog);
                    }
                }
            }
            true
        } else {
            false
        }
    };
    if transitioned {
        ui_state.set_status("Transition triggered");
    }
}

/// Returns `true` if a ROBS window is currently the active OS foreground window.
fn is_robs_foreground(ctx: &egui::Context) -> bool {
    #[cfg(target_os = "windows")]
    {
        let _ = ctx;
        is_robs_foreground_windows()
    }
    #[cfg(not(target_os = "windows"))]
    {
        ctx.input(|i| i.viewport().focused.unwrap_or(true))
    }
}

/// Windows FFI check comparing `GetForegroundWindow`'s owning PID against `std::process::id()`.
#[cfg(target_os = "windows")]
fn is_robs_foreground_windows() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut std::ffi::c_void;
        fn GetWindowThreadProcessId(
            h_wnd: *mut std::ffi::c_void,
            lpdw_process_id: *mut u32,
        ) -> u32;
    }

    // SAFETY: `GetForegroundWindow` takes no arguments and returns a handle or null.
    // `GetWindowThreadProcessId` writes the process ID to our stack-allocated `u32`
    // only when `hwnd` is non-null.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
        pid != 0 && pid == std::process::id()
    }
}

/// Polls whether a single Windows Virtual-Key code is currently held down via
/// `user32!GetAsyncKeyState`.
#[cfg(target_os = "windows")]
fn is_windows_vk_down(vk: u16) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(v_key: i32) -> i16;
    }

    // SAFETY: `GetAsyncKeyState` is a pure read-only Win32 query for any virtual-key code.
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    (state as u16 & 0x8000) != 0
}

/// Polls whether any Windows Virtual-Key code mapped to `key` is currently held down.
#[cfg(target_os = "windows")]
fn is_windows_key_name_down(key: &str) -> bool {
    key_name_to_windows_vks(key)
        .iter()
        .any(|&vk| is_windows_vk_down(vk))
}

/// Polls the live OS modifier key flags (`Shift`, `Ctrl`, `Alt`, `Meta`) on Windows.
#[cfg(target_os = "windows")]
fn poll_windows_modifiers() -> KeyModifiers {
    KeyModifiers {
        shift: is_windows_vk_down(VK_SHIFT),
        ctrl: is_windows_vk_down(VK_CONTROL),
        alt: is_windows_vk_down(VK_MENU),
        meta: is_windows_vk_down(VK_LWIN) || is_windows_vk_down(VK_RWIN),
    }
}

/// Collects currently held `egui::Key`s and modifier state on non-Windows platforms.
#[cfg(not(target_os = "windows"))]
fn poll_egui_keyboard_state(ctx: &egui::Context) -> (HashSet<egui::Key>, KeyModifiers) {
    ctx.input(|i| {
        let mods = KeyModifiers {
            shift: i.modifiers.shift,
            ctrl: i.modifiers.ctrl,
            alt: i.modifiers.alt,
            meta: i.modifiers.mac_cmd,
        };
        (i.keys_down.clone(), mods)
    })
}

/// Maps a ROBS or `OBS_KEY_*` key identifier to an [`egui::Key`] for non-Windows fallback.
#[cfg(not(target_os = "windows"))]
fn key_name_to_egui_key(key: &str) -> Option<egui::Key> {
    let trimmed = key.trim();
    let stripped = trimmed
        .strip_prefix("OBS_KEY_")
        .or_else(|| trimmed.strip_prefix("obs_key_"))
        .unwrap_or(trimmed);

    match stripped.to_ascii_uppercase().as_str() {
        "NUMPADADD" | "NUMPLUS" | "PLUS" | "ADD" | "+" => Some(egui::Key::Plus),
        "NUMPADSUBTRACT" | "NUMMINUS" | "MINUS" | "SUBTRACT" | "-" => Some(egui::Key::Minus),
        "NUMPADDIVIDE" | "NUMSLASH" | "DIVIDE" | "SLASH" | "/" => Some(egui::Key::Slash),
        "NUMPADDECIMAL" | "NUMPERIOD" | "PERIOD" | "DOT" | "." => Some(egui::Key::Period),
        "NUMPAD0" | "NUM0" | "0" => Some(egui::Key::Num0),
        "NUMPAD1" | "NUM1" | "1" => Some(egui::Key::Num1),
        "NUMPAD2" | "NUM2" | "2" => Some(egui::Key::Num2),
        "NUMPAD3" | "NUM3" | "3" => Some(egui::Key::Num3),
        "NUMPAD4" | "NUM4" | "4" => Some(egui::Key::Num4),
        "NUMPAD5" | "NUM5" | "5" => Some(egui::Key::Num5),
        "NUMPAD6" | "NUM6" | "6" => Some(egui::Key::Num6),
        "NUMPAD7" | "NUM7" | "7" => Some(egui::Key::Num7),
        "NUMPAD8" | "NUM8" | "8" => Some(egui::Key::Num8),
        "NUMPAD9" | "NUM9" | "9" => Some(egui::Key::Num9),
        "A" => Some(egui::Key::A),
        "B" => Some(egui::Key::B),
        "C" => Some(egui::Key::C),
        "D" => Some(egui::Key::D),
        "E" => Some(egui::Key::E),
        "F" => Some(egui::Key::F),
        "G" => Some(egui::Key::G),
        "H" => Some(egui::Key::H),
        "I" => Some(egui::Key::I),
        "J" => Some(egui::Key::J),
        "K" => Some(egui::Key::K),
        "L" => Some(egui::Key::L),
        "M" => Some(egui::Key::M),
        "N" => Some(egui::Key::N),
        "O" => Some(egui::Key::O),
        "P" => Some(egui::Key::P),
        "Q" => Some(egui::Key::Q),
        "R" => Some(egui::Key::R),
        "S" => Some(egui::Key::S),
        "T" => Some(egui::Key::T),
        "U" => Some(egui::Key::U),
        "V" => Some(egui::Key::V),
        "W" => Some(egui::Key::W),
        "X" => Some(egui::Key::X),
        "Y" => Some(egui::Key::Y),
        "Z" => Some(egui::Key::Z),
        "F1" => Some(egui::Key::F1),
        "F2" => Some(egui::Key::F2),
        "F3" => Some(egui::Key::F3),
        "F4" => Some(egui::Key::F4),
        "F5" => Some(egui::Key::F5),
        "F6" => Some(egui::Key::F6),
        "F7" => Some(egui::Key::F7),
        "F8" => Some(egui::Key::F8),
        "F9" => Some(egui::Key::F9),
        "F10" => Some(egui::Key::F10),
        "F11" => Some(egui::Key::F11),
        "F12" => Some(egui::Key::F12),
        "F13" => Some(egui::Key::F13),
        "F14" => Some(egui::Key::F14),
        "F15" => Some(egui::Key::F15),
        "F16" => Some(egui::Key::F16),
        "F17" => Some(egui::Key::F17),
        "F18" => Some(egui::Key::F18),
        "F19" => Some(egui::Key::F19),
        "F20" => Some(egui::Key::F20),
        "F21" => Some(egui::Key::F21),
        "F22" => Some(egui::Key::F22),
        "F23" => Some(egui::Key::F23),
        "F24" => Some(egui::Key::F24),
        "SPACE" => Some(egui::Key::Space),
        "ENTER" | "RETURN" | "NUMPADENTER" | "NUMENTER" => Some(egui::Key::Enter),
        "ESCAPE" | "ESC" => Some(egui::Key::Escape),
        "TAB" => Some(egui::Key::Tab),
        "BACKSPACE" | "BACK" => Some(egui::Key::Backspace),
        "INSERT" | "INS" => Some(egui::Key::Insert),
        "DELETE" | "DEL" => Some(egui::Key::Delete),
        "HOME" => Some(egui::Key::Home),
        "END" => Some(egui::Key::End),
        "PAGEUP" | "PGUP" => Some(egui::Key::PageUp),
        "PAGEDOWN" | "PGDOWN" | "PGDN" => Some(egui::Key::PageDown),
        "ARROWUP" | "UP" => Some(egui::Key::ArrowUp),
        "ARROWDOWN" | "DOWN" => Some(egui::Key::ArrowDown),
        "ARROWLEFT" | "LEFT" => Some(egui::Key::ArrowLeft),
        "ARROWRIGHT" | "RIGHT" => Some(egui::Key::ArrowRight),
        "SEMICOLON" | ";" => Some(egui::Key::Semicolon),
        "COLON" | ":" => Some(egui::Key::Colon),
        "EQUALS" | "EQUAL" | "=" => Some(egui::Key::Equals),
        "COMMA" | "," => Some(egui::Key::Comma),
        "BACKTICK" | "GRAVE" | "TILDE" | "ASCIITILDE" | "QUOTELEFT" | "`" => {
            Some(egui::Key::Backtick)
        }
        "OPENBRACKET" | "BRACKETLEFT" | "[" => Some(egui::Key::OpenBracket),
        "CLOSEBRACKET" | "BRACKETRIGHT" | "]" => Some(egui::Key::CloseBracket),
        "BACKSLASH" | "\\" => Some(egui::Key::Backslash),
        "QUOTE" | "APOSTROPHE" | "'" => Some(egui::Key::Quote),
        _ => None,
    }
}

/// Helper to bind a single key chord to an action in tests or callers.
#[cfg(test)]
fn register_and_bind(
    runtime: &StudioRuntime,
    id: &str,
    label: &str,
    action: HotkeyAction,
    combo: robs_core::KeyCombination,
) {
    let mut eng = runtime.engine.write();
    if eng.profile.hotkeys.get(id).is_none() {
        eng.profile
            .hotkeys
            .register(HotkeyBinding::new(id, label, action));
    }
    eng.profile.hotkeys.bind(id, combo);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use egui_dock::DockState;
    use robs_core::{KeyCombination, SourceCaps, SourceKind};

    use super::*;
    use crate::state::DockKind;

    fn test_runtime_and_ui(label: &str) -> (StudioRuntime, UiState, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "robs_app_hotkeys_test_{label}_{}",
            robs_core::SceneId::new()
        ));
        fs::create_dir_all(&dir).expect("create temp test config dir");
        let runtime = StudioRuntime::new_with_config_dir(dir.clone());
        {
            let mut eng = runtime.engine.write();
            eng.profile.simple_output.recording_path = dir.join("recordings").display().to_string();
        }
        let ui_state = UiState::new(DockState::new(vec![DockKind::Scenes, DockKind::Controls]));
        (runtime, ui_state, dir)
    }

    fn press_keys(
        dispatcher: &mut HotkeyDispatcher,
        runtime: &mut StudioRuntime,
        ui_state: &mut UiState,
        down: &[&str],
        mods: KeyModifiers,
    ) {
        dispatcher.poll_with_state(
            runtime,
            ui_state,
            false,
            |key| down.iter().any(|k| k.eq_ignore_ascii_case(key)),
            mods,
        );
    }

    #[test]
    fn vk_mapping_covers_numpad_plus_minus_fn_alnum_and_aliases() {
        // NumpadAdd / Plus and NumpadSubtract / Minus (crucial OBS compatibility).
        assert_eq!(key_name_to_windows_vks("NumpadAdd"), &[0x6B]);
        assert_eq!(key_name_to_windows_vks("NumPlus"), &[0x6B]);
        assert_eq!(key_name_to_windows_vks("OBS_KEY_NUMPLUS"), &[0x6B]);
        assert_eq!(key_name_to_windows_vks("Plus"), &[0x6B, 0xBB]);
        assert_eq!(key_name_to_windows_vks("Add"), &[0x6B, 0xBB]);
        assert_eq!(key_name_to_windows_vks("+"), &[0x6B, 0xBB]);

        assert_eq!(key_name_to_windows_vks("NumpadSubtract"), &[0x6D]);
        assert_eq!(key_name_to_windows_vks("NumMinus"), &[0x6D]);
        assert_eq!(key_name_to_windows_vks("OBS_KEY_NUMMINUS"), &[0x6D]);
        assert_eq!(key_name_to_windows_vks("Minus"), &[0x6D, 0xBD]);
        assert_eq!(key_name_to_windows_vks("Subtract"), &[0x6D, 0xBD]);
        assert_eq!(key_name_to_windows_vks("-"), &[0x6D, 0xBD]);

        assert_eq!(key_name_to_windows_vks("NumpadMultiply"), &[0x6A]);
        assert_eq!(key_name_to_windows_vks("*"), &[0x6A]);
        assert_eq!(key_name_to_windows_vks("NumpadDivide"), &[0x6F, 0xBF]);
        assert_eq!(key_name_to_windows_vks("/"), &[0x6F, 0xBF]);
        assert_eq!(key_name_to_windows_vks("NumpadDecimal"), &[0x6E]);

        // Numpad 0..9
        for d in 0u16..=9 {
            assert_eq!(
                key_name_to_windows_vks(&format!("Numpad{d}")),
                &[0x60 + d]
            );
        }

        // F1..F24
        for f in 1u16..=24 {
            assert_eq!(
                key_name_to_windows_vks(&format!("F{f}")),
                &[0x70 + (f - 1)]
            );
        }

        // A..Z
        for (i, ch) in ('A'..='Z').enumerate() {
            let s = ch.to_string();
            assert_eq!(key_name_to_windows_vks(&s), &[0x41 + i as u16]);
            assert_eq!(
                key_name_to_windows_vks(&s.to_ascii_lowercase()),
                &[0x41 + i as u16]
            );
        }

        // 0..9
        for d in 0u16..=9 {
            assert_eq!(key_name_to_windows_vks(&d.to_string()), &[0x30 + d]);
        }

        // Navigation, editing, system, and OEM punctuation keys
        assert_eq!(key_name_to_windows_vks("Space"), &[0x20]);
        assert_eq!(key_name_to_windows_vks("Enter"), &[0x0D]);
        assert_eq!(key_name_to_windows_vks("Return"), &[0x0D]);
        assert_eq!(key_name_to_windows_vks("Escape"), &[0x1B]);
        assert_eq!(key_name_to_windows_vks("Esc"), &[0x1B]);
        assert_eq!(key_name_to_windows_vks("Tab"), &[0x09]);
        assert_eq!(key_name_to_windows_vks("Backspace"), &[0x08]);
        assert_eq!(key_name_to_windows_vks("Insert"), &[0x2D]);
        assert_eq!(key_name_to_windows_vks("Delete"), &[0x2E]);
        assert_eq!(key_name_to_windows_vks("Home"), &[0x24]);
        assert_eq!(key_name_to_windows_vks("End"), &[0x23]);
        assert_eq!(key_name_to_windows_vks("PageUp"), &[0x21]);
        assert_eq!(key_name_to_windows_vks("PageDown"), &[0x22]);
        assert_eq!(key_name_to_windows_vks("ArrowUp"), &[0x26]);
        assert_eq!(key_name_to_windows_vks("Up"), &[0x26]);
        assert_eq!(key_name_to_windows_vks("ArrowDown"), &[0x28]);
        assert_eq!(key_name_to_windows_vks("Down"), &[0x28]);
        assert_eq!(key_name_to_windows_vks("ArrowLeft"), &[0x25]);
        assert_eq!(key_name_to_windows_vks("Left"), &[0x25]);
        assert_eq!(key_name_to_windows_vks("ArrowRight"), &[0x27]);
        assert_eq!(key_name_to_windows_vks("Right"), &[0x27]);
        assert_eq!(key_name_to_windows_vks("Pause"), &[0x13]);
        assert_eq!(key_name_to_windows_vks("PrintScreen"), &[0x2C]);
        assert_eq!(key_name_to_windows_vks("ScrollLock"), &[0x91]);
        assert_eq!(key_name_to_windows_vks("CapsLock"), &[0x14]);
        assert_eq!(key_name_to_windows_vks("NumLock"), &[0x90]);
        assert_eq!(key_name_to_windows_vks("Semicolon"), &[0xBA]);
        assert_eq!(key_name_to_windows_vks("Comma"), &[0xBC]);
        assert_eq!(key_name_to_windows_vks("Period"), &[0xBE]);
        assert_eq!(key_name_to_windows_vks("Backtick"), &[0xC0]);
        assert_eq!(key_name_to_windows_vks("OpenBracket"), &[0xDB]);
        assert_eq!(key_name_to_windows_vks("Backslash"), &[0xDC]);
        assert_eq!(key_name_to_windows_vks("CloseBracket"), &[0xDD]);
        assert_eq!(key_name_to_windows_vks("Quote"), &[0xDE]);
        assert!(key_name_to_windows_vks("UnknownKeyName").is_empty());
    }

    #[test]
    fn same_key_start_and_stop_recording_and_pause_unpause_toggle_cleanly() {
        let (mut runtime, mut ui_state, dir) = test_runtime_and_ui("rec_toggle");
        let mut dispatcher = HotkeyDispatcher::new();

        register_and_bind(
            &runtime,
            "studio.start_recording",
            "Start Recording",
            HotkeyAction::StartRecording,
            KeyCombination::key_only("NumpadAdd"),
        );
        register_and_bind(
            &runtime,
            "studio.stop_recording",
            "Stop Recording",
            HotkeyAction::StopRecording,
            KeyCombination::key_only("NumpadAdd"),
        );
        register_and_bind(
            &runtime,
            "studio.pause_recording",
            "Pause Recording",
            HotkeyAction::PauseRecording,
            KeyCombination::key_only("NumpadSubtract"),
        );
        register_and_bind(
            &runtime,
            "studio.unpause_recording",
            "Unpause Recording",
            HotkeyAction::UnpauseRecording,
            KeyCombination::key_only("NumpadSubtract"),
        );

        // Pressing Pause/Unpause when NOT recording does nothing.
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["NumpadSubtract"],
            KeyModifiers::NONE,
        );
        assert!(!runtime.engine.read().recording);
        assert!(!runtime.engine.read().recording_paused);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Press 1 of NumpadAdd -> starts recording without StopRecording cancelling it!
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["NumpadAdd"],
            KeyModifiers::NONE,
        );
        assert!(runtime.engine.read().recording);
        assert!(!runtime.engine.read().recording_paused);

        // Holding NumpadAdd across multiple frames must NOT re-trigger StopRecording.
        for _ in 0..5 {
            press_keys(
                &mut dispatcher,
                &mut runtime,
                &mut ui_state,
                &["NumpadAdd"],
                KeyModifiers::NONE,
            );
            assert!(runtime.engine.read().recording);
        }

        // Release NumpadAdd.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        assert!(runtime.engine.read().recording);

        // Press 1 of NumpadSubtract -> pauses recording without Unpause cancelling it!
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["NumpadSubtract"],
            KeyModifiers::NONE,
        );
        assert!(runtime.engine.read().recording);
        assert!(runtime.engine.read().recording_paused);

        // Release then press 2 of NumpadSubtract -> resumes recording!
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["NumpadSubtract"],
            KeyModifiers::NONE,
        );
        assert!(runtime.engine.read().recording);
        assert!(!runtime.engine.read().recording_paused);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Press 2 of NumpadAdd -> stops recording without StartRecording restarting it!
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["NumpadAdd"],
            KeyModifiers::NONE,
        );
        assert!(!runtime.engine.read().recording);
        assert!(!runtime.engine.read().recording_paused);

        runtime.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn switch_scene_and_studio_mode_and_replay_vcam_hotkeys() {
        let (mut runtime, mut ui_state, dir) = test_runtime_and_ui("scene_and_outputs");
        let mut dispatcher = HotkeyDispatcher::new();

        let (scene1, scene2) = {
            let mut eng = runtime.engine.write();
            let s1 = eng.collection.scenes[0].id;
            let s2 = eng.create_scene("Gameplay").expect("create Gameplay scene");
            (s1, s2)
        };

        register_and_bind(
            &runtime,
            "scene.switch.gameplay",
            "Switch to Gameplay",
            HotkeyAction::SwitchScene(scene2),
            KeyCombination::key_only("F1"),
        );
        register_and_bind(
            &runtime,
            "scene.switch.default",
            "Switch to Scene",
            HotkeyAction::SwitchScene(scene1),
            KeyCombination::key_only("F2"),
        );
        register_and_bind(
            &runtime,
            "studio.start_replay_buffer",
            "Start Replay Buffer",
            HotkeyAction::Custom("studio.start_replay_buffer".to_owned()),
            KeyCombination::key_only("F3"),
        );
        register_and_bind(
            &runtime,
            "studio.stop_replay_buffer",
            "Stop Replay Buffer",
            HotkeyAction::Custom("studio.stop_replay_buffer".to_owned()),
            KeyCombination::key_only("F3"),
        );
        register_and_bind(
            &runtime,
            "studio.start_virtual_cam",
            "Start Virtual Camera",
            HotkeyAction::Custom("studio.start_virtual_cam".to_owned()),
            KeyCombination::key_only("F4"),
        );
        register_and_bind(
            &runtime,
            "studio.stop_virtual_cam",
            "Stop Virtual Camera",
            HotkeyAction::Custom("studio.stop_virtual_cam".to_owned()),
            KeyCombination::key_only("F4"),
        );
        register_and_bind(
            &runtime,
            "studio.toggle_studio_mode",
            "Toggle Studio Mode",
            HotkeyAction::ToggleStudioMode,
            KeyCombination::key_only("F5"),
        );
        register_and_bind(
            &runtime,
            "studio.trigger_transition",
            "Transition",
            HotkeyAction::TriggerTransition,
            KeyCombination::key_only("F6"),
        );

        // Normal mode: F1 switches Program scene directly to Gameplay.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F1"], KeyModifiers::NONE);
        assert_eq!(runtime.engine.read().collection.current_scene, Some(scene2));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Toggle Studio Mode ON via F5, select scene1 into Preview via F2, then transition via F6.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F5"], KeyModifiers::NONE);
        assert!(runtime.engine.read().global.ui.studio_mode);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F2"], KeyModifiers::NONE);
        assert_eq!(runtime.engine.read().collection.current_preview_scene, Some(scene1));
        assert_eq!(runtime.engine.read().collection.current_scene, Some(scene2));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F6"], KeyModifiers::NONE);
        assert_eq!(runtime.engine.read().collection.current_scene, Some(scene1));
        assert_eq!(runtime.engine.read().collection.current_preview_scene, Some(scene2));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Same-key Replay Buffer Start/Stop toggle on F3.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F3"], KeyModifiers::NONE);
        assert!(runtime.engine.read().replay_buffer_active);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F3"], KeyModifiers::NONE);
        assert!(!runtime.engine.read().replay_buffer_active);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Same-key Virtual Cam Start/Stop toggle on F4.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F4"], KeyModifiers::NONE);
        assert!(runtime.engine.read().virtual_cam_active);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F4"], KeyModifiers::NONE);
        assert!(!runtime.engine.read().virtual_cam_active);

        runtime.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mute_unmute_same_key_and_push_to_mute_push_to_talk_and_item_visibility() {
        let (mut runtime, mut ui_state, dir) = test_runtime_and_ui("audio_and_items");
        let mut dispatcher = HotkeyDispatcher::new();

        let (scene_id, source_id, item_id) = {
            let mut eng = runtime.engine.write();
            let sid = eng.collection.scenes[0].id;
            let src = eng
                .create_source(
                    "audio_input_capture",
                    "Mic/Aux",
                    SourceKind::Input,
                    SourceCaps::AUDIO,
                )
                .expect("create mic source");
            let iid = eng
                .add_source_to_scene(sid, src)
                .expect("add mic item");
            (sid, src, iid)
        };
        runtime.sync_source_audio(source_id);

        // Same-key MuteSource + UnmuteSource on M
        register_and_bind(
            &runtime,
            "source.mute.mic",
            "Mic: Mute",
            HotkeyAction::MuteSource(source_id),
            KeyCombination::key_only("M"),
        );
        register_and_bind(
            &runtime,
            "source.unmute.mic",
            "Mic: Unmute",
            HotkeyAction::UnmuteSource(source_id),
            KeyCombination::key_only("M"),
        );
        // PushToMute on F7, PushToTalk on F8
        register_and_bind(
            &runtime,
            "source.ptm.mic",
            "Mic: Push-to-Mute",
            HotkeyAction::PushToMute(source_id),
            KeyCombination::key_only("F7"),
        );
        register_and_bind(
            &runtime,
            "source.ptt.mic",
            "Mic: Push-to-Talk",
            HotkeyAction::PushToTalk(source_id),
            KeyCombination::key_only("F8"),
        );
        // Same-key ShowSceneItem + HideSceneItem on V
        register_and_bind(
            &runtime,
            "item.show.mic",
            "Show Mic",
            HotkeyAction::ShowSceneItem { scene_id, item_id },
            KeyCombination::key_only("V"),
        );
        register_and_bind(
            &runtime,
            "item.hide.mic",
            "Hide Mic",
            HotkeyAction::HideSceneItem { scene_id, item_id },
            KeyCombination::key_only("V"),
        );

        let is_muted = |rt: &StudioRuntime| {
            rt.engine
                .read()
                .get_source(source_id)
                .expect("source")
                .audio
                .muted
        };
        let is_mixer_muted = |rt: &StudioRuntime| {
            rt.audio_mixer
                .source_config(source_id)
                .expect("mixer cfg")
                .muted
        };
        let is_item_visible = |rt: &StudioRuntime| {
            rt.engine
                .read()
                .get_scene(scene_id)
                .expect("scene")
                .get_item(item_id)
                .expect("item")
                .visible
        };

        // Initially unmuted.
        assert!(!is_muted(&runtime));
        assert!(!is_mixer_muted(&runtime));

        // Press M -> muted (both engine and AudioMixer!).
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["M"], KeyModifiers::NONE);
        assert!(is_muted(&runtime));
        assert!(is_mixer_muted(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Press M again -> unmuted!
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["M"], KeyModifiers::NONE);
        assert!(!is_muted(&runtime));
        assert!(!is_mixer_muted(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Push-to-Mute (F7): hold mutes, release unmutes.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F7"], KeyModifiers::NONE);
        assert!(is_muted(&runtime));
        assert!(is_mixer_muted(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F7"], KeyModifiers::NONE);
        assert!(is_muted(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        assert!(!is_muted(&runtime));
        assert!(!is_mixer_muted(&runtime));

        // Push-to-Talk (F8): start muted, hold unmutes, release mutes again.
        runtime
            .engine
            .write()
            .set_source_muted(source_id, true)
            .expect("mute before ptt");
        runtime.sync_source_audio(source_id);
        assert!(is_muted(&runtime));

        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F8"], KeyModifiers::NONE);
        assert!(!is_muted(&runtime));
        assert!(!is_mixer_muted(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        assert!(is_muted(&runtime));
        assert!(is_mixer_muted(&runtime));

        // Same-key ShowSceneItem + HideSceneItem on V: initially visible -> hides -> shows.
        assert!(is_item_visible(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["V"], KeyModifiers::NONE);
        assert!(!is_item_visible(&runtime));
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["V"], KeyModifiers::NONE);
        assert!(is_item_visible(&runtime));

        runtime.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suppression_and_modifier_release_prevent_spurious_triggers() {
        let (mut runtime, mut ui_state, dir) = test_runtime_and_ui("suppression");
        let mut dispatcher = HotkeyDispatcher::new();

        register_and_bind(
            &runtime,
            "studio.toggle_studio_mode",
            "Toggle Studio Mode",
            HotkeyAction::ToggleStudioMode,
            KeyCombination::key_only("F9"),
        );
        register_and_bind(
            &runtime,
            "studio.start_virtual_cam",
            "Start Virtual Camera",
            HotkeyAction::Custom("studio.start_virtual_cam".to_owned()),
            KeyCombination::new(
                "F9",
                KeyModifiers {
                    ctrl: true,
                    ..KeyModifiers::NONE
                },
            ),
        );

        // Suppressed poll (e.g. recording hotkeys in Settings) updates state without firing.
        dispatcher.poll_with_state(
            &mut runtime,
            &mut ui_state,
            true,
            |k| k.eq_ignore_ascii_case("F9"),
            KeyModifiers::NONE,
        );
        assert!(!runtime.engine.read().global.ui.studio_mode);

        // Unsuppressed while F9 is STILL held must NOT fire a stale press.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F9"], KeyModifiers::NONE);
        assert!(!runtime.engine.read().global.ui.studio_mode);

        // Release F9 cleanly.
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);

        // Press Ctrl+F9 -> starts virtual cam ONLY (not Studio Mode).
        press_keys(
            &mut dispatcher,
            &mut runtime,
            &mut ui_state,
            &["F9"],
            KeyModifiers {
                ctrl: true,
                ..KeyModifiers::NONE
            },
        );
        assert!(runtime.engine.read().virtual_cam_active);
        assert!(!runtime.engine.read().global.ui.studio_mode);

        // Release Ctrl while still holding F9 -> must NOT spuriously fire bare F9!
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F9"], KeyModifiers::NONE);
        assert!(!runtime.engine.read().global.ui.studio_mode);

        // Release F9 completely, then press bare F9 -> NOW toggles Studio Mode!
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &[], KeyModifiers::NONE);
        press_keys(&mut dispatcher, &mut runtime, &mut ui_state, &["F9"], KeyModifiers::NONE);
        assert!(runtime.engine.read().global.ui.studio_mode);

        runtime.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
