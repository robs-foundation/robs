//! Main [`RobsApp`] desktop application implementing [`eframe::App`].
//!
//! Coordinates the OBS 28+ Yami dark theme, `wgpu` GPU compositor initialization, zero-mouse-lag
//! non-blocking FPS pacing, dynamic OBS window title updates, global keyboard shortcuts, the
//! 8-menu OBS top bar, multi-area (Left/Right/Top/Bottom) rounded OBS Yami dock cards synced
//! with migrated OBS `DockState`, central interactive Preview/Studio Mode viewport, modal
//! dialogs, bottom telemetry status bar, and clean RAII shutdown.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use egui::{CornerRadius, Margin, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use parking_lot::{Condvar, Mutex};
use robs_core::{
    DockAreaPosition, DockLayoutConfig, DockPlacement, UiConfig, UiDensity, save_toml_atomic,
};
use robs_migrate::MigrationReport;

use crate::dialogs::render_dialogs;
use crate::docks::{default_dock_state, dock_kind_from_key, render_dock_by_kind};
use crate::hotkeys::HotkeyDispatcher;
use crate::i18n::{
    UiLanguage, active_language, preview_language_override, set_active_language, tr,
};
use crate::icons::{Icon, flat_icon_button};
use crate::menubar::{handle_global_shortcuts, render_menu_bar};
use crate::preview::render_preview_workspace;
use crate::runtime::StudioRuntime;
use crate::state::{DockKind, UiState};
use crate::statusbar::{STATUS_BAR_HEIGHT, render_status_bar};
use crate::theme::{active_palette, apply_obs_theme, preview_theme_override};
use crate::updater::{cleanup_old_executable, render_updater_dialog};

/// Minimum allowed UI font scale multiplier.
const MIN_FONT_SCALE: f32 = 0.75;

/// Maximum allowed UI font scale multiplier.
const MAX_FONT_SCALE: f32 = 2.0;

/// Minimum clamped frame delta time in seconds.
const MIN_DT_SEC: f32 = 0.0001;

/// Maximum clamped frame delta time in seconds (guards against sleep/debugger pauses).
const MAX_DT_SEC: f32 = 0.25;

/// Maximum enforced frame pacing cap in frames per second (supports 30, 60, 144, 240, 360, 480 FPS).
const MAX_PACER_FPS: f64 = 480.0;

/// Early-wakeup tolerance for [`FramePacer::should_tick`] so a timer firing fractions of a
/// millisecond ahead of the deadline does not skip a frame and waste another OS wait cycle.
const EARLY_WAKE_TOLERANCE: Duration = Duration::from_micros(250);

/// Minimum wakeup period in nanoseconds enforced on the background video thread (`480.0 FPS`).
const MIN_WAKEUP_PERIOD_NS: u64 = 2_083_333;

/// Maximum wakeup period in nanoseconds enforced on the background video thread (`1.0 FPS`).
const MAX_WAKEUP_PERIOD_NS: u64 = 1_000_000_000;

/// Ceiling interval for high-refresh preview repaints (~333 Hz max) when canvas FPS > 300.
const UI_MAX_PREVIEW_REPAINT_INTERVAL: Duration = Duration::from_millis(3);

/// UI repaint cadence when ROBS is focused on a static desktop (no new capture frames arriving)
/// so audio meters & clock stay live while idle CPU drops to ~2%.
const UI_STATIC_IDLE_REPAINT_INTERVAL: Duration = Duration::from_millis(66);

/// UI repaint cadence when ROBS is unfocused and visible on a secondary monitor (`~60 Hz`)
/// so the live preview stays butter-smooth while gaming without competing for 240 Hz DWM flips.
const UI_UNFOCUSED_PREVIEW_REPAINT_INTERVAL: Duration = Duration::from_millis(16);

/// UI repaint cadence while focused AND actively recording/streaming (`~120 Hz` max) so egui
/// stays silky smooth without stealing GPU/DWM headroom from foreground games & NVENC.
const UI_RECORDING_FOCUSED_REPAINT_INTERVAL: Duration = Duration::from_millis(8);

/// UI repaint cadence when preview is explicitly disabled by the user (`10 Hz` for timers/meters).
const UI_PREVIEW_DISABLED_REPAINT_INTERVAL: Duration = Duration::from_millis(100);

/// Video-thread tick cadence ONLY when ROBS is minimized to the taskbar AND idle (no active
/// recording, streaming, replay buffer, or virtual cam): drops cleanly to `30 FPS` (`33 ms`).
const IDLE_MINIMIZED_VIDEO_PERIOD: Duration = Duration::from_millis(33);

/// Embedded 256×256 transparent RGBA PNG bytes for the ROBS Studio application icon.
const APP_ICON_PNG: &[u8] = include_bytes!("../../../docs/robs-logo-icon.png");

/// Visual output status reflected on the native window titlebar and OS taskbar icon
/// (matching OBS Studio's idle / active-recording-or-live / paused-recording icon states).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppIconStatus {
    /// No active recording or live stream — displays the clean ROBS Studio logo.
    #[default]
    Idle,
    /// Recording (unpaused) or streaming live — overlays a bold red recording dot in the top-right corner.
    Active,
    /// Recording is paused (and not streaming) — overlays an amber badge with white pause bars `||`.
    Paused,
}

impl AppIconStatus {
    /// Derives the OBS-equivalent taskbar/window icon state from engine output flags.
    #[must_use]
    pub const fn from_output_state(recording: bool, recording_paused: bool, streaming: bool) -> Self {
        if streaming || (recording && !recording_paused) {
            Self::Active
        } else if recording && recording_paused {
            Self::Paused
        } else {
            Self::Idle
        }
    }
}

/// Decodes the embedded ROBS Studio icon PNG and optionally composites an OBS-style
/// top-right status badge (`Active` red recording dot or `Paused` amber pause badge).
#[must_use]
pub fn build_app_icon(status: AppIconStatus) -> Option<egui::IconData> {
    let mut img = image::load_from_memory(APP_ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    if width > 0 && height > 0 && status != AppIconStatus::Idle {
        composite_icon_badge(img.as_mut(), width, height, status);
    }
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Alpha-composites a crisp, anti-aliased top-right status badge onto a straight-alpha RGBA8 icon.
fn composite_icon_badge(rgba: &mut [u8], width: u32, height: u32, status: AppIconStatus) {
    let wf = width as f32;
    let hf = height as f32;
    let cx = wf * 0.72;
    let cy = hf * 0.28;
    let radius = wf.min(hf) * 0.255;
    let aa = (wf.min(hf) / 160.0).max(1.0);

    // Subtle outer drop shadow for clean separation over both orange logo teeth and dark/light taskbars.
    let shadow_r = radius + wf.min(hf) * 0.025;

    for y in 0..height {
        let dy = (y as f32 + 0.5) - cy;
        if dy.abs() > shadow_r + aa + 1.0 {
            continue;
        }
        for x in 0..width {
            let dx = (x as f32 + 0.5) - cx;
            if dx.abs() > shadow_r + aa + 1.0 {
                continue;
            }
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * width + x) as usize) * 4;

            // 1. Soft drop shadow underneath badge.
            if dist < shadow_r + aa {
                let s_cov = ((shadow_r - dist) / (aa * 2.0) + 0.5).clamp(0.0, 1.0);
                if s_cov > 0.0 {
                    blend_rgba_over(&mut rgba[idx..idx + 4], 12, 12, 16, s_cov * 0.42);
                }
            }

            // 2. Main circular badge fill with subtle crimson/amber rim polish.
            if dist < radius + aa {
                let cov = ((radius - dist) / aa + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let norm_r = (dist / radius).clamp(0.0, 1.0);
                    let (mut r, mut g, mut b) = match status {
                        AppIconStatus::Active => {
                            // Rich OBS recording red with subtle inner glow + crisp rim.
                            let rim = ((norm_r - 0.78) / 0.22).clamp(0.0, 1.0);
                            let cr = 248.0 - rim * 34.0;
                            let cg = 54.0 - rim * 20.0;
                            let cb = 54.0 - rim * 20.0;
                            (cr, cg, cb)
                        }
                        AppIconStatus::Paused => {
                            // Crisp OBS amber/gold pause circle.
                            let rim = ((norm_r - 0.78) / 0.22).clamp(0.0, 1.0);
                            let cr = 245.0 - rim * 25.0;
                            let cg = 176.0 - rim * 35.0;
                            let cb = 38.0 - rim * 18.0;
                            (cr, cg, cb)
                        }
                        AppIconStatus::Idle => (0.0, 0.0, 0.0),
                    };

                    // 3. For Paused state, draw two crisp anti-aliased white vertical bars `||`.
                    if status == AppIconStatus::Paused {
                        let bar_half_w = radius * 0.145;
                        let bar_half_h = radius * 0.43;
                        let bar_offset_x = radius * 0.27;
                        let in_y = ((bar_half_h - dy.abs()) / aa + 0.5).clamp(0.0, 1.0);
                        let left_x =
                            ((bar_half_w - (dx + bar_offset_x).abs()) / aa + 0.5).clamp(0.0, 1.0);
                        let right_x =
                            ((bar_half_w - (dx - bar_offset_x).abs()) / aa + 0.5).clamp(0.0, 1.0);
                        let bar_cov = (left_x.max(right_x) * in_y).clamp(0.0, 1.0);
                        if bar_cov > 0.0 {
                            r = r * (1.0 - bar_cov) + 255.0 * bar_cov;
                            g = g * (1.0 - bar_cov) + 255.0 * bar_cov;
                            b = b * (1.0 - bar_cov) + 255.0 * bar_cov;
                        }
                    }

                    blend_rgba_over(
                        &mut rgba[idx..idx + 4],
                        r.round().clamp(0.0, 255.0) as u8,
                        g.round().clamp(0.0, 255.0) as u8,
                        b.round().clamp(0.0, 255.0) as u8,
                        cov,
                    );
                }
            }
        }
    }
}

/// Porter-Duff `SrcOver` compositing of straight-alpha `(sr, sg, sb, sa)` onto `dst` RGBA8 pixel.
#[inline]
fn blend_rgba_over(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: f32) {
    let sa = sa.clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        dst[0] = 0;
        dst[1] = 0;
        dst[2] = 0;
        dst[3] = 0;
        return;
    }
    let inv_sa = 1.0 - sa;
    dst[0] = ((f32::from(sr) * sa + f32::from(dst[0]) * da * inv_sa) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[1] = ((f32::from(sg) * sa + f32::from(dst[1]) * da * inv_sa) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[2] = ((f32::from(sb) * sa + f32::from(dst[2]) * da * inv_sa) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Pre-rendered set of ROBS application icons (`Idle`, `Active`, `Paused`) for zero-allocation
/// taskbar and titlebar icon switching on output state transitions.
struct AppIconSet {
    idle: Option<Arc<egui::IconData>>,
    active: Option<Arc<egui::IconData>>,
    paused: Option<Arc<egui::IconData>>,
    #[cfg(target_os = "windows")]
    win_idle: isize,
    #[cfg(target_os = "windows")]
    win_active: isize,
    #[cfg(target_os = "windows")]
    win_paused: isize,
}

impl AppIconSet {
    fn new() -> Self {
        let idle = build_app_icon(AppIconStatus::Idle).map(Arc::new);
        let active = build_app_icon(AppIconStatus::Active).map(Arc::new);
        let paused = build_app_icon(AppIconStatus::Paused).map(Arc::new);

        #[cfg(target_os = "windows")]
        let (win_idle, win_active, win_paused) = (
            idle.as_deref()
                .map(win_timer::create_hicon_from_rgba)
                .unwrap_or(0),
            active
                .as_deref()
                .map(win_timer::create_hicon_from_rgba)
                .unwrap_or(0),
            paused
                .as_deref()
                .map(win_timer::create_hicon_from_rgba)
                .unwrap_or(0),
        );

        Self {
            idle,
            active,
            paused,
            #[cfg(target_os = "windows")]
            win_idle,
            #[cfg(target_os = "windows")]
            win_active,
            #[cfg(target_os = "windows")]
            win_paused,
        }
    }

    /// Updates both the cross-platform `egui` viewport icon and (on Windows) the native
    /// `WM_SETICON` `ICON_BIG` (taskbar) & `ICON_SMALL` (titlebar) handles immediately.
    fn apply(&self, hwnd: isize, ctx: &egui::Context, status: AppIconStatus) {
        let egui_icon = match status {
            AppIconStatus::Idle => self.idle.as_ref(),
            AppIconStatus::Active => self.active.as_ref(),
            AppIconStatus::Paused => self.paused.as_ref(),
        };
        if let Some(icon) = egui_icon {
            ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::clone(icon))));
        }

        #[cfg(target_os = "windows")]
        {
            let hicon = match status {
                AppIconStatus::Idle => self.win_idle,
                AppIconStatus::Active => self.win_active,
                AppIconStatus::Paused => self.win_paused,
            };
            if hicon != 0 {
                let target_hwnd = if hwnd != 0 {
                    hwnd
                } else {
                    win_timer::find_own_main_hwnd()
                };
                if target_hwnd != 0 {
                    win_timer::set_window_taskbar_and_title_icon(target_hwnd, hicon);
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = hwnd;
    }
}

#[cfg(target_os = "windows")]
impl Drop for AppIconSet {
    fn drop(&mut self) {
        win_timer::destroy_hicon(self.win_idle);
        win_timer::destroy_hicon(self.win_active);
        win_timer::destroy_hicon(self.win_paused);
    }
}

/// Interval between lightweight Win32 occlusion probes (~4 Hz, ~2 µs each).
const OCCLUSION_CHECK_INTERVAL: Duration = Duration::from_millis(250);

/// Background global hotkey poll interval when ROBS is unfocused or minimized (`~60 Hz`).
const BACKGROUND_HOTKEY_POLL_INTERVAL: Duration = Duration::from_millis(16);

/// Minimum width (in logical pixels) of Left/Right dock areas.
const SIDE_DOCK_MIN_WIDTH: f32 = 160.0;

/// Maximum width (in logical pixels) of Left/Right dock areas.
const SIDE_DOCK_MAX_WIDTH: f32 = 520.0;

/// Default width (in logical pixels) of Left/Right dock areas.
const SIDE_DOCK_DEFAULT_WIDTH: f32 = 250.0;

/// Minimum height (in logical pixels) of the Top dock area.
const TOP_DOCK_MIN_HEIGHT: f32 = 120.0;

/// Maximum height (in logical pixels) of the Top dock area.
const TOP_DOCK_MAX_HEIGHT: f32 = 380.0;

/// Default height (in logical pixels) of the Top dock area.
const TOP_DOCK_DEFAULT_HEIGHT: f32 = 180.0;

/// Minimum height (in logical pixels) of the resizable Bottom dock area.
const DOCKS_PANEL_MIN_HEIGHT: f32 = 160.0;

/// Maximum height (in logical pixels) of the resizable Bottom dock area.
const DOCKS_PANEL_MAX_HEIGHT: f32 = 480.0;

/// Default height (in logical pixels) of the resizable Bottom dock area.
const DOCKS_PANEL_DEFAULT_HEIGHT: f32 = 250.0;

/// Gap (in logical pixels) between adjacent OBS dock cards showing `#1D1F26` window backdrop.
const DOCK_CARD_GAP: f32 = 4.0;

/// Fixed height (in logical pixels) of each OBS Yami dock card header strip.
const DOCK_HEADER_HEIGHT: f32 = 26.0;

/// Fallback proportional weights for the classic 5-dock OBS bottom row when no layout is saved.
const FALLBACK_BOTTOM_DOCKS: [(DockKind, f32); 5] = [
    (DockKind::Scenes, 0.18),
    (DockKind::Sources, 0.20),
    (DockKind::AudioMixer, 0.28),
    (DockKind::Transitions, 0.16),
    (DockKind::Controls, 0.18),
];

/// RAII guard enabling 1 ms OS timer resolution on Windows (`winmm!timeBeginPeriod(1)`).
///
/// Paired with non-blocking `egui::Context::request_repaint_after`, this gives `winit`'s native
/// `WaitUntil` event loop accurate 1 ms wakeups while keeping mouse input completely unblocked.
struct HighResTimerGuard {
    #[cfg(target_os = "windows")]
    active: bool,
}

impl HighResTimerGuard {
    fn acquire() -> Self {
        #[cfg(target_os = "windows")]
        {
            #[link(name = "winmm")]
            unsafe extern "system" {
                fn timeBeginPeriod(u_period: u32) -> u32;
            }
            // SAFETY: Standard Win32 multimedia timer call requesting 1 ms timer granularity.
            let ok = unsafe { timeBeginPeriod(1) } == 0;
            Self { active: ok }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if self.active {
            #[link(name = "winmm")]
            unsafe extern "system" {
                fn timeEndPeriod(u_period: u32) -> u32;
            }
            // SAFETY: Pairs with the successful `timeBeginPeriod(1)` call in `acquire()`.
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

/// Minimal Win32 kernel waitable-timer and event bindings for sub-millisecond frame pacing.
#[cfg(target_os = "windows")]
mod win_timer {
    use std::ffi::c_void;

    /// Raw Win32 kernel object handle.
    pub type Handle = *mut c_void;

    /// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` (Windows 10 1803+).
    pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;

    /// `TIMER_ALL_ACCESS` (`STANDARD_RIGHTS_REQUIRED | SYNCHRONIZE | 0x3`).
    pub const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

    /// `INFINITE` timeout for Win32 wait functions.
    pub const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateWaitableTimerExW(
            lp_timer_attributes: *const c_void,
            lp_timer_name: *const u16,
            dw_flags: u32,
            dw_desired_access: u32,
        ) -> Handle;

        pub fn SetWaitableTimer(
            h_timer: Handle,
            lp_due_time: *const i64,
            l_period: i32,
            pfn_completion_routine: *const c_void,
            lp_arg_to_completion_routine: *const c_void,
            f_resume: i32,
        ) -> i32;

        pub fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> Handle;

        pub fn SetEvent(h_event: Handle) -> i32;

        pub fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: u32) -> u32;

        pub fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const Handle,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;

        pub fn CloseHandle(h_object: Handle) -> i32;
    }

    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const GW_OWNER: u32 = 4;

    /// Win32 `RECT` for occlusion checks.
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn GetForegroundWindow() -> Handle;
        pub fn GetWindowRect(hwnd: Handle, lp_rect: *mut Rect) -> i32;
        pub fn IsWindow(hwnd: Handle) -> i32;
        pub fn IsWindowVisible(hwnd: Handle) -> i32;
        pub fn IsIconic(hwnd: Handle) -> i32;
        pub fn GetWindowThreadProcessId(hwnd: Handle, lpdw_process_id: *mut u32) -> u32;
        pub fn GetWindow(hwnd: Handle, u_cmd: u32) -> Handle;
        pub fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(Handle, isize) -> i32,
            l_param: isize,
        ) -> i32;
        pub fn CreateIcon(
            h_instance: Handle,
            n_width: i32,
            n_height: i32,
            c_planes: u8,
            c_bits_pixel: u8,
            lpb_and_bits: *const u8,
            lpb_xor_bits: *const u8,
        ) -> Handle;
        pub fn DestroyIcon(h_icon: Handle) -> i32;
        pub fn SendNotifyMessageW(
            hwnd: Handle,
            msg: u32,
            w_param: usize,
            l_param: isize,
        ) -> i32;
    }

    /// Creates a 32-bit BGRA Win32 `HICON` from straight-alpha RGBA8 [`egui::IconData`].
    pub fn create_hicon_from_rgba(icon: &egui::IconData) -> isize {
        let pixel_count = (icon.width as usize).saturating_mul(icon.height as usize);
        if pixel_count == 0 || icon.rgba.len() != pixel_count * 4 {
            return 0;
        }
        let mut bgra = icon.rgba.clone();
        let mut and_mask = Vec::with_capacity(pixel_count);
        for px in bgra.chunks_exact_mut(4) {
            and_mask.push(px[3].wrapping_sub(u8::MAX));
            px.swap(0, 2);
        }
        // SAFETY: Valid 32-bit BGRA XOR buffer and matching AND mask for `CreateIcon`.
        let hicon = unsafe {
            CreateIcon(
                std::ptr::null_mut(),
                icon.width as i32,
                icon.height as i32,
                1,
                32,
                and_mask.as_ptr(),
                bgra.as_ptr(),
            )
        };
        hicon as isize
    }

    /// Destroys a Win32 `HICON` handle created by [`create_hicon_from_rgba`].
    pub fn destroy_hicon(hicon: isize) {
        if hicon != 0 {
            // SAFETY: Handle was returned by `CreateIcon` and owned exclusively by `AppIconSet`.
            unsafe {
                let _ = DestroyIcon(hicon as Handle);
            }
        }
    }

    /// Updates both `ICON_BIG` (Windows taskbar) and `ICON_SMALL` (title bar) asynchronously
    /// via `SendNotifyMessageW` so it works cleanly even while minimized or behind a game.
    pub fn set_window_taskbar_and_title_icon(hwnd: isize, hicon: isize) {
        if hwnd == 0 || hicon == 0 {
            return;
        }
        // SAFETY: Valid HWND and HICON; `SendNotifyMessageW` never deadlocks across threads.
        unsafe {
            let h = hwnd as Handle;
            if IsWindow(h) != 0 {
                let _ = SendNotifyMessageW(h, WM_SETICON, ICON_BIG, hicon);
                let _ = SendNotifyMessageW(h, WM_SETICON, ICON_SMALL, hicon);
            }
        }
    }

    /// Finds ROBS Studio's primary top-level unowned HWND via `EnumWindows` even when unfocused.
    pub fn find_own_main_hwnd() -> isize {
        unsafe extern "system" fn enum_cb(hwnd: Handle, l_param: isize) -> i32 {
            let out = unsafe { &mut *(l_param as *mut isize) };
            let mut pid: u32 = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == std::process::id() {
                let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
                let visible = unsafe { IsWindowVisible(hwnd) } != 0;
                if owner.is_null() && visible {
                    *out = hwnd as isize;
                    return 0;
                }
            }
            1
        }
        let mut found: isize = 0;
        // SAFETY: Callback writes only into stack `found` pointer during synchronous `EnumWindows`.
        unsafe {
            let _ = EnumWindows(enum_cb, (&mut found as *mut isize) as isize);
        }
        found
    }

    /// Captures ROBS's main window handle when focused so background occlusion checks can tell
    /// whether a fullscreen or maximized game on the same monitor completely covers ROBS.
    pub fn current_foreground_if_owned() -> isize {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return 0;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid == std::process::id() {
                fg as isize
            } else {
                0
            }
        }
    }

    /// Returns `true` when `robs_hwnd_raw` is completely covered by a foreground window from
    /// another process (e.g. fullscreen/maximized game on the same monitor).
    ///
    /// Returns `false` whenever ROBS is on a second monitor or visible side-by-side so live
    /// previews remain smooth whenever the user can actually see the ROBS window.
    pub fn is_window_occluded_by_foreground(robs_hwnd_raw: isize) -> bool {
        if robs_hwnd_raw == 0 {
            return false;
        }
        unsafe {
            let robs_hwnd = robs_hwnd_raw as Handle;
            if IsWindow(robs_hwnd) == 0 || IsWindowVisible(robs_hwnd) == 0 {
                return true;
            }
            if IsIconic(robs_hwnd) != 0 {
                return true;
            }
            let fg = GetForegroundWindow();
            if fg.is_null() || fg == robs_hwnd {
                return false;
            }
            let mut fg_pid: u32 = 0;
            GetWindowThreadProcessId(fg, &mut fg_pid);
            if fg_pid == 0 || fg_pid == std::process::id() {
                return false;
            }
            if IsWindowVisible(fg) == 0 || IsIconic(fg) != 0 {
                return false;
            }
            let mut fg_rect = Rect::default();
            let mut robs_rect = Rect::default();
            if GetWindowRect(fg, &mut fg_rect) == 0 || GetWindowRect(robs_hwnd, &mut robs_rect) == 0 {
                return false;
            }
            if fg_rect.right <= fg_rect.left || fg_rect.bottom <= fg_rect.top {
                return false;
            }
            const TOL: i32 = 12;
            fg_rect.left <= robs_rect.left + TOL
                && fg_rect.top <= robs_rect.top + TOL
                && fg_rect.right >= robs_rect.right - TOL
                && fg_rect.bottom >= robs_rect.bottom - TOL
        }
    }
}

/// Thread-safe wrapper around a Win32 kernel `HANDLE`.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct SendHandle(win_timer::Handle);

// SAFETY: Win32 kernel waitable timer and event handles are safe to share and signal across
// threads; handle closure is strictly sequenced after the worker thread joins.
#[cfg(target_os = "windows")]
unsafe impl Send for SendHandle {}
// SAFETY: Signaling an event handle via `SetEvent` is thread-safe in Win32.
#[cfg(target_os = "windows")]
unsafe impl Sync for SendHandle {}

/// RAII guard that closes a Win32 kernel `HANDLE` when dropped.
#[cfg(target_os = "windows")]
struct OwnedWinHandle(win_timer::Handle);

#[cfg(target_os = "windows")]
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle was created by `CreateWaitableTimerExW` and is owned exclusively here.
            unsafe {
                let _ = win_timer::CloseHandle(self.0);
            }
        }
    }
}

/// Clamps a frame period into the safe `[240 FPS, 1 FPS]` nanosecond range for the pacer thread.
#[must_use]
fn clamp_wakeup_period_ns(period: Duration) -> u64 {
    let raw = u64::try_from(period.as_nanos()).unwrap_or(MAX_WAKEUP_PERIOD_NS);
    raw.clamp(MIN_WAKEUP_PERIOD_NS, MAX_WAKEUP_PERIOD_NS)
}

/// Waits for `wait_dur` on the background pacer thread, returning `false` if shutdown was signaled.
fn wait_pacer_duration(
    wait_dur: Duration,
    stop: &AtomicBool,
    fallback_wake: &(Mutex<()>, Condvar),
    #[cfg(target_os = "windows")] timer: win_timer::Handle,
    #[cfg(target_os = "windows")] stop_event: Option<SendHandle>,
) -> bool {
    if stop.load(Ordering::Acquire) {
        return false;
    }

    #[cfg(target_os = "windows")]
    if !timer.is_null() {
        let ticks_100ns = (wait_dur.as_nanos() / 100).max(1);
        let ticks_i64 = i64::try_from(ticks_100ns).unwrap_or(i64::MAX);
        let due_time: i64 = -ticks_i64;
        // SAFETY: `timer` is a valid waitable timer handle owned by this thread and `due_time`
        // points to a valid stack `i64` in relative 100 ns units.
        let armed = unsafe {
            win_timer::SetWaitableTimer(
                timer,
                &due_time,
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        } != 0;

        if armed {
            if let Some(ev) = stop_event {
                let handles = [ev.0, timer];
                // SAFETY: Both handles remain valid until after this thread exits and is joined.
                let wait_res = unsafe {
                    win_timer::WaitForMultipleObjects(2, handles.as_ptr(), 0, win_timer::INFINITE)
                };
                return wait_res != 0 && !stop.load(Ordering::Acquire);
            }
            // SAFETY: `timer` is a valid waitable timer handle owned by this thread.
            unsafe {
                let _ = win_timer::WaitForSingleObject(timer, win_timer::INFINITE);
            }
            return !stop.load(Ordering::Acquire);
        }
    }

    let mut guard = fallback_wake.0.lock();
    if stop.load(Ordering::Acquire) {
        return false;
    }
    let _ = fallback_wake.1.wait_for(&mut guard, wait_dur);
    !stop.load(Ordering::Acquire)
}

/// Dedicated high-priority video compositing, audio mixing, recording, and background hotkey
/// thread decoupled from `eframe`'s GUI paint loop (matching OBS Studio's `obs_graphics_thread`).
///
/// Runs on a drift-free Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` schedule at the user's
/// exact configured `profile.video.fps()` (`1..=480 FPS` — 30, 60, 144, 240, 360+ FPS)
/// completely independently of window focus, occlusion, minimization, or DWM swapchain throttling.
/// Meanwhile, `egui` UI repaints are scheduled at a lean 60 Hz when focused and 15 Hz when
/// unfocused so foreground games keep maximum CPU and GPU headroom.
struct FrameWakeupThread {
    #[cfg(test)]
    epoch: Instant,
    target_period_ns: Arc<AtomicU64>,
    #[cfg(test)]
    next_deadline_ns: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "windows")]
    stop_event: Option<SendHandle>,
    fallback_wake: Arc<(Mutex<()>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl FrameWakeupThread {
    /// Spawns a lightweight repaint-only pacer thread (used by unit tests).
    #[cfg(test)]
    #[must_use]
    fn spawn(ctx: egui::Context, initial_period: Duration) -> Self {
        Self::spawn_internal(
            ctx,
            initial_period,
            None,
            None,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicIsize::new(0)),
            None,
        )
    }

    /// Spawns the dedicated `"robs-video-thread"` driving [`StudioRuntime::tick_and_render`]
    /// and background global hotkeys independently of the GUI event loop.
    #[must_use]
    fn spawn_video_loop(
        ctx: egui::Context,
        initial_period: Duration,
        runtime: Arc<Mutex<StudioRuntime>>,
        hotkeys: Arc<Mutex<HotkeyDispatcher>>,
        ui_focused: Arc<AtomicBool>,
        ui_minimized: Arc<AtomicBool>,
        robs_hwnd: Arc<AtomicIsize>,
        app_icons: Arc<AppIconSet>,
    ) -> Self {
        Self::spawn_internal(
            ctx,
            initial_period,
            Some(runtime),
            Some(hotkeys),
            ui_focused,
            ui_minimized,
            robs_hwnd,
            Some(app_icons),
        )
    }

    #[must_use]
    fn spawn_internal(
        ctx: egui::Context,
        initial_period: Duration,
        runtime: Option<Arc<Mutex<StudioRuntime>>>,
        hotkeys: Option<Arc<Mutex<HotkeyDispatcher>>>,
        ui_focused: Arc<AtomicBool>,
        ui_minimized: Arc<AtomicBool>,
        robs_hwnd: Arc<AtomicIsize>,
        app_icons: Option<Arc<AppIconSet>>,
    ) -> Self {
        let epoch = Instant::now();
        let target_period_ns = Arc::new(AtomicU64::new(clamp_wakeup_period_ns(initial_period)));
        let next_deadline_ns = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let fallback_wake = Arc::new((Mutex::new(()), Condvar::new()));

        #[cfg(target_os = "windows")]
        let stop_event = {
            // SAFETY: Creates an unnamed manual-reset Win32 event initialized to non-signaled.
            let raw = unsafe { win_timer::CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if raw.is_null() {
                None
            } else {
                Some(SendHandle(raw))
            }
        };

        let period_clone = Arc::clone(&target_period_ns);
        let deadline_clone = Arc::clone(&next_deadline_ns);
        let stop_clone = Arc::clone(&stop);
        let wake_clone = Arc::clone(&fallback_wake);

        let worker = thread::Builder::new()
            .name("robs-video-thread".to_owned())
            .spawn(move || {
                let mut active_timer_res: Option<HighResTimerGuard> = None;
                let mut last_bg_icon_status = AppIconStatus::Idle;

                #[cfg(target_os = "windows")]
                let _timer_guard = {
                    // SAFETY: Creates an unnamed high-resolution synchronization waitable timer.
                    let mut raw = unsafe {
                        win_timer::CreateWaitableTimerExW(
                            std::ptr::null(),
                            std::ptr::null(),
                            win_timer::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                            win_timer::TIMER_ALL_ACCESS,
                        )
                    };
                    if raw.is_null() {
                        // Fall back to a standard waitable timer on older Windows builds (< 1803).
                        // SAFETY: Standard Win32 waitable timer creation with default flags.
                        raw = unsafe {
                            win_timer::CreateWaitableTimerExW(
                                std::ptr::null(),
                                std::ptr::null(),
                                0,
                                win_timer::TIMER_ALL_ACCESS,
                            )
                        };
                    }
                    OwnedWinHandle(raw)
                };

                let mut next_wake = epoch;
                let mut last_tick = epoch;
                let mut last_ui_repaint = epoch;
                let mut last_bg_hotkey_poll = epoch;
                let mut last_occlusion_check = epoch;
                let mut ui_occluded = false;
                let mut output_active_last = false;
                let mut last_painted_video_gen: u64 = 0;
                let mut last_published_ns: u64 = 0;

                while !stop_clone.load(Ordering::Acquire) {
                    let is_minimized_loop = ui_minimized.load(Ordering::Relaxed);
                    // Drop to 30 FPS ONLY when minimized to the taskbar and not recording/streaming;
                    // stay at full configured canvas FPS whenever visible (focused OR background).
                    let minimized_and_idle = is_minimized_loop && !output_active_last;
                    let period = if minimized_and_idle && runtime.is_some() {
                        IDLE_MINIMIZED_VIDEO_PERIOD
                    } else {
                        let period_ns = period_clone
                            .load(Ordering::Relaxed)
                            .clamp(MIN_WAKEUP_PERIOD_NS, MAX_WAKEUP_PERIOD_NS);
                        Duration::from_nanos(period_ns)
                    };

                    // Drift-free phase-locked accumulator.
                    next_wake += period;

                    let now = Instant::now();
                    if runtime.is_none() {
                        let published_ns = deadline_clone.load(Ordering::Acquire);
                        if published_ns != 0 && published_ns != last_published_ns {
                            let published = epoch + Duration::from_nanos(published_ns);
                            if published > now && published <= now + period.saturating_mul(2) {
                                next_wake = published;
                                last_published_ns = published_ns;
                            }
                        }
                    }

                    // Resync cleanly after sleep/hibernate/long stalls without discarding brief jitter.
                    let max_drift = period.saturating_mul(4).max(Duration::from_millis(20));
                    if now > next_wake + max_drift {
                        next_wake = now + period;
                    }

                    if let Some(wait_dur) = next_wake.checked_duration_since(now) {
                        if !wait_dur.is_zero()
                            && !wait_pacer_duration(
                                wait_dur,
                                &stop_clone,
                                &wake_clone,
                                #[cfg(target_os = "windows")]
                                _timer_guard.0,
                                #[cfg(target_os = "windows")]
                                stop_event,
                            )
                        {
                            break;
                        }
                    }

                    if stop_clone.load(Ordering::Acquire) {
                        break;
                    }

                    let tick_now = Instant::now();
                    if let Some(ref rt_arc) = runtime {
                        let is_focused = ui_focused.load(Ordering::Relaxed);
                        if is_focused {
                            ui_occluded = false;
                        } else if tick_now.saturating_duration_since(last_occlusion_check)
                            >= OCCLUSION_CHECK_INTERVAL
                        {
                            last_occlusion_check = tick_now;
                            #[cfg(target_os = "windows")]
                            {
                                ui_occluded = win_timer::is_window_occluded_by_foreground(
                                    robs_hwnd.load(Ordering::Relaxed),
                                );
                            }
                        }
                        let is_minimized = ui_minimized.load(Ordering::Relaxed);
                        let is_hidden = is_minimized || ui_occluded;

                        let dt_sec = clamp_dt_sec(
                            tick_now.saturating_duration_since(last_tick).as_secs_f32(),
                        );
                        last_tick = tick_now;
                        let mut desired_fps_now = 60.0_f64;
                        let mut preview_enabled_now = true;
                        let mut any_output_now = output_active_last;
                        let mut video_gen_now = last_painted_video_gen;
                        if let Some(mut rt) = rt_arc.try_lock_for(Duration::from_millis(12)) {
                            // Keep video thread target FPS synchronized with profile even while unfocused/minimized.
                            let (desired_fps, mut any_output, preview_enabled, mut icon_status) = {
                                let eng = rt.engine.read();
                                let rec = eng.recording && !eng.recording_paused;
                                let out = rec
                                    || eng.streaming
                                    || eng.replay_buffer_active
                                    || eng.virtual_cam_active;
                                let icon = AppIconStatus::from_output_state(
                                    eng.recording,
                                    eng.recording_paused,
                                    eng.streaming,
                                );
                                (
                                    eng.profile.video.fps(),
                                    out,
                                    eng.global.ui.preview_enabled,
                                    icon,
                                )
                            };
                            desired_fps_now = desired_fps;
                            preview_enabled_now = preview_enabled;
                            let desired_period = FramePacer::target_period(desired_fps);
                            period_clone.store(
                                clamp_wakeup_period_ns(desired_period),
                                Ordering::Relaxed,
                            );
                            if !any_output && is_minimized {
                                rt.set_capture_period_override_ns(
                                    IDLE_MINIMIZED_VIDEO_PERIOD.as_nanos() as u64,
                                );
                            } else {
                                rt.set_capture_period_override_ns(
                                    desired_period.as_nanos() as u64,
                                );
                            }

                            rt.set_preview_hidden(is_minimized || !preview_enabled);
                            rt.tick_and_render(dt_sec, None);
                            video_gen_now = rt.video_frame_generation();

                            if !is_focused
                                && tick_now.saturating_duration_since(last_bg_hotkey_poll)
                                    >= BACKGROUND_HOTKEY_POLL_INTERVAL
                            {
                                last_bg_hotkey_poll = tick_now;
                                if let Some(ref hk_arc) = hotkeys {
                                    if let Some(mut hk) = hk_arc.try_lock() {
                                        hk.poll_background(&mut rt);
                                    }
                                }
                                // Immediately re-read output & icon state after background hotkey
                                // dispatch so starting 240 FPS recording from inside a game takes
                                // effect on this exact tick with zero extra sleep latency.
                                let (post_out, post_icon) = {
                                    let eng = rt.engine.read();
                                    let rec = eng.recording && !eng.recording_paused;
                                    let out = rec
                                        || eng.streaming
                                        || eng.replay_buffer_active
                                        || eng.virtual_cam_active;
                                    let icon = AppIconStatus::from_output_state(
                                        eng.recording,
                                        eng.recording_paused,
                                        eng.streaming,
                                    );
                                    (out, icon)
                                };
                                if post_out && !any_output {
                                    rt.set_capture_period_override_ns(
                                        desired_period.as_nanos() as u64,
                                    );
                                    next_wake = tick_now;
                                }
                                any_output = post_out;
                                icon_status = post_icon;
                            }

                            output_active_last = any_output;
                            any_output_now = any_output;

                            // Hold 1 ms Windows timer resolution while actively recording/streaming/replay
                            // so waitable timers stay accurate, while keeping thread priority NORMAL so
                            // ROBS never preempts foreground 3D game render threads (e.g. Minecraft).
                            if any_output {
                                if active_timer_res.is_none() {
                                    active_timer_res = Some(HighResTimerGuard::acquire());
                                }
                            } else if active_timer_res.is_some() {
                                active_timer_res = None;
                            }

                            // Update OS taskbar & window icon immediately on recording/pause/live
                            // transitions even when ROBS is minimized or behind a fullscreen game.
                            if icon_status != last_bg_icon_status {
                                last_bg_icon_status = icon_status;
                                if let Some(ref icons) = app_icons {
                                    icons.apply(
                                        robs_hwnd.load(Ordering::Relaxed),
                                        &ctx,
                                        icon_status,
                                    );
                                }
                            }
                        }

                        // Dirty-driven smart UI repaint cadence:
                        // - Minimized or completely occluded behind a fullscreen game on the same
                        //   monitor: 0 Hz (ZERO DWM swapchain presents while gaming).
                        // - Preview disabled: 10 Hz (timers & audio meters only).
                        // - Unfocused & visible (e.g. on 2nd monitor, idle OR recording): smooth
                        //   60 Hz when new frames arrive (3x smoother than 20 Hz, zero laggy preview!)
                        //   and 15 Hz when static so it never steals GPU/DWM from games.
                        // - Focused & visible with NEW captured pixels: up to 120 Hz while recording
                        //   (leaving maximum GPU headroom for games) or full native Hz when idle.
                        // - Focused & visible on a static desktop: 15 Hz (~2% idle CPU).
                        let has_new_video = video_gen_now != last_painted_video_gen;
                        let since_repaint = tick_now.saturating_duration_since(last_ui_repaint);
                        let should_repaint = if is_hidden {
                            false
                        } else if !preview_enabled_now {
                            since_repaint >= UI_PREVIEW_DISABLED_REPAINT_INTERVAL
                        } else if !is_focused {
                            if has_new_video {
                                since_repaint >= UI_UNFOCUSED_PREVIEW_REPAINT_INTERVAL
                            } else {
                                since_repaint >= UI_STATIC_IDLE_REPAINT_INTERVAL
                            }
                        } else if has_new_video {
                            if any_output_now {
                                since_repaint >= UI_RECORDING_FOCUSED_REPAINT_INTERVAL
                            } else {
                                desired_fps_now <= 300.0
                                    || since_repaint >= UI_MAX_PREVIEW_REPAINT_INTERVAL
                            }
                        } else {
                            since_repaint >= UI_STATIC_IDLE_REPAINT_INTERVAL
                        };
                        if should_repaint {
                            last_ui_repaint = tick_now;
                            last_painted_video_gen = video_gen_now;
                            ctx.request_repaint();
                        }
                    } else {
                        ctx.request_repaint();
                    }
                }
            });

        let worker = worker.ok();
        #[cfg(target_os = "windows")]
        let stop_event = if worker.is_some() {
            stop_event
        } else {
            if let Some(ev) = stop_event {
                // SAFETY: Worker never started, so close the unused event handle immediately.
                unsafe {
                    let _ = win_timer::CloseHandle(ev.0);
                }
            }
            None
        };

        Self {
            #[cfg(test)]
            epoch,
            target_period_ns,
            #[cfg(test)]
            next_deadline_ns,
            stop,
            #[cfg(target_os = "windows")]
            stop_event,
            fallback_wake,
            worker,
        }
    }

    /// Returns `true` while the background wakeup thread is active.
    #[must_use]
    fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    /// Updates the target frame period shared with the wakeup thread.
    fn set_target_period(&self, period: Duration) {
        self.target_period_ns
            .store(clamp_wakeup_period_ns(period), Ordering::Relaxed);
    }

    /// Publishes the UI thread's next [`FramePacer`] deadline so the wakeup thread stays in phase.
    #[cfg(test)]
    fn publish_next_deadline(&self, deadline: Instant) {
        let offset_ns =
            u64::try_from(deadline.saturating_duration_since(self.epoch).as_nanos()).unwrap_or(0);
        if offset_ns != 0 {
            self.next_deadline_ns.store(offset_ns, Ordering::Release);
        }
    }

    /// Signals shutdown, wakes the parked timer thread immediately, and joins it cleanly.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(target_os = "windows")]
        if let Some(ev) = self.stop_event {
            // SAFETY: `stop_event` is a valid manual-reset event handle not yet closed.
            unsafe {
                let _ = win_timer::SetEvent(ev.0);
            }
        }
        {
            let _guard = self.fallback_wake.0.lock();
            self.fallback_wake.1.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        #[cfg(target_os = "windows")]
        if let Some(ev) = self.stop_event.take() {
            // SAFETY: Worker thread has already been joined, so no other references remain.
            unsafe {
                let _ = win_timer::CloseHandle(ev.0);
            }
        }
    }
}

impl Drop for FrameWakeupThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Non-blocking drift-compensating phase-locked FPS pacer that enforces a strict `target_fps`
/// ceiling without ever sleeping or spinning inside the UI event loop.
///
/// Extra `WM_MOUSEMOVE` / UI repaints render immediately at full input rate without ticking
/// `StudioRuntime::tick_and_render` early, keeping mouse responsiveness lag-free while locking
/// average compositor cadence onto exact `target_fps` (up to `240.00 FPS`) even under OS timer
/// wakeup jitter.
struct FramePacer {
    _timer_guard: Option<HighResTimerGuard>,
    next_deadline: Option<Instant>,
    last_tick: Option<Instant>,
}

impl FramePacer {
    fn new() -> Self {
        Self {
            _timer_guard: Some(HighResTimerGuard::acquire()),
            next_deadline: None,
            last_tick: None,
        }
    }

    /// Lightweight fallback pacer that does not raise the global OS timer tick (`timeBeginPeriod(1)`)
    /// when `FrameWakeupThread` already uses `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`.
    fn new_passive() -> Self {
        Self {
            _timer_guard: None,
            next_deadline: None,
            last_tick: None,
        }
    }

    /// Computes the frame interval for `target_fps`, clamped to `[1.0, 240.0]` Hz (default `60.0`).
    #[must_use]
    fn target_period(target_fps: f64) -> Duration {
        let fps = if target_fps.is_finite() && target_fps > 0.0 {
            target_fps.clamp(1.0, MAX_PACER_FPS)
        } else {
            60.0
        };
        Duration::from_secs_f64(1.0 / fps)
    }

    /// Returns `true` if `StudioRuntime::tick_and_render` has run at least once.
    #[must_use]
    fn has_ticked_once(&self) -> bool {
        self.last_tick.is_some()
    }

    /// Returns `true` when the runtime should advance and render a new video frame at `now`.
    ///
    /// Permits a small [`EARLY_WAKE_TOLERANCE`] (250 µs, capped to `target_period / 4`) so a
    /// wakeup arriving slightly early does not waste an entire extra OS wait cycle, while
    /// [`Self::mark_ticked`] preserves strict long-term phase lock.
    #[must_use]
    fn should_tick(&self, now: Instant, target_period: Duration) -> bool {
        let Some(deadline) = self.next_deadline else {
            return true;
        };
        let tolerance = EARLY_WAKE_TOLERANCE.min(target_period / 4);
        now + tolerance >= deadline
    }

    /// Records a completed runtime tick at `now` and advances the next deadline using
    /// drift-compensating phase-locked scheduling.
    ///
    /// - Advances `prev_deadline + target_period` so positive OS wakeup jitter is absorbed on the
    ///   next frame instead of accumulating FPS drift.
    /// - If `now` is more than `2 * target_period` past `prev_deadline` (e.g. window drag, sleep,
    ///   or debugger pause), resyncs cleanly to `now + target_period` without burst-flooding.
    /// - Clamps slightly late wakeups so the deadline never lags more than `target_period` behind
    ///   `now`.
    fn mark_ticked(&mut self, now: Instant, target_period: Duration) -> Instant {
        self.last_tick = Some(now);
        let next = match self.next_deadline {
            None => now + target_period,
            Some(prev_deadline) => {
                let max_stall = target_period.saturating_mul(2);
                if now.saturating_duration_since(prev_deadline) > max_stall {
                    now + target_period
                } else {
                    let advanced = prev_deadline + target_period;
                    let earliest_allowed = now.checked_sub(target_period).unwrap_or(now);
                    advanced.max(earliest_allowed)
                }
            }
        };
        self.next_deadline = Some(next);
        next
    }

    /// Clamps any existing future deadline when the user increases `target_fps` at runtime so the
    /// faster cadence takes effect immediately.
    fn on_target_period_changed(&mut self, now: Instant, target_period: Duration) {
        if let Some(deadline) = &mut self.next_deadline {
            let cap = now + target_period;
            if *deadline > cap {
                *deadline = cap;
            }
        }
    }

    /// Returns the non-blocking delay to pass to [`egui::Context::request_repaint_after`].
    #[must_use]
    fn remaining_until_next(&self, now: Instant, target_period: Duration) -> Duration {
        match self.next_deadline {
            Some(deadline) => deadline.saturating_duration_since(now).min(target_period),
            None => Duration::ZERO,
        }
    }
}

/// Resolved dock entry ready for layout splitting inside one of the 4 dock areas.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedDock {
    kind: DockKind,
    weight: f32,
    order: usize,
}

/// Grouping of visible docks across the 4 OBS main window dock areas.
#[derive(Clone, Debug, Default, PartialEq)]
struct DockAreaGroups {
    left: Vec<ResolvedDock>,
    right: Vec<ResolvedDock>,
    top: Vec<ResolvedDock>,
    bottom: Vec<ResolvedDock>,
}

/// Action triggered by a dock card header button (close or cycle area).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockCardAction {
    Close(DockKind),
    CycleArea(DockKind),
}

/// Root ROBS desktop Studio application owned by `eframe`.
pub struct RobsApp {
    /// Backend runtime coordinating `StudioEngine`, GPU compositor, audio, outputs, and WebSocket,
    /// shared cleanly between the UI thread and the dedicated high-priority `robs-video-thread`.
    pub runtime: Arc<Mutex<StudioRuntime>>,
    /// Frontend UI state (dock visibility, preview viewport, modal dialogs, status notifications).
    pub ui_state: UiState,
    /// Global OS-wide and in-app OBS hotkey polling and action dispatcher.
    hotkey_dispatcher: Arc<Mutex<HotkeyDispatcher>>,
    /// Tracks whether the ROBS Studio window currently has OS focus (controls UI repaint cadence).
    ui_focused: Arc<AtomicBool>,
    /// Tracks whether the ROBS Studio window is currently minimized (throttles UI repaints).
    ui_minimized: Arc<AtomicBool>,
    /// Cached native Win32 HWND of ROBS Studio for occlusion detection behind fullscreen games.
    robs_hwnd: Arc<AtomicIsize>,
    /// Pre-built idle / recording-active / recording-paused taskbar & window icons.
    app_icons: Arc<AppIconSet>,
    /// Most recently applied taskbar/window icon status to avoid redundant `WM_SETICON` calls.
    last_icon_status: AppIconStatus,
    /// Last HWND onto which `last_icon_status` was applied so frame-1 HWND discovery syncs immediately.
    last_icon_hwnd: isize,
    /// Timestamp of the previous fallback runtime frame tick (only used if video thread unavailable).
    last_frame: Instant,
    /// Non-blocking FPS pacer enforcing the configured `profile.video.fps()` ceiling.
    frame_pacer: FramePacer,
    /// Dedicated background video/compositor/recording thread running independently of window focus.
    wakeup_thread: FrameWakeupThread,
    /// Most recently applied target frame period to avoid redundant atomic updates.
    last_target_period: Duration,
    /// Tracks whether `runtime.init_gpu` has succeeded against the active `wgpu` render state.
    gpu_initialized: bool,
    /// Most recently applied theme family name to avoid redundant theme rebuilds.
    last_theme: String,
    /// Most recently applied theme style/variant name to avoid redundant theme rebuilds.
    last_theme_variant: String,
    /// Most recently applied UI spacing density to avoid redundant theme rebuilds.
    last_density: UiDensity,
    /// Most recently applied UI font scale multiplier to avoid redundant theme rebuilds.
    last_font_scale: f32,
    /// Most recently applied UI display language to detect window title updates.
    last_language: UiLanguage,
    /// Most recently applied profile name for zero-allocation window title change detection.
    last_profile_name: String,
    /// Most recently applied scene collection name for zero-allocation window title checks.
    last_collection_name: String,
    /// Most recently sent OS window title to avoid redundant `ViewportCommand::Title` updates.
    last_window_title: String,
    /// Fingerprint of the most recently observed `(global, profile, collection)` config state.
    last_config_hash: u64,
    /// Timestamp of the last periodic config-hash poll (throttled so UI stays zero-overhead).
    last_config_check: Instant,
    /// When the config state first diverged from the last saved snapshot (debounced auto-save).
    config_dirty_since: Option<Instant>,
}

impl RobsApp {
    /// Constructs [`RobsApp`], applies the Yami dark theme, auto-syncs any legacy OBS `DockState`
    /// layout from `%APPDATA%\obs-studio\user.ini` when no layout is saved yet, initializes the
    /// `wgpu` compositor when available, and displays a startup or migration status banner.
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cleanup_old_executable();
        let mut runtime = StudioRuntime::new();

        // Auto-sync the user's exact OBS Studio dock layout and mixer orientation on startup
        // whenever no ROBS dock layout has been saved yet.
        let layout_is_empty = runtime
            .engine
            .read()
            .global
            .ui
            .dock_layout
            .placements
            .is_empty();
        if layout_is_empty {
            if let Some((dock_layout, mixer_vertical)) =
                robs_migrate::load_obs_ui_layout_from_default()
            {
                if !dock_layout.placements.is_empty() {
                    let global_snapshot = {
                        let mut eng = runtime.engine.write();
                        eng.global.ui.dock_layout = dock_layout;
                        eng.global.ui.mixer_vertical = mixer_vertical;
                        eng.global.clone()
                    };
                    let _ = std::fs::create_dir_all(&runtime.config_dir);
                    let global_path = runtime.config_dir.join("global.toml");
                    let _ = save_toml_atomic(&global_path, &global_snapshot);
                }
            }
        }

        let (
            mut initial_ui_cfg,
            initial_dock_layout,
            initial_target_fps,
            profile_name,
            collection_name,
            enable_auto_updates,
            initial_language,
        ) = {
            let eng = runtime.engine.read();
            (
                eng.global.ui.clone(),
                eng.global.ui.dock_layout.clone(),
                eng.profile.video.fps(),
                eng.profile.name.clone(),
                eng.collection.name.clone(),
                eng.global.enable_auto_updates,
                UiLanguage::from_code(&eng.global.language),
            )
        };
        initial_ui_cfg.font_scale = clamp_font_scale(initial_ui_cfg.font_scale);

        apply_obs_theme(&cc.egui_ctx, &initial_ui_cfg);
        set_active_language(&cc.egui_ctx, initial_language);

        let initial_title =
            format_window_title_localized(&profile_name, &collection_name, initial_language);
        cc.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(initial_title.clone()));

        let gpu_initialized = if let Some(ref render_state) = cc.wgpu_render_state {
            runtime.init_gpu(render_state);
            true
        } else {
            false
        };

        let initial_dock_state = build_initial_dock_state(&initial_dock_layout);
        let mut ui_state = UiState::new(initial_dock_state);
        let banner = format_startup_banner_localized(
            runtime.auto_migrated_report.as_ref(),
            initial_language,
        );
        ui_state.set_status(banner);
        if enable_auto_updates {
            ui_state.updater.check_for_updates(true);
        }

        let initial_target_period = FramePacer::target_period(initial_target_fps);
        let initial_config_hash = runtime.config_state_hash();
        // Ensure a fresh config directory has `global.toml`, profile, and scene collection on
        // disk right away so settings survive even an abrupt first-session reboot.
        if !runtime.config_dir.join("global.toml").is_file() {
            runtime.save_all_async();
        }
        let runtime = Arc::new(Mutex::new(runtime));
        let hotkey_dispatcher = Arc::new(Mutex::new(HotkeyDispatcher::new()));
        let ui_focused = Arc::new(AtomicBool::new(true));
        let ui_minimized = Arc::new(AtomicBool::new(false));
        let robs_hwnd = Arc::new(AtomicIsize::new(0));
        let app_icons = Arc::new(AppIconSet::new());
        let wakeup_thread = FrameWakeupThread::spawn_video_loop(
            cc.egui_ctx.clone(),
            initial_target_period,
            Arc::clone(&runtime),
            Arc::clone(&hotkey_dispatcher),
            Arc::clone(&ui_focused),
            Arc::clone(&ui_minimized),
            Arc::clone(&robs_hwnd),
            Arc::clone(&app_icons),
        );

        Self {
            runtime,
            ui_state,
            hotkey_dispatcher,
            ui_focused,
            ui_minimized,
            robs_hwnd,
            app_icons,
            last_icon_status: AppIconStatus::Idle,
            last_icon_hwnd: 0,
            last_frame: Instant::now(),
            frame_pacer: if wakeup_thread.worker.is_some() {
                FramePacer::new_passive()
            } else {
                FramePacer::new()
            },
            wakeup_thread,
            last_target_period: initial_target_period,
            gpu_initialized,
            last_theme: initial_ui_cfg.theme,
            last_theme_variant: initial_ui_cfg.theme_variant,
            last_density: initial_ui_cfg.density,
            last_font_scale: initial_ui_cfg.font_scale,
            last_language: initial_language,
            last_profile_name: profile_name,
            last_collection_name: collection_name,
            last_window_title: initial_title,
            last_config_hash: initial_config_hash,
            last_config_check: Instant::now(),
            config_dirty_since: None,
        }
    }

    /// Synchronizes dock visibility toggles modified by the `Docks` / `View` menus in
    /// `self.ui_state.dock_state` back into `engine.global.ui.dock_layout.placements`.
    ///
    /// Fast-paths under a read lock so steady-state frames never acquire a write lock.
    fn sync_dock_visibility_from_menu(
        runtime: &StudioRuntime,
        ui_state: &UiState,
    ) {
        let open_flags: [(DockKind, bool); 6] = DockKind::ALL
            .map(|kind| (kind, ui_state.dock_state.find_tab(&kind).is_some()));

        let needs_sync = {
            let eng = runtime.engine.read();
            let placements = &eng.global.ui.dock_layout.placements;
            if placements.is_empty() {
                return;
            }
            open_flags.iter().any(|&(kind, is_open)| {
                match placements
                    .iter()
                    .find(|p| dock_kind_from_key(&p.kind) == Some(kind))
                {
                    Some(existing) => existing.visible != is_open,
                    None => is_open,
                }
            })
        };
        if !needs_sync {
            return;
        }

        let mut eng = runtime.engine.write();
        let placements = &mut eng.global.ui.dock_layout.placements;
        if placements.is_empty() {
            return;
        }

        for (kind, is_open) in open_flags {
            if let Some(existing) = placements
                .iter_mut()
                .find(|p| dock_kind_from_key(&p.kind) == Some(kind))
            {
                existing.visible = is_open;
            } else if is_open {
                let next_order = placements
                    .iter()
                    .map(|p| p.order)
                    .max()
                    .map_or(0, |o| o.saturating_add(1));
                placements.push(DockPlacement {
                    kind: dock_key_for_kind(kind).to_owned(),
                    area: default_area_for_kind(kind),
                    visible: true,
                    order: next_order,
                    size_px: default_size_weight_for_kind(kind),
                });
            }
        }
    }

    /// Applies a dock card header action (close or move to next dock area).
    fn apply_dock_card_action(
        runtime: &StudioRuntime,
        ui_state: &mut UiState,
        action: DockCardAction,
        lang: UiLanguage,
    ) {
        match action {
            DockCardAction::Close(kind) => {
                if let Some(path) = ui_state.dock_state.find_tab(&kind) {
                    ui_state.dock_state.remove_tab(path);
                }
                let mut eng = runtime.engine.write();
                for placement in &mut eng.global.ui.dock_layout.placements {
                    if dock_kind_from_key(&placement.kind) == Some(kind) {
                        placement.visible = false;
                    }
                }
                let title = tr(lang, kind.title());
                ui_state.set_status(if lang.is_zh() {
                    format!("已隐藏“{title}”停靠窗口（可在“停靠窗口”菜单恢复）")
                } else {
                    format!("Hidden '{title}' dock (restore in Docks menu)")
                });
            }
            DockCardAction::CycleArea(kind) => {
                let next_area = {
                    let mut eng = runtime.engine.write();
                    let placements = &mut eng.global.ui.dock_layout.placements;
                    if placements.is_empty() {
                        seed_default_placements(placements, &ui_state.dock_state);
                    }
                    if let Some(p) = placements
                        .iter_mut()
                        .find(|p| dock_kind_from_key(&p.kind) == Some(kind))
                    {
                        p.area = next_dock_area(p.area);
                        p.visible = true;
                        p.area
                    } else {
                        let next_order = placements
                            .iter()
                            .map(|p| p.order)
                            .max()
                            .map_or(0, |o| o.saturating_add(1));
                        let area = DockAreaPosition::Left;
                        placements.push(DockPlacement {
                            kind: dock_key_for_kind(kind).to_owned(),
                            area,
                            visible: true,
                            order: next_order,
                            size_px: default_size_weight_for_kind(kind),
                        });
                        area
                    }
                };
                let title = tr(lang, kind.title());
                let area_label = tr(lang, dock_area_label(next_area));
                ui_state.set_status(if lang.is_zh() {
                    format!("已将“{title}”停靠窗口移至{area_label}")
                } else {
                    format!("Moved '{title}' dock to {area_label}")
                });
            }
        }
    }

    /// Renders a list of OBS Yami rounded dock cards inside a strictly bounded, clipped rect.
    fn render_dock_cards_in_area(
        runtime: &mut StudioRuntime,
        ui_state: &mut UiState,
        ui: &mut egui::Ui,
        area_salt: &str,
        docks: &[ResolvedDock],
        horizontal: bool,
        docks_locked: bool,
        pending_actions: &mut Vec<DockCardAction>,
    ) {
        let area_rect = ui.available_rect_before_wrap();
        ui.allocate_rect(area_rect, Sense::hover());

        let mut area_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(area_salt)
                .max_rect(area_rect),
        );
        area_ui.set_clip_rect(area_rect);

        let weights: Vec<f32> = docks.iter().map(|d| d.weight).collect();
        let card_rects = compute_card_rects(area_rect, &weights, horizontal, DOCK_CARD_GAP);

        for (dock, card_rect) in docks.iter().zip(card_rects) {
            if card_rect.width() < 24.0 || card_rect.height() < DOCK_HEADER_HEIGHT + 8.0 {
                continue;
            }
            if let Some(action) = render_dock_card(
                &mut area_ui,
                card_rect,
                dock.kind,
                docks_locked,
                runtime,
                ui_state,
            ) {
                pending_actions.push(action);
            }
        }
    }
}

impl eframe::App for RobsApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (focused, minimized) = ctx.input(|i| {
            let vp = i.viewport();
            (vp.focused.unwrap_or(true), vp.minimized.unwrap_or(false))
        });
        self.ui_focused.store(focused, Ordering::Relaxed);
        self.ui_minimized.store(minimized, Ordering::Relaxed);
        #[cfg(target_os = "windows")]
        {
            if focused {
                let hwnd = win_timer::current_foreground_if_owned();
                if hwnd != 0 {
                    self.robs_hwnd.store(hwnd, Ordering::Relaxed);
                }
            } else if self.robs_hwnd.load(Ordering::Relaxed) == 0 {
                let hwnd = win_timer::find_own_main_hwnd();
                if hwnd != 0 {
                    self.robs_hwnd.store(hwnd, Ordering::Relaxed);
                }
            }
        }

        let mut runtime = self.runtime.lock();

        // Lazy-initialize GPU resources if render state was unavailable during CreationContext.
        if !self.gpu_initialized {
            if let Some(render_state) = frame.wgpu_render_state() {
                runtime.init_gpu(render_state);
                self.gpu_initialized = true;
            }
        } else {
            // Safely handle canvas/output dimension changes on the UI thread where egui texture
            // bindings can be updated atomically before painting.
            runtime.sync_compositor_dimensions(frame.wgpu_render_state());
        }

        // Snapshot UI layout preferences, appearance signature, active language, target FPS cap,
        // and detect title bar changes with zero per-frame String allocations in the steady state.
        let preview_override = preview_theme_override(&ctx);
        let preview_lang_override = preview_language_override(&ctx);
        let (
            show_status_bar,
            docks_locked,
            target_fps,
            effective_lang,
            updated_title_parts,
            updated_appearance,
        ) = {
            let eng = runtime.engine.read();
            let ui_cfg = &eng.global.ui;
            let effective_lang = preview_lang_override
                .unwrap_or_else(|| UiLanguage::from_code(&eng.global.language));
            let title_changed = eng.profile.name.as_str() != self.last_profile_name
                || eng.collection.name.as_str() != self.last_collection_name
                || effective_lang != self.last_language;
            let title_parts = if title_changed {
                Some((eng.profile.name.clone(), eng.collection.name.clone()))
            } else {
                None
            };
            let effective_appearance = preview_override.as_ref().unwrap_or(ui_cfg);
            let effective_scale = clamp_font_scale(effective_appearance.font_scale);
            let appearance_changed = effective_appearance.theme.as_str() != self.last_theme
                || effective_appearance.theme_variant.as_str() != self.last_theme_variant
                || effective_appearance.density != self.last_density
                || should_reapply_font_scale(self.last_font_scale, effective_scale);
            let next_appearance = if appearance_changed {
                Some(UiConfig {
                    theme: effective_appearance.theme.clone(),
                    theme_variant: effective_appearance.theme_variant.clone(),
                    density: effective_appearance.density,
                    font_scale: effective_scale,
                    ..UiConfig::default()
                })
            } else {
                None
            };
            (
                ui_cfg.show_status_bar,
                ui_cfg.docks_locked,
                eng.profile.video.fps(),
                effective_lang,
                title_parts,
                next_appearance,
            )
        };
        set_active_language(&ctx, effective_lang);

        // Keep OS window title synchronized with active Profile, Scene Collection, and Language.
        if let Some((profile_name, collection_name)) = updated_title_parts {
            let desired_title =
                format_window_title_localized(&profile_name, &collection_name, effective_lang);
            self.last_profile_name = profile_name;
            self.last_collection_name = collection_name;
            self.last_language = effective_lang;
            if desired_title != self.last_window_title {
                self.last_window_title = desired_title.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title));
            }
        }

        // Keep native taskbar and titlebar icon badge synchronized with recording/pause/live state.
        let desired_icon_status = {
            let eng = runtime.engine.read();
            AppIconStatus::from_output_state(eng.recording, eng.recording_paused, eng.streaming)
        };
        let current_hwnd = self.robs_hwnd.load(Ordering::Relaxed);
        if desired_icon_status != self.last_icon_status
            || (current_hwnd != 0 && current_hwnd != self.last_icon_hwnd)
        {
            self.last_icon_status = desired_icon_status;
            self.last_icon_hwnd = current_hwnd;
            self.app_icons.apply(current_hwnd, &ctx, desired_icon_status);
        }

        // Reapply OBS theme whenever Theme, Style, Density, or Font Scale changes (including live
        // Settings preview, Apply/Cancel, or external MCP global-settings updates).
        if let Some(next_cfg) = updated_appearance {
            apply_obs_theme(&ctx, &next_cfg);
            self.last_theme = next_cfg.theme;
            self.last_theme_variant = next_cfg.theme_variant;
            self.last_density = next_cfg.density;
            self.last_font_scale = next_cfg.font_scale;
        }
        let palette = active_palette(&ctx);

        // Keep dedicated background video thread synchronized with user's configured target FPS.
        // Only fall back to UI-thread compositing if the background thread could not spawn.
        let now = Instant::now();
        let target_period = FramePacer::target_period(target_fps);
        if target_period != self.last_target_period {
            self.last_target_period = target_period;
            self.frame_pacer.on_target_period_changed(now, target_period);
            self.wakeup_thread.set_target_period(target_period);
        }
        if !self.wakeup_thread.is_running() && self.frame_pacer.should_tick(now, target_period) {
            let elapsed = now.saturating_duration_since(self.last_frame);
            let dt_sec = if self.frame_pacer.has_ticked_once() {
                clamp_dt_sec(elapsed.as_secs_f32())
            } else {
                clamp_dt_sec(target_period.as_secs_f32())
            };
            self.last_frame = now;
            let _ = self.frame_pacer.mark_ticked(now, target_period);
            runtime.tick_and_render(dt_sec, frame.wgpu_render_state());
        }

        // Surface any completed background MP4 finalization status toasts without blocking.
        while let Some(msg) = runtime.take_finalized_status() {
            self.ui_state.set_status(msg);
        }

        // Poll background GitHub Releases auto-updater without blocking the UI thread.
        let update_poll = self.ui_state.updater.poll();
        if update_poll.open_dialog {
            self.ui_state.show_updater = true;
        }
        if let Some(msg) = update_poll.status_message {
            let localized = if effective_lang.is_zh() {
                if let Some(tag) = msg.strip_prefix("Update available: ") {
                    format!("有可用更新：{tag}")
                } else if let Some(tag) = msg.strip_prefix("Hotfix update available: ") {
                    format!("有可用热修复更新：{tag}")
                } else if msg == "ROBS Studio is up to date" {
                    "ROBS Studio 已是最新版本".to_owned()
                } else if msg == "Update installed; restarting ROBS Studio..." {
                    "更新已安装，正在重启 ROBS Studio...".to_owned()
                } else {
                    msg
                }
            } else {
                msg
            };
            self.ui_state.set_status(localized);
        }
        if update_poll.close_app_for_restart {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // Dispatch global Studio shortcuts and OS-wide user-configured OBS hotkeys.
        handle_global_shortcuts(&ctx, &mut runtime, &mut self.ui_state);
        self.hotkey_dispatcher
            .lock()
            .poll_and_dispatch(&ctx, &mut runtime, &mut self.ui_state);

        // 1. Top Panel — 8-menu OBS Studio Menu Bar.
        egui::Panel::top("robs_menu_bar")
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::symmetric(6, 2)),
            )
            .show(ui, |ui| {
                render_menu_bar(&ctx, ui, &mut runtime, &mut self.ui_state);
            });

        // Reflect any Docks/View menu visibility changes into the persisted dock layout.
        Self::sync_dock_visibility_from_menu(&runtime, &self.ui_state);

        // 2. Bottom Panel — Fixed-height OBS Status Bar (shown when enabled).
        if show_status_bar {
            egui::Panel::bottom("robs_status_bar")
                .exact_size(STATUS_BAR_HEIGHT)
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_window)
                        .inner_margin(Margin::symmetric(8, 2)),
                )
                .show(ui, |ui| {
                    render_status_bar(ui, &runtime, &self.ui_state);
                });
        }

        // Resolve dock areas and read persisted area sizes under one short lock without cloning
        // `DockLayoutConfig` or its heap `String` placements every frame.
        let (groups, layout_top_h, layout_bottom_h, layout_left_w, layout_right_w) = {
            let eng = runtime.engine.read();
            let layout = &eng.global.ui.dock_layout;
            (
                resolve_dock_areas(layout, &self.ui_state.dock_state),
                layout.top_height,
                layout.bottom_height,
                layout.left_width,
                layout.right_width,
            )
        };
        let mut pending_actions: Vec<DockCardAction> = Vec::new();
        let mut resized_top: Option<f32> = None;
        let mut resized_bottom: Option<f32> = None;
        let mut resized_left: Option<f32> = None;
        let mut resized_right: Option<f32> = None;

        // 3. Multi-Area OBS Rounded Dock Cards (Top -> Bottom -> Left -> Right, matching Qt QMainWindow).
        if !groups.top.is_empty() {
            let default_h = sanitize_panel_size(
                layout_top_h,
                TOP_DOCK_DEFAULT_HEIGHT,
                TOP_DOCK_MIN_HEIGHT,
                TOP_DOCK_MAX_HEIGHT,
            );
            let resp = egui::Panel::top("robs_dock_area_top")
                .resizable(!docks_locked)
                .default_size(default_h)
                .min_size(TOP_DOCK_MIN_HEIGHT)
                .max_size(TOP_DOCK_MAX_HEIGHT)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_window)
                        .inner_margin(Margin::same(4)),
                )
                .show(ui, |ui| {
                    Self::render_dock_cards_in_area(
                        &mut runtime,
                        &mut self.ui_state,
                        ui,
                        "robs_dock_area_top_bounded",
                        &groups.top,
                        true,
                        docks_locked,
                        &mut pending_actions,
                    );
                });
            let measured = resp.response.rect.height();
            if (measured - layout_top_h).abs() > 1.0 {
                resized_top = Some(measured);
            }
        }

        if !groups.bottom.is_empty() {
            let default_h = sanitize_panel_size(
                layout_bottom_h,
                DOCKS_PANEL_DEFAULT_HEIGHT,
                DOCKS_PANEL_MIN_HEIGHT,
                DOCKS_PANEL_MAX_HEIGHT,
            );
            let resp = egui::Panel::bottom("robs_dock_area_bottom")
                .resizable(!docks_locked)
                .default_size(default_h)
                .min_size(DOCKS_PANEL_MIN_HEIGHT)
                .max_size(DOCKS_PANEL_MAX_HEIGHT)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_window)
                        .inner_margin(Margin::same(4)),
                )
                .show(ui, |ui| {
                    Self::render_dock_cards_in_area(
                        &mut runtime,
                        &mut self.ui_state,
                        ui,
                        "robs_dock_area_bottom_bounded",
                        &groups.bottom,
                        true,
                        docks_locked,
                        &mut pending_actions,
                    );
                });
            let measured = resp.response.rect.height();
            if (measured - layout_bottom_h).abs() > 1.0 {
                resized_bottom = Some(measured);
            }
        }

        if !groups.left.is_empty() {
            let default_w = sanitize_panel_size(
                layout_left_w,
                SIDE_DOCK_DEFAULT_WIDTH,
                SIDE_DOCK_MIN_WIDTH,
                SIDE_DOCK_MAX_WIDTH,
            );
            let resp = egui::Panel::left("robs_dock_area_left")
                .resizable(!docks_locked)
                .default_size(default_w)
                .min_size(SIDE_DOCK_MIN_WIDTH)
                .max_size(SIDE_DOCK_MAX_WIDTH)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_window)
                        .inner_margin(Margin::same(4)),
                )
                .show(ui, |ui| {
                    Self::render_dock_cards_in_area(
                        &mut runtime,
                        &mut self.ui_state,
                        ui,
                        "robs_dock_area_left_bounded",
                        &groups.left,
                        false,
                        docks_locked,
                        &mut pending_actions,
                    );
                });
            let measured = resp.response.rect.width();
            if (measured - layout_left_w).abs() > 1.0 {
                resized_left = Some(measured);
            }
        }

        if !groups.right.is_empty() {
            let default_w = sanitize_panel_size(
                layout_right_w,
                SIDE_DOCK_DEFAULT_WIDTH,
                SIDE_DOCK_MIN_WIDTH,
                SIDE_DOCK_MAX_WIDTH,
            );
            let resp = egui::Panel::right("robs_dock_area_right")
                .resizable(!docks_locked)
                .default_size(default_w)
                .min_size(SIDE_DOCK_MIN_WIDTH)
                .max_size(SIDE_DOCK_MAX_WIDTH)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_window)
                        .inner_margin(Margin::same(4)),
                )
                .show(ui, |ui| {
                    Self::render_dock_cards_in_area(
                        &mut runtime,
                        &mut self.ui_state,
                        ui,
                        "robs_dock_area_right_bounded",
                        &groups.right,
                        false,
                        docks_locked,
                        &mut pending_actions,
                    );
                });
            let measured = resp.response.rect.width();
            if (measured - layout_right_w).abs() > 1.0 {
                resized_right = Some(measured);
            }
        }

        // Persist user-dragged area sizes back to engine config without triggering layout feedback.
        if resized_top.is_some()
            || resized_bottom.is_some()
            || resized_left.is_some()
            || resized_right.is_some()
        {
            let mut eng = runtime.engine.write();
            let layout = &mut eng.global.ui.dock_layout;
            if let Some(h) = resized_top {
                layout.top_height = h;
            }
            if let Some(h) = resized_bottom {
                layout.bottom_height = h;
            }
            if let Some(w) = resized_left {
                layout.left_width = w;
            }
            if let Some(w) = resized_right {
                layout.right_width = w;
            }
        }

        for action in pending_actions {
            Self::apply_dock_card_action(&runtime, &mut self.ui_state, action, effective_lang);
        }

        // 4. Central Panel — Interactive GPU Preview / Studio Mode workspace.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::ZERO),
            )
            .show(ui, |ui| {
                render_preview_workspace(ui, &mut runtime, &mut self.ui_state);
            });

        // 5. Floating Dialogs (Settings, Properties, Filters, Advanced Audio, Transform, Importer, About, Updates).
        render_dialogs(&ctx, &mut runtime, &mut self.ui_state);
        render_updater_dialog(&ctx, &mut self.ui_state);

        // 5b. Debounced background config auto-save so any UI edit (scenes, sources, mixer,
        // docks, transforms, Studio Mode, hotkeys, profile settings) is safely flushed to disk
        // within ~2 seconds and survives sudden Windows reboots or crashes.
        let save_poll_now = Instant::now();
        let output_busy = {
            let eng = runtime.engine.read();
            eng.recording || eng.streaming
        };
        let poll_interval = if output_busy {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(750)
        };
        if save_poll_now.saturating_duration_since(self.last_config_check) >= poll_interval {
            self.last_config_check = save_poll_now;
            let current_hash = runtime.config_state_hash();
            if current_hash != self.last_config_hash {
                self.last_config_hash = current_hash;
                self.config_dirty_since = Some(save_poll_now);
            }
        }
        if let Some(dirty_since) = self.config_dirty_since {
            if save_poll_now.saturating_duration_since(dirty_since) >= Duration::from_secs(2) {
                self.config_dirty_since = None;
                runtime.save_all_async();
            }
        }

        // 6. Schedule fallback repaint only if the background video thread is unavailable.
        if !self.wakeup_thread.is_running() {
            let remaining = self
                .frame_pacer
                .remaining_until_next(Instant::now(), target_period);
            ctx.request_repaint_after(remaining);
        }
    }

    fn on_exit(&mut self) {
        self.wakeup_thread.stop();
        self.runtime.lock().shutdown();
    }
}

/// Renders a single authentic OBS rounded dock card (`bg_base` fill, 6px radius, 1px `grey5`
/// border) with a sleek 26px header strip and strictly clipped body hosting `render_dock_by_kind`.
fn render_dock_card(
    parent_ui: &mut egui::Ui,
    card_rect: Rect,
    kind: DockKind,
    docks_locked: bool,
    runtime: &mut StudioRuntime,
    ui_state: &mut UiState,
) -> Option<DockCardAction> {
    let palette = active_palette(parent_ui.ctx());
    let rounding = CornerRadius::same(6);
    let header_rounding = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };

    let painter = parent_ui.painter();
    // In OBS Grey/Classic themes where `bg_window` is lighter than recessed list `bg_base`,
    // Transitions and Controls dock bodies match `bg_window` while Scenes/Sources/Mixer stay dark `bg_base`.
    let classic_panel_fill = palette.is_dark
        && palette.bg_window.r() > palette.bg_base.r()
        && matches!(kind, DockKind::Transitions | DockKind::Controls | DockKind::Stats);
    let card_body_fill = if classic_panel_fill {
        palette.bg_window
    } else {
        palette.bg_base
    };
    painter.rect_filled(card_rect, rounding, card_body_fill);

    let header_bottom = (card_rect.min.y + DOCK_HEADER_HEIGHT).min(card_rect.max.y);
    let header_rect = Rect::from_min_max(card_rect.min, Pos2::new(card_rect.max.x, header_bottom));
    painter.rect_filled(header_rect, header_rounding, palette.dock_header_bg);
    painter.line_segment(
        [
            Pos2::new(card_rect.min.x + 1.0, header_bottom),
            Pos2::new(card_rect.max.x - 1.0, header_bottom),
        ],
        Stroke::new(1.0, palette.grey5),
    );

    // Header strip contents (bold title on left, subtle Undock & Close controls on right).
    let mut action = None;
    let header_inner = Rect::from_min_max(
        Pos2::new(header_rect.min.x + 9.0, header_rect.min.y + 2.0),
        Pos2::new(
            (header_rect.max.x - 5.0).max(header_rect.min.x + 9.0),
            (header_rect.max.y - 2.0).max(header_rect.min.y + 2.0),
        ),
    );
    let mut header_ui = parent_ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("robs_dock_header", kind))
            .max_rect(header_inner),
    );
    header_ui.set_clip_rect(header_rect);
    let lang = active_language(header_ui.ctx());
    header_ui.horizontal_centered(|ui| {
        ui.label(
            egui::RichText::new(tr(lang, kind.title()))
                .strong()
                .color(palette.text)
                .size(12.5),
        );

        if !docks_locked {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if dock_header_close_button(ui, Vec2::splat(18.0)).clicked() {
                    action = Some(DockCardAction::Close(kind));
                }
                if flat_icon_button(
                    ui,
                    Vec2::splat(18.0),
                    Icon::Undock,
                    palette.text_muted,
                    tr(lang, "Move dock to next area"),
                )
                .clicked()
                {
                    action = Some(DockCardAction::CycleArea(kind));
                }
            });
        }
    });

    // Strictly bounded and clipped dock body rect below the header strip.
    let body_min_x = (card_rect.min.x + 6.0).min(card_rect.max.x);
    let body_max_x = (card_rect.max.x - 6.0).max(body_min_x);
    let body_min_y = (header_bottom + 4.0).min(card_rect.max.y);
    let body_max_y = (card_rect.max.y - 5.0).max(body_min_y);
    let body_rect = Rect::from_min_max(
        Pos2::new(body_min_x, body_min_y),
        Pos2::new(body_max_x, body_max_y),
    );

    if body_rect.width() > 4.0 && body_rect.height() > 4.0 {
        let mut body_ui = parent_ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("robs_dock_body", kind))
                .max_rect(body_rect),
        );
        body_ui.set_clip_rect(body_rect);
        render_dock_by_kind(&mut body_ui, kind, runtime, ui_state);
    }

    // Crisp outer 1px themed border around the rounded OBS card.
    parent_ui.painter().rect_stroke(
        card_rect,
        rounding,
        Stroke::new(1.0, palette.grey5),
        StrokeKind::Inside,
    );

    action
}

/// Renders a crisp borderless OBS dock header close (`×`) button using pure vector lines.
fn dock_header_close_button(ui: &mut egui::Ui, size: Vec2) -> egui::Response {
    let palette = active_palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let rounding = CornerRadius::same(4);
        let icon_color = if response.is_pointer_button_down_on() {
            ui.painter().rect_filled(rect, rounding, palette.red);
            palette.text_on_primary
        } else if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect, rounding, palette.input_bg);
            palette.text
        } else {
            palette.text_muted
        };

        let inset = (rect.width().min(rect.height()) * 0.30).max(4.0);
        let inner = rect.shrink(inset);
        let stroke = Stroke::new(1.4, icon_color);
        ui.painter()
            .line_segment([inner.left_top(), inner.right_bottom()], stroke);
        ui.painter()
            .line_segment([inner.right_top(), inner.left_bottom()], stroke);
    }
    response.on_hover_text(tr(active_language(ui.ctx()), "Close dock"))
}

/// Builds the initial [`egui_dock::DockState`] reflecting visible docks from `layout` so the
/// `Docks` menu checkboxes start accurately synced with migrated OBS dock visibility.
#[must_use]
fn build_initial_dock_state(layout: &DockLayoutConfig) -> egui_dock::DockState<DockKind> {
    if layout.placements.is_empty() {
        return default_dock_state();
    }

    let mut visible_kinds = Vec::new();
    for placement in &layout.placements {
        if !placement.visible {
            continue;
        }
        if let Some(kind) = dock_kind_from_key(&placement.kind) {
            if !visible_kinds.contains(&kind) {
                visible_kinds.push(kind);
            }
        }
    }
    egui_dock::DockState::new(visible_kinds)
}

/// Resolves visible docks grouped by [`DockAreaPosition`] and sorted by `order`.
///
/// Falls back to the classic 5-dock OBS bottom row (`[Scenes, Sources, AudioMixer, Transitions,
/// Controls]` with weights `[0.18, 0.20, 0.28, 0.16, 0.18]`, filtered by `dock_state` visibility,
/// plus `Stats` on the right when toggled on) when `layout.placements` is empty.
#[must_use]
fn resolve_dock_areas(
    layout: &DockLayoutConfig,
    dock_state: &egui_dock::DockState<DockKind>,
) -> DockAreaGroups {
    let mut groups = DockAreaGroups::default();

    if layout.placements.is_empty() {
        for (order, &(kind, weight)) in FALLBACK_BOTTOM_DOCKS.iter().enumerate() {
            if dock_state.find_tab(&kind).is_some() {
                groups.bottom.push(ResolvedDock {
                    kind,
                    weight,
                    order,
                });
            }
        }
        if dock_state.find_tab(&DockKind::Stats).is_some() {
            groups.right.push(ResolvedDock {
                kind: DockKind::Stats,
                weight: 1.0,
                order: 0,
            });
        }
        return groups;
    }

    let mut seen = Vec::new();
    for placement in &layout.placements {
        if !placement.visible {
            continue;
        }
        let Some(kind) = dock_kind_from_key(&placement.kind) else {
            continue;
        };
        if seen.contains(&kind) || dock_state.find_tab(&kind).is_none() {
            continue;
        }
        seen.push(kind);

        let weight = if placement.size_px.is_finite() && placement.size_px > 0.0 {
            placement.size_px
        } else {
            default_size_weight_for_kind(kind)
        };
        let entry = ResolvedDock {
            kind,
            weight,
            order: placement.order,
        };
        match placement.area {
            DockAreaPosition::Left => groups.left.push(entry),
            DockAreaPosition::Right => groups.right.push(entry),
            DockAreaPosition::Top => groups.top.push(entry),
            DockAreaPosition::Bottom | DockAreaPosition::Floating => groups.bottom.push(entry),
        }
    }

    groups.left.sort_by_key(|d| d.order);
    groups.right.sort_by_key(|d| d.order);
    groups.top.sort_by_key(|d| d.order);
    groups.bottom.sort_by_key(|d| d.order);
    groups
}

/// Seeds default OBS bottom-row placements into `placements` when mutating an empty layout.
fn seed_default_placements(
    placements: &mut Vec<DockPlacement>,
    dock_state: &egui_dock::DockState<DockKind>,
) {
    for (order, &(kind, weight)) in FALLBACK_BOTTOM_DOCKS.iter().enumerate() {
        placements.push(DockPlacement {
            kind: dock_key_for_kind(kind).to_owned(),
            area: DockAreaPosition::Bottom,
            visible: dock_state.find_tab(&kind).is_some(),
            order,
            size_px: weight * 1000.0,
        });
    }
    if dock_state.find_tab(&DockKind::Stats).is_some() {
        placements.push(DockPlacement {
            kind: dock_key_for_kind(DockKind::Stats).to_owned(),
            area: DockAreaPosition::Right,
            visible: true,
            order: 0,
            size_px: 260.0,
        });
    }
}

/// Splits `area_rect` into `weights.len()` card rectangles separated by `gap` pixels.
///
/// When `horizontal` is `true` (Top/Bottom areas), cards are laid out left-to-right;
/// otherwise (Left/Right areas), cards are stacked top-to-bottom. Non-positive or non-finite
/// weights fall back to `1.0`, and the final card snaps cleanly to `area_rect.max`.
#[must_use]
pub fn compute_card_rects(
    area_rect: Rect,
    weights: &[f32],
    horizontal: bool,
    gap: f32,
) -> Vec<Rect> {
    let count = weights.len();
    if count == 0 {
        return Vec::new();
    }

    let safe_gap = if gap.is_finite() && gap > 0.0 { gap } else { 0.0 };
    let sanitized: Vec<f32> = weights
        .iter()
        .map(|&w| if w.is_finite() && w > 0.0 { w } else { 1.0 })
        .collect();
    let total_weight: f32 = sanitized.iter().sum::<f32>().max(f32::EPSILON);

    let total_gap = safe_gap * (count.saturating_sub(1) as f32);
    let total_span = if horizontal {
        area_rect.width()
    } else {
        area_rect.height()
    };
    let usable_span = (total_span - total_gap).max(0.0);

    let mut rects = Vec::with_capacity(count);
    let mut cursor = if horizontal {
        area_rect.min.x
    } else {
        area_rect.min.y
    };

    for (idx, &w) in sanitized.iter().enumerate() {
        let is_last = idx + 1 == count;
        let next_end = if is_last {
            if horizontal {
                area_rect.max.x
            } else {
                area_rect.max.y
            }
        } else {
            cursor + usable_span * (w / total_weight)
        };

        let card_rect = if horizontal {
            Rect::from_min_max(
                Pos2::new(cursor, area_rect.min.y),
                Pos2::new(next_end.max(cursor), area_rect.max.y),
            )
        } else {
            Rect::from_min_max(
                Pos2::new(area_rect.min.x, cursor),
                Pos2::new(area_rect.max.x, next_end.max(cursor)),
            )
        };
        rects.push(card_rect);
        cursor = next_end + safe_gap;
    }

    rects
}

/// Maps a [`DockKind`] to its canonical persisted dock key string.
#[must_use]
fn dock_key_for_kind(kind: DockKind) -> &'static str {
    match kind {
        DockKind::Scenes => "scenes",
        DockKind::Sources => "sources",
        DockKind::AudioMixer => "mixer",
        DockKind::Transitions => "transitions",
        DockKind::Controls => "controls",
        DockKind::Stats => "stats",
    }
}

/// Returns the default [`DockAreaPosition`] for a dock when added dynamically.
#[must_use]
fn default_area_for_kind(kind: DockKind) -> DockAreaPosition {
    match kind {
        DockKind::Stats => DockAreaPosition::Right,
        _ => DockAreaPosition::Bottom,
    }
}

/// Returns a sensible fallback size weight for a dock when `size_px` is unset.
#[must_use]
fn default_size_weight_for_kind(kind: DockKind) -> f32 {
    match kind {
        DockKind::Scenes => 180.0,
        DockKind::Sources => 200.0,
        DockKind::AudioMixer => 280.0,
        DockKind::Transitions => 160.0,
        DockKind::Controls => 180.0,
        DockKind::Stats => 260.0,
    }
}

/// Cycles a [`DockAreaPosition`] clockwise around the main window (`Bottom -> Left -> Top -> Right -> Bottom`).
#[must_use]
fn next_dock_area(area: DockAreaPosition) -> DockAreaPosition {
    match area {
        DockAreaPosition::Bottom | DockAreaPosition::Floating => DockAreaPosition::Left,
        DockAreaPosition::Left => DockAreaPosition::Top,
        DockAreaPosition::Top => DockAreaPosition::Right,
        DockAreaPosition::Right => DockAreaPosition::Bottom,
    }
}

/// Returns a human-readable label for a [`DockAreaPosition`].
#[must_use]
fn dock_area_label(area: DockAreaPosition) -> &'static str {
    match area {
        DockAreaPosition::Left => "Left",
        DockAreaPosition::Right => "Right",
        DockAreaPosition::Top => "Top",
        DockAreaPosition::Bottom => "Bottom",
        DockAreaPosition::Floating => "Floating",
    }
}

/// Sanitizes a persisted dock panel dimension into `[min_size, max_size]` with a safe fallback.
#[must_use]
fn sanitize_panel_size(raw: f32, default: f32, min_size: f32, max_size: f32) -> f32 {
    if raw.is_finite() && raw > 0.0 {
        raw.clamp(min_size, max_size)
    } else {
        default.clamp(min_size, max_size)
    }
}

/// Formats the authentic OBS Studio window title bar string for the active profile and collection.
#[must_use]
pub fn format_window_title(profile_name: &str, collection_name: &str) -> String {
    format_window_title_localized(profile_name, collection_name, UiLanguage::EnUs)
}

/// Formats the OBS Studio window title bar string localized for `lang`.
#[must_use]
pub fn format_window_title_localized(
    profile_name: &str,
    collection_name: &str,
    lang: UiLanguage,
) -> String {
    if lang.is_zh() {
        format!(
            "ROBS {} (64位, {}) - 配置文件：{} - 场景：{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            profile_name,
            collection_name
        )
    } else {
        format!(
            "ROBS {} (64-bit, {}) - Profile: {} - Scenes: {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            profile_name,
            collection_name
        )
    }
}

/// Clamps the UI font scaling factor to a safe, legible range.
#[must_use]
pub fn clamp_font_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_FONT_SCALE, MAX_FONT_SCALE)
    } else {
        1.0
    }
}

/// Clamps raw wall-clock frame delta into `[0.0001, 0.25]` seconds.
#[must_use]
pub fn clamp_dt_sec(raw_dt: f32) -> f32 {
    if raw_dt.is_finite() {
        raw_dt.clamp(MIN_DT_SEC, MAX_DT_SEC)
    } else {
        1.0 / 60.0
    }
}

/// Returns `true` when `next_scale` differs enough from `last_scale` to warrant rebuilding the theme.
#[must_use]
pub fn should_reapply_font_scale(last_scale: f32, next_scale: f32) -> bool {
    (next_scale - last_scale).abs() > 0.005
}

/// Builds the startup status bar banner, highlighting any auto-migrated legacy OBS Studio settings.
#[must_use]
pub fn format_startup_banner(report: Option<&MigrationReport>) -> String {
    format_startup_banner_localized(report, UiLanguage::EnUs)
}

/// Builds the startup status bar banner localized for `lang`.
#[must_use]
pub fn format_startup_banner_localized(
    report: Option<&MigrationReport>,
    lang: UiLanguage,
) -> String {
    match report {
        Some(rep) => {
            let profiles = rep.profiles_migrated.len();
            let collections = rep.collections_migrated.len();
            if lang.is_zh() {
                format!(
                    "已自动迁移 OBS Studio 设置（{profiles} 个配置文件，{collections} 个场景集合）"
                )
            } else {
                format!(
                    "Auto-migrated OBS Studio settings ({profiles} profile(s), {collections} scene collection(s))"
                )
            }
        }
        None => tr(lang, "ROBS Studio ready").to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use robs_migrate::CollectionImportStats;

    #[test]
    fn font_scale_and_dt_clamping_handle_bounds_and_nans() {
        assert_eq!(clamp_font_scale(1.0), 1.0);
        assert_eq!(clamp_font_scale(0.1), MIN_FONT_SCALE);
        assert_eq!(clamp_font_scale(5.0), MAX_FONT_SCALE);
        assert_eq!(clamp_font_scale(f32::NAN), 1.0);

        assert_eq!(clamp_dt_sec(0.016), 0.016);
        assert_eq!(clamp_dt_sec(0.0), MIN_DT_SEC);
        assert_eq!(clamp_dt_sec(10.0), MAX_DT_SEC);
        assert!((clamp_dt_sec(f32::NAN) - 1.0 / 60.0).abs() < 1e-6);

        assert!(!should_reapply_font_scale(1.0, 1.001));
        assert!(should_reapply_font_scale(1.0, 1.1));
    }

    #[test]
    fn window_title_matches_obs_format() {
        let title = format_window_title("Streaming", "Main Collection");
        assert!(title.starts_with(&format!(
            "ROBS {} (64-bit, {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        )));
        assert!(title.ends_with(" - Profile: Streaming - Scenes: Main Collection"));
    }

    #[test]
    fn startup_banner_reflects_migration_report() {
        assert_eq!(format_startup_banner(None), "ROBS Studio ready");

        let report = MigrationReport {
            profiles_migrated: vec!["Streaming".to_owned(), "Recording".to_owned()],
            collections_migrated: vec![("Main".to_owned(), CollectionImportStats::default())],
            ..MigrationReport::default()
        };
        assert_eq!(
            format_startup_banner(Some(&report)),
            "Auto-migrated OBS Studio settings (2 profile(s), 1 scene collection(s))"
        );
    }

    #[test]
    fn non_blocking_frame_pacer_gates_ticks_and_clamps_fps() {
        let p60 = FramePacer::target_period(60.0);
        assert!((p60.as_secs_f64() - 1.0 / 60.0).abs() < 1e-6);

        // FPS clamps to [1.0, 480.0] and sanitizes non-finite/zero inputs to 60 FPS.
        let p480 = FramePacer::target_period(1000.0);
        assert!((p480.as_secs_f64() - 1.0 / 480.0).abs() < 1e-6);
        let p360 = FramePacer::target_period(360.0);
        assert!((p360.as_secs_f64() - 1.0 / 360.0).abs() < 1e-6);
        let p240 = FramePacer::target_period(240.0);
        assert!((p240.as_secs_f64() - 1.0 / 240.0).abs() < 1e-6);
        assert!((FramePacer::target_period(0.2).as_secs_f64() - 1.0).abs() < 1e-6);
        assert!((FramePacer::target_period(f64::NAN).as_secs_f64() - 1.0 / 60.0).abs() < 1e-6);

        let mut pacer = FramePacer::new();
        let t0 = Instant::now();
        assert!(!pacer.has_ticked_once());
        assert!(pacer.should_tick(t0, p60));

        pacer.mark_ticked(t0, p60);
        assert!(pacer.has_ticked_once());

        // Simulated WM_MOUSEMOVE 2ms later must NOT trigger a runtime tick.
        assert!(!pacer.should_tick(t0 + Duration::from_millis(2), p60));
        let remaining = pacer.remaining_until_next(t0 + Duration::from_millis(2), p60);
        assert!(remaining > Duration::from_millis(10) && remaining <= p60);

        // Early wakeup within the 250us tolerance is accepted; 500us early is still gated.
        assert!(!pacer.should_tick(t0 + p60 - Duration::from_micros(500), p60));
        assert!(pacer.should_tick(t0 + p60 - Duration::from_micros(100), p60));

        // Strict <= 240 FPS cap under high-frequency 0.2ms input-event spam over 2.0 seconds.
        let mut pacer240 = FramePacer::new();
        let start = Instant::now();
        let step = Duration::from_micros(200);
        let mut ticks = 0_u32;
        let mut sim_now = start;
        let sim_end = start + Duration::from_secs(2);
        while sim_now < sim_end {
            if pacer240.should_tick(sim_now, p240) {
                pacer240.mark_ticked(sim_now, p240);
                ticks += 1;
            }
            sim_now += step;
        }
        let avg_fps = f64::from(ticks) / 2.0;
        assert!(
            (239.5..=240.5).contains(&avg_fps),
            "expected strict ~240.0 FPS cap under rapid input events, got {avg_fps:.2} FPS ({ticks} ticks)"
        );
    }

    #[test]
    fn frame_pacer_maintains_exact_240_fps_under_os_wakeup_jitter() {
        let p240 = FramePacer::target_period(240.0);
        let jitter = Duration::from_micros(600);
        let mut pacer = FramePacer::new();
        let start = Instant::now();
        let mut sim_now = start;
        let mut ticks = 0_u32;

        // First tick at start.
        assert!(pacer.should_tick(sim_now, p240));
        pacer.mark_ticked(sim_now, p240);
        ticks += 1;

        // Simulate 480 wakeups where every OS timer fires +0.6ms late past the requested wait.
        for _ in 0..480 {
            let wait = pacer.remaining_until_next(sim_now, p240);
            sim_now += wait + jitter;
            assert!(
                pacer.should_tick(sim_now, p240),
                "expected tick after deadline + 0.6ms jitter"
            );
            pacer.mark_ticked(sim_now, p240);
            ticks += 1;
        }

        let total_elapsed = sim_now.duration_since(start).as_secs_f64();
        // Exclude the initial tick at t=0 when measuring intervals across 480 periods.
        let avg_fps = f64::from(ticks - 1) / total_elapsed;
        assert!(
            (239.0..=240.5).contains(&avg_fps),
            "expected drift-free ~240.0 FPS under +0.6ms wakeup jitter, got {avg_fps:.2} FPS"
        );
    }

    #[test]
    fn frame_pacer_resyncs_cleanly_after_long_stall_without_burst_flooding() {
        let p240 = FramePacer::target_period(240.0);
        let mut pacer = FramePacer::new();
        let t0 = Instant::now();

        assert!(pacer.should_tick(t0, p240));
        pacer.mark_ticked(t0, p240);

        // Simulate a 500ms stall (window drag / OS sleep).
        let after_stall = t0 + Duration::from_millis(500);
        assert!(pacer.should_tick(after_stall, p240));
        let next_deadline = pacer.mark_ticked(after_stall, p240);
        assert_eq!(next_deadline, after_stall + p240);

        // Immediate follow-up frames must NOT burst-flood catch-up ticks.
        for us in [100_u64, 500, 1_000, 2_000, 3_000] {
            assert!(
                !pacer.should_tick(after_stall + Duration::from_micros(us), p240),
                "pacer burst-ticked {us}us after resyncing from a 500ms stall"
            );
        }

        // Normal 240 FPS cadence resumes once a full frame period elapses.
        assert!(pacer.should_tick(after_stall + p240, p240));
    }

    #[test]
    fn frame_wakeup_thread_starts_updates_and_stops_cleanly() {
        let ctx = egui::Context::default();
        let mut pacer_thread = FrameWakeupThread::spawn(ctx, Duration::from_secs(1));
        assert!(pacer_thread.is_running());

        pacer_thread.set_target_period(FramePacer::target_period(240.0));
        pacer_thread.publish_next_deadline(Instant::now() + FramePacer::target_period(240.0));
        pacer_thread.set_target_period(Duration::from_secs(1));

        // Dropping/stopping while parked on a 1s wait must wake and join almost immediately.
        let stop_start = Instant::now();
        pacer_thread.stop();
        assert!(!pacer_thread.is_running());
        assert!(
            stop_start.elapsed() < Duration::from_millis(250),
            "FrameWakeupThread took too long to shut down: {:?}",
            stop_start.elapsed()
        );
    }

    #[test]
    fn compute_card_rects_splits_horizontally_and_vertically_with_exact_gaps() {
        let area = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(1008.0, 200.0));
        let rects = compute_card_rects(area, &[1.0, 2.0, 1.0], true, 4.0);
        assert_eq!(rects.len(), 3);
        // Usable width = 1008 - 8 = 1000 -> [250, 500, 250].
        assert!((rects[0].width() - 250.0).abs() < 1e-3);
        assert!((rects[1].width() - 500.0).abs() < 1e-3);
        assert!((rects[2].width() - 250.0).abs() < 1e-3);
        assert!((rects[1].min.x - rects[0].max.x - 4.0).abs() < 1e-3);
        assert!((rects[2].min.x - rects[1].max.x - 4.0).abs() < 1e-3);
        assert!((rects[2].max.x - area.max.x).abs() < 1e-3);

        // Vertical stack in Left/Right dock area.
        let side = Rect::from_min_size(Pos2::ZERO, Vec2::new(240.0, 404.0));
        let v_rects = compute_card_rects(side, &[1.0, 3.0], false, 4.0);
        assert_eq!(v_rects.len(), 2);
        assert!((v_rects[0].height() - 100.0).abs() < 1e-3);
        assert!((v_rects[1].height() - 300.0).abs() < 1e-3);
        assert!((v_rects[1].min.y - v_rects[0].max.y - 4.0).abs() < 1e-3);
        assert!((v_rects[1].max.y - side.max.y).abs() < 1e-3);

        // Empty weights return empty rects.
        assert!(compute_card_rects(area, &[], true, 4.0).is_empty());
    }

    #[test]
    fn resolve_dock_areas_falls_back_to_five_obs_bottom_docks_and_respects_custom_placements() {
        let empty_layout = DockLayoutConfig::default();
        let default_state = default_dock_state();
        let fallback = resolve_dock_areas(&empty_layout, &default_state);
        assert!(fallback.left.is_empty());
        assert!(fallback.right.is_empty());
        assert!(fallback.top.is_empty());
        assert_eq!(fallback.bottom.len(), 5);
        assert_eq!(fallback.bottom[0].kind, DockKind::Scenes);
        assert_eq!(fallback.bottom[4].kind, DockKind::Controls);

        // Custom OBS migrated layout: Sources on Left, Scenes + Mixer on Bottom.
        let custom_layout = DockLayoutConfig {
            left_width: 260.0,
            right_width: 240.0,
            top_height: 160.0,
            bottom_height: 240.0,
            placements: vec![
                DockPlacement {
                    kind: "sources".to_owned(),
                    area: DockAreaPosition::Left,
                    visible: true,
                    order: 0,
                    size_px: 260.0,
                },
                DockPlacement {
                    kind: "mixer".to_owned(),
                    area: DockAreaPosition::Bottom,
                    visible: true,
                    order: 2,
                    size_px: 380.0,
                },
                DockPlacement {
                    kind: "scenes".to_owned(),
                    area: DockAreaPosition::Bottom,
                    visible: true,
                    order: 1,
                    size_px: 220.0,
                },
            ],
        };
        let resolved = resolve_dock_areas(&custom_layout, &default_state);
        assert_eq!(resolved.left.len(), 1);
        assert_eq!(resolved.left[0].kind, DockKind::Sources);
        assert_eq!(resolved.bottom.len(), 2);
        // Sorted by order: Scenes (1) before AudioMixer (2).
        assert_eq!(resolved.bottom[0].kind, DockKind::Scenes);
        assert_eq!(resolved.bottom[1].kind, DockKind::AudioMixer);
    }

    #[test]
    fn bounded_bottom_dock_panel_height_never_grows_across_frames() {
        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
            ..egui::RawInput::default()
        };

        let mut recorded_heights = Vec::new();
        for _ in 0..12 {
            let mut panel_h = 0.0_f32;
            let mut out = ctx.run_ui(raw_input.clone(), |ui| {
                let resp = egui::Panel::bottom("robs_dock_area_bottom")
                    .resizable(true)
                    .default_size(DOCKS_PANEL_DEFAULT_HEIGHT)
                    .min_size(DOCKS_PANEL_MIN_HEIGHT)
                    .max_size(DOCKS_PANEL_MAX_HEIGHT)
                    .frame(
                        egui::Frame::new()
                            .fill(crate::theme::BG_WINDOW)
                            .inner_margin(Margin::same(4)),
                    )
                    .show(ui, |ui| {
                        let dock_rect = ui.available_rect_before_wrap();
                        ui.allocate_rect(dock_rect, Sense::hover());
                        let mut dock_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt("robs_dock_area_bottom_bounded")
                                .max_rect(dock_rect),
                        );
                        dock_ui.set_clip_rect(dock_rect);
                        // Simulate tall inner dock content attempting to overflow `dock_rect`.
                        dock_ui.allocate_space(Vec2::new(dock_rect.width(), 400.0));
                    });
                panel_h = resp.response.rect.height();
            });
            out.textures_delta.clear();
            recorded_heights.push(panel_h);
        }

        let first = recorded_heights[0];
        assert!(
            (first - DOCKS_PANEL_DEFAULT_HEIGHT).abs() <= 1.0,
            "expected initial dock height ~{DOCKS_PANEL_DEFAULT_HEIGHT}, got {first}"
        );
        for (frame_idx, &h) in recorded_heights.iter().enumerate() {
            assert!(
                (h - first).abs() < 0.01,
                "panel height drifted on frame {frame_idx}: first={first}, current={h}"
            );
        }
    }

    #[test]
    fn app_icon_status_and_recording_pause_badges_render_crisply() {
        assert_eq!(AppIconStatus::from_output_state(false, false, false), AppIconStatus::Idle);
        assert_eq!(AppIconStatus::from_output_state(true, false, false), AppIconStatus::Active);
        assert_eq!(AppIconStatus::from_output_state(true, true, false), AppIconStatus::Paused);
        assert_eq!(AppIconStatus::from_output_state(false, false, true), AppIconStatus::Active);
        assert_eq!(AppIconStatus::from_output_state(true, true, true), AppIconStatus::Active);

        let idle = build_app_icon(AppIconStatus::Idle).expect("idle icon");
        let active = build_app_icon(AppIconStatus::Active).expect("active icon");
        let paused = build_app_icon(AppIconStatus::Paused).expect("paused icon");
        assert_eq!((idle.width, idle.height), (active.width, active.height));
        assert_eq!((idle.width, idle.height), (paused.width, paused.height));

        // Sample center of top-right badge `(0.72 * W, 0.28 * H)`:
        let cx = (active.width as f32 * 0.72) as usize;
        let cy = (active.height as f32 * 0.28) as usize;
        let idx = (cy * active.width as usize + cx) * 4;
        // Active badge center must be vibrant opaque recording red.
        assert!(active.rgba[idx] > 220, "active red channel too low: {}", active.rgba[idx]);
        assert!(active.rgba[idx + 1] < 80, "active green channel too high: {}", active.rgba[idx + 1]);
        assert!(active.rgba[idx + 2] < 80, "active blue channel too high: {}", active.rgba[idx + 2]);
        assert_eq!(active.rgba[idx + 3], 255);

        // Paused badge must have amber background at center and crisp white pause bar offset left/right.
        assert!(paused.rgba[idx] > 210);
        assert!(paused.rgba[idx + 1] > 140);
        assert_eq!(paused.rgba[idx + 3], 255);
        let bar_x = (paused.width as f32 * (0.72 - 0.255 * 0.27)) as usize;
        let bar_idx = (cy * paused.width as usize + bar_x) * 4;
        assert!(paused.rgba[bar_idx] > 240 && paused.rgba[bar_idx + 1] > 240 && paused.rgba[bar_idx + 2] > 240);
    }
}
