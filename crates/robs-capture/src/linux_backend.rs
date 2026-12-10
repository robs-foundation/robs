//! Native Linux display, window, camera, and audio capture backend for ROBS.
//!
//! Provides real hardware/compositor capture on Linux without falling back to synthetic test
//! patterns:
//!
//! - **X11 Display Capture**: XRandR monitor enumeration, MIT-SHM shared-memory screen capture
//!   with automatic `GetImage` fallback, and XFixes live ARGB cursor compositing.
//! - **X11 Window Capture**: EWMH (`_NET_CLIENT_LIST_STACKING`, `_NET_WM_NAME`, `WM_CLASS`,
//!   `_NET_WM_PID` -> `/proc/<pid>/comm`) window enumeration with OBS-compatible `title:class:exe`
//!   matching and XComposite offscreen named-pixmap capture (works even when windows are occluded).
//! - **Wayland Display & Window Capture**: Pure-Rust `zbus` D-Bus client for
//!   `org.freedesktop.portal.ScreenCast` (`CreateSession` -> `SelectSources` -> `Start` ->
//!   `OpenPipeWireRemote`) streaming PipeWire frames via `gst-launch-1.0 pipewiresrc ! y4menc`,
//!   plus wlroots `grim` display capture fallback and compositor output discovery.
//! - **V4L2 Camera Capture**: Direct Linux Video4Linux2 (`ioctl` + `mmap`) enumeration and
//!   YUYV-to-BGRA8 streaming from `/dev/video*` devices with zero C-library build dependencies.
//! - **Linux Audio Capture**: PulseAudio / PipeWire-Pulse microphone input, desktop loopback
//!   (`.monitor` sources), and per-application audio (`parec --monitor-stream=<index>`), plus
//!   `cpal` (ALSA) fallback.

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use parking_lot::Mutex;
use robs_core::types::{ColorRange, ColorSpace, SpeakerLayout};
use tracing::{debug, info, warn};
use x11rb::connection::Connection as X11Connection;
use x11rb::protocol::composite;
use x11rb::protocol::randr;
use x11rb::protocol::shm;
use x11rb::protocol::xfixes;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, ImageFormat, MapState};
use x11rb::rust_connection::RustConnection;
use zbus::blocking::{Connection as DbusConnection, Proxy as DbusProxy};
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::error::{CaptureError, CaptureResult};
use crate::traits::{
    AudioCaptureConfig, AudioCaptureSession, AudioCaptureTarget, CameraCaptureConfig,
    CaptureBackend, CaptureEnumerator, CaptureKind, CapturePixelFormat, CaptureStatus,
    CaptureTarget, CaptureTargetId, CapturedAudioChunk, CapturedVideoFrame, CursorOverlay,
    DisplayCaptureConfig, TargetMetadata, VideoCaptureSession, WindowCaptureConfig,
    WindowMatchPriority,
};
use crate::window_match::{WindowCandidate, decode_window_id, encode_window_id, find_best_window};

/// Prefix for X11 XRandR display target IDs.
const X11_DISPLAY_PREFIX: &str = "x11:display:";
/// Target ID for capturing the full X11 root screen.
const X11_ROOT_DISPLAY_ID: &str = "x11:root";
/// Prefix for explicit X11 window XID target IDs.
const X11_WINDOW_PREFIX: &str = "x11:window:";
/// Target ID for Wayland XDG ScreenCast Portal monitor capture.
const WAYLAND_PORTAL_MONITOR_ID: &str = "wayland:portal:monitor";
/// Target ID for Wayland XDG ScreenCast Portal window capture.
const WAYLAND_PORTAL_WINDOW_ID: &str = "wayland:portal:window";
/// Prefix for Wayland named output capture via `grim` or Portal.
const WAYLAND_OUTPUT_PREFIX: &str = "wayland:output:";
/// Prefix for PulseAudio / PipeWire-Pulse input source IDs.
const PULSE_INPUT_PREFIX: &str = "pulse:input:";
/// Prefix for PulseAudio / PipeWire-Pulse monitor (loopback) source IDs.
const PULSE_OUTPUT_PREFIX: &str = "pulse:output:";
/// Prefix for `cpal` / ALSA audio input IDs.
const AUDIO_INPUT_PREFIX: &str = "audio_input:";
/// Prefix for `cpal` / ALSA audio output IDs.
const AUDIO_OUTPUT_PREFIX: &str = "audio_output:";

/// Maximum queued audio chunks retained per session before dropping the oldest.
const MAX_QUEUED_AUDIO_CHUNKS: usize = 64;
/// Default PulseAudio / PipeWire capture sample rate in Hertz.
const PULSE_SAMPLE_RATE: u32 = 48_000;
/// Default PulseAudio / PipeWire channel count (stereo).
const PULSE_CHANNELS: usize = 2;
/// Audio frames per chunk read from `parec` (10 ms at 48 kHz).
const PAREC_CHUNK_FRAMES: usize = 480;
/// Monotonic counter for unique XDG Desktop Portal D-Bus request tokens.
static PORTAL_TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Public Backend & Enumerator
// ---------------------------------------------------------------------------

/// Native Linux [`CaptureBackend`] using X11 (XRandR + MIT-SHM + XComposite + XFixes),
/// Wayland (`org.freedesktop.portal.ScreenCast` + PipeWire / `grim`), V4L2 cameras, and
/// PulseAudio/PipeWire/`cpal` audio capture.
pub struct LinuxCaptureBackend {
    enumerator: LinuxCaptureEnumerator,
}

impl LinuxCaptureBackend {
    /// Creates a new native Linux capture backend.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enumerator: LinuxCaptureEnumerator,
        }
    }
}

impl Default for LinuxCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for LinuxCaptureBackend {
    fn name(&self) -> &'static str {
        "linux"
    }

    fn enumerator(&self) -> &dyn CaptureEnumerator {
        &self.enumerator
    }

    fn open_display(&self, cfg: DisplayCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        let raw_id = cfg.target_id.as_str().trim();

        // Explicit Wayland portal display request.
        if raw_id == WAYLAND_PORTAL_MONITOR_ID {
            return match WaylandPortalSession::open(PortalSourceKind::Monitor, cfg.capture_cursor) {
                Ok(session) => Ok(Box::new(session)),
                Err(portal_err) => {
                    // On wlroots compositors without portal/gstreamer, fall back to `grim`.
                    if is_command_available("grim") {
                        warn!(
                            error = %portal_err,
                            "Wayland ScreenCast portal unavailable; falling back to grim display capture"
                        );
                        Ok(Box::new(GrimDisplaySession::open(None, cfg.capture_cursor)?))
                    } else {
                        Err(portal_err)
                    }
                }
            };
        }

        // Explicit Wayland output request (wlroots `grim -o <name>`, falling back to portal).
        if let Some(output_name) = raw_id.strip_prefix(WAYLAND_OUTPUT_PREFIX) {
            let output_name = output_name.trim();
            if is_command_available("grim") {
                return Ok(Box::new(GrimDisplaySession::open(
                    (!output_name.is_empty()).then(|| output_name.to_owned()),
                    cfg.capture_cursor,
                )?));
            }
            return Ok(Box::new(WaylandPortalSession::open(
                PortalSourceKind::Monitor,
                cfg.capture_cursor,
            )?));
        }

        // Explicit X11 request: always use X11 even under XWayland if the user explicitly picked it.
        if raw_id.starts_with(X11_DISPLAY_PREFIX) || raw_id == X11_ROOT_DISPLAY_ID {
            if is_wayland_session() {
                warn!(
                    target_id = %raw_id,
                    "opening X11 display capture inside a Wayland session; native Wayland windows \
                     will appear black on XWayland root — switch source to 'wayland:portal:monitor'"
                );
            }
            return Ok(Box::new(X11DisplaySession::open(cfg)?));
        }

        // Pure or native Wayland session with generic ID (e.g. "display:0" or empty): prefer
        // Wayland Portal / `grim` because XWayland root windows are blank for Wayland apps.
        if is_wayland_session() {
            if let Ok(session) =
                WaylandPortalSession::open(PortalSourceKind::Monitor, cfg.capture_cursor)
            {
                return Ok(Box::new(session));
            }
            if is_command_available("grim") {
                return Ok(Box::new(GrimDisplaySession::open(None, cfg.capture_cursor)?));
            }
        }

        // Default X11 display capture (XRandR + MIT-SHM + XFixes cursor).
        match X11DisplaySession::open(cfg.clone()) {
            Ok(session) => Ok(Box::new(session)),
            Err(x11_err) => {
                if has_wayland_display() {
                    if let Ok(session) =
                        WaylandPortalSession::open(PortalSourceKind::Monitor, cfg.capture_cursor)
                    {
                        return Ok(Box::new(session));
                    }
                    if is_command_available("grim") {
                        return Ok(Box::new(GrimDisplaySession::open(None, cfg.capture_cursor)?));
                    }
                }
                Err(x11_err)
            }
        }
    }

    fn open_window(&self, cfg: WindowCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        let raw_id = cfg.target_id.as_str().trim();

        if raw_id == WAYLAND_PORTAL_WINDOW_ID {
            return Ok(Box::new(WaylandPortalSession::open(
                PortalSourceKind::Window,
                cfg.capture_cursor,
            )?));
        }

        // Try native X11 XComposite window capture when X11 is reachable and target is not
        // explicitly Wayland-portal-only.
        let try_x11_first = !is_wayland_session()
            || raw_id.starts_with(X11_WINDOW_PREFIX)
            || decode_window_id(raw_id).is_some();

        if try_x11_first {
            match X11WindowSession::open(cfg.clone()) {
                Ok(session) => return Ok(Box::new(session)),
                Err(x11_err) => {
                    if has_wayland_display() {
                        debug!(
                            error = %x11_err,
                            "X11 window capture unavailable; trying Wayland ScreenCast portal"
                        );
                        return Ok(Box::new(WaylandPortalSession::open(
                            PortalSourceKind::Window,
                            cfg.capture_cursor,
                        )?));
                    }
                    return Err(x11_err);
                }
            }
        }

        WaylandPortalSession::open(PortalSourceKind::Window, cfg.capture_cursor)
            .map(|s| Box::new(s) as Box<dyn VideoCaptureSession>)
    }

    fn open_camera(&self, cfg: CameraCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        Ok(Box::new(V4l2CameraSession::open(cfg)?))
    }

    fn open_audio(&self, cfg: AudioCaptureConfig) -> CaptureResult<Box<dyn AudioCaptureSession>> {
        open_linux_audio_session(cfg)
    }
}

/// Target enumerator for [`LinuxCaptureBackend`].
#[derive(Debug, Default)]
pub struct LinuxCaptureEnumerator;

impl CaptureEnumerator for LinuxCaptureEnumerator {
    fn list_targets(&self, kind: CaptureKind) -> CaptureResult<Vec<CaptureTarget>> {
        match kind {
            CaptureKind::Display => Ok(enumerate_linux_displays()),
            CaptureKind::Window => Ok(enumerate_linux_windows()),
            CaptureKind::Camera => Ok(enumerate_v4l2_cameras()),
            CaptureKind::AudioInput => Ok(enumerate_linux_audio_inputs()),
            CaptureKind::AudioOutput => Ok(enumerate_linux_audio_outputs()),
            CaptureKind::ProcessAudio => Ok(enumerate_linux_process_audio_targets()),
        }
    }
}

// ---------------------------------------------------------------------------
// Session / Environment Detection
// ---------------------------------------------------------------------------

/// Returns `true` if `WAYLAND_DISPLAY` is set in the environment.
fn has_wayland_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Returns `true` when the active desktop session is Wayland (as opposed to native X11).
fn is_wayland_session() -> bool {
    if !has_wayland_display() {
        return false;
    }
    match std::env::var("XDG_SESSION_TYPE") {
        Ok(val) if val.eq_ignore_ascii_case("x11") => false,
        _ => true,
    }
}

/// Checks whether an executable exists on `PATH` without spawning it.
fn is_command_available(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

/// Checks whether a GStreamer element (e.g. `pipewiresrc` or `y4menc`) is installed.
fn gst_element_available(element: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .arg(element)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs a short helper command with stderr suppressed and returns its UTF-8 stdout on success.
fn run_probe_command(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

// ---------------------------------------------------------------------------
// X11 Display & Window Helpers (x11rb)
// ---------------------------------------------------------------------------

/// Geometry and identity of an X11 XRandR output (or fallback root screen).
#[derive(Clone, Debug)]
struct X11DisplayInfo {
    id: String,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    is_primary: bool,
}

/// Enumerates active X11 displays via XRandR, falling back to the full X11 root screen.
fn enumerate_x11_displays_on(conn: &RustConnection, screen_num: usize) -> Vec<X11DisplayInfo> {
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let root = screen.root;
    let mut displays = Vec::new();

    if let Ok(res_cookie) = randr::get_screen_resources_current(conn, root)
        && let Ok(res) = res_cookie.reply()
    {
        let primary_output = randr::get_output_primary(conn, root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.output)
            .unwrap_or(0);

        for &output in &res.outputs {
            let Ok(info_cookie) = randr::get_output_info(conn, output, res.config_timestamp) else {
                continue;
            };
            let Ok(info) = info_cookie.reply() else {
                continue;
            };
            if info.crtc == 0 || info.connection != randr::Connection::CONNECTED {
                continue;
            }
            let Ok(crtc_cookie) = randr::get_crtc_info(conn, info.crtc, res.config_timestamp)
            else {
                continue;
            };
            let Ok(crtc) = crtc_cookie.reply() else {
                continue;
            };
            if crtc.width == 0 || crtc.height == 0 {
                continue;
            }

            let name = String::from_utf8_lossy(&info.name).trim().to_owned();
            let display_label = if name.is_empty() {
                format!("Output-{output}")
            } else {
                name
            };
            let is_primary = output == primary_output || (primary_output == 0 && displays.is_empty());
            displays.push(X11DisplayInfo {
                id: format!("{X11_DISPLAY_PREFIX}{display_label}"),
                name: display_label,
                x: i32::from(crtc.x),
                y: i32::from(crtc.y),
                width: u32::from(crtc.width),
                height: u32::from(crtc.height),
                is_primary,
            });
        }
    }

    if displays.is_empty() && screen.width_in_pixels > 0 && screen.height_in_pixels > 0 {
        displays.push(X11DisplayInfo {
            id: X11_ROOT_DISPLAY_ID.to_owned(),
            name: "X11 Root Display".to_owned(),
            x: 0,
            y: 0,
            width: u32::from(screen.width_in_pixels),
            height: u32::from(screen.height_in_pixels),
            is_primary: true,
        });
    }

    // Place primary display first for predictable default selection.
    displays.sort_by_key(|d| !d.is_primary);
    displays
}

/// Enumerates all Linux displays across Wayland and X11.
fn enumerate_linux_displays() -> Vec<CaptureTarget> {
    let mut wayland_targets = Vec::new();
    let mut x11_targets = Vec::new();

    if has_wayland_display() {
        wayland_targets.push(CaptureTarget {
            id: CaptureTargetId::new(WAYLAND_PORTAL_MONITOR_ID),
            display_name: "Wayland ScreenCast Portal (Select Display)".to_owned(),
            kind: CaptureKind::Display,
            metadata: TargetMetadata::Display {
                width: 1920,
                height: 1080,
                x: 0,
                y: 0,
                is_primary: true,
                hdr_capable: false,
            },
        });

        // Best-effort wlroots/compositor output discovery (`wlr-randr`).
        if let Some(stdout) = run_probe_command("wlr-randr", &[]) {
            for (idx, out) in parse_wlr_randr_outputs(&stdout).into_iter().enumerate() {
                wayland_targets.push(CaptureTarget {
                    id: CaptureTargetId::new(format!("{WAYLAND_OUTPUT_PREFIX}{}", out.name)),
                    display_name: format!(
                        "{} ({}x{} @ {},{}) [Wayland]",
                        out.name, out.width, out.height, out.x, out.y
                    ),
                    kind: CaptureKind::Display,
                    metadata: TargetMetadata::Display {
                        width: out.width,
                        height: out.height,
                        x: out.x,
                        y: out.y,
                        is_primary: idx == 0,
                        hdr_capable: false,
                    },
                });
            }
        }
    }

    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        for disp in enumerate_x11_displays_on(&conn, screen_num) {
            let primary_tag = if disp.is_primary { " (Primary)" } else { "" };
            x11_targets.push(CaptureTarget {
                id: CaptureTargetId::new(disp.id),
                display_name: format!(
                    "{} ({}x{} @ {},{}){}",
                    disp.name, disp.width, disp.height, disp.x, disp.y, primary_tag
                ),
                kind: CaptureKind::Display,
                metadata: TargetMetadata::Display {
                    width: disp.width,
                    height: disp.height,
                    x: disp.x,
                    y: disp.y,
                    is_primary: disp.is_primary,
                    hdr_capable: false,
                },
            });
        }
    }

    if is_wayland_session() {
        wayland_targets.extend(x11_targets);
        wayland_targets
    } else {
        x11_targets.extend(wayland_targets);
        x11_targets
    }
}

/// Parsed output line from `wlr-randr`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WaylandOutputInfo {
    name: String,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
}

/// Parses `wlr-randr` text output into active Wayland outputs.
fn parse_wlr_randr_outputs(stdout: &str) -> Vec<WaylandOutputInfo> {
    let mut outputs = Vec::new();
    let mut current_name: Option<String> = None;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut x = 0i32;
    let mut y = 0i32;
    let mut enabled = true;

    let flush = |outputs: &mut Vec<WaylandOutputInfo>,
                 name: &mut Option<String>,
                 width: &mut u32,
                 height: &mut u32,
                 x: &mut i32,
                 y: &mut i32,
                 enabled: &mut bool| {
        if let Some(n) = name.take()
            && *enabled
            && *width > 0
            && *height > 0
        {
            outputs.push(WaylandOutputInfo {
                name: n,
                width: *width,
                height: *height,
                x: *x,
                y: *y,
            });
        }
        *width = 0;
        *height = 0;
        *x = 0;
        *y = 0;
        *enabled = true;
    };

    for line in stdout.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') && !line.trim().is_empty() {
            flush(
                &mut outputs,
                &mut current_name,
                &mut width,
                &mut height,
                &mut x,
                &mut y,
                &mut enabled,
            );
            if let Some(name_tok) = line.split_whitespace().next() {
                current_name = Some(name_tok.to_owned());
            }
            continue;
        }
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("Enabled:") {
            enabled = val.trim().eq_ignore_ascii_case("yes");
        } else if let Some(val) = trimmed.strip_prefix("Position:") {
            if let Some((px, py)) = val.trim().split_once(',') {
                x = px.trim().parse().unwrap_or(0);
                y = py.trim().parse().unwrap_or(0);
            }
        } else if trimmed.contains("(current")
            && let Some(dims) = trimmed.split_whitespace().next()
            && let Some((w_str, h_str)) = dims.split_once('x')
        {
            width = w_str.parse().unwrap_or(0);
            height = h_str.parse().unwrap_or(0);
        }
    }

    flush(
        &mut outputs,
        &mut current_name,
        &mut width,
        &mut height,
        &mut x,
        &mut y,
        &mut enabled,
    );
    outputs
}

/// Cached EWMH atoms queried once per X11 connection.
#[derive(Copy, Clone, Debug)]
struct EwmhAtoms {
    net_client_list_stacking: xproto::Atom,
    net_client_list: xproto::Atom,
    net_active_window: xproto::Atom,
    net_wm_name: xproto::Atom,
    utf8_string: xproto::Atom,
    net_wm_pid: xproto::Atom,
    net_wm_state: xproto::Atom,
    net_wm_state_hidden: xproto::Atom,
    net_wm_window_type: xproto::Atom,
    net_wm_window_type_desktop: xproto::Atom,
    net_wm_window_type_dock: xproto::Atom,
}

impl EwmhAtoms {
    fn intern(conn: &RustConnection) -> Option<Self> {
        let intern = |name: &[u8]| -> Option<xproto::Atom> {
            conn.intern_atom(false, name)
                .ok()?
                .reply()
                .ok()
                .map(|r| r.atom)
        };
        Some(Self {
            net_client_list_stacking: intern(b"_NET_CLIENT_LIST_STACKING")?,
            net_client_list: intern(b"_NET_CLIENT_LIST")?,
            net_active_window: intern(b"_NET_ACTIVE_WINDOW")?,
            net_wm_name: intern(b"_NET_WM_NAME")?,
            utf8_string: intern(b"UTF8_STRING")?,
            net_wm_pid: intern(b"_NET_WM_PID")?,
            net_wm_state: intern(b"_NET_WM_STATE")?,
            net_wm_state_hidden: intern(b"_NET_WM_STATE_HIDDEN")?,
            net_wm_window_type: intern(b"_NET_WM_WINDOW_TYPE")?,
            net_wm_window_type_desktop: intern(b"_NET_WM_WINDOW_TYPE_DESKTOP")?,
            net_wm_window_type_dock: intern(b"_NET_WM_WINDOW_TYPE_DOCK")?,
        })
    }
}

/// Live X11 top-level window descriptor.
#[derive(Clone, Debug)]
struct LiveX11Window {
    xid: xproto::Window,
    title: String,
    class_name: String,
    executable: String,
    pid: u32,
    is_minimized: bool,
    width: u32,
    height: u32,
}

impl LiveX11Window {
    fn to_candidate(&self) -> WindowCandidate {
        WindowCandidate {
            title: self.title.clone(),
            class_name: self.class_name.clone(),
            executable: self.executable.clone(),
            pid: self.pid,
        }
    }
}

/// Reads a `CARDINAL` or `WINDOW` `u32` list property from an X11 window.
fn get_x11_u32_list(
    conn: &RustConnection,
    win: xproto::Window,
    prop: xproto::Atom,
    prop_type: xproto::Atom,
) -> Vec<u32> {
    let Ok(cookie) = conn.get_property(false, win, prop, prop_type, 0, 4096) else {
        return Vec::new();
    };
    let Ok(reply) = cookie.reply() else {
        return Vec::new();
    };
    reply
        .value32()
        .map(|it| it.collect())
        .unwrap_or_default()
}

/// Reads a string property (`UTF8_STRING` or `STRING`) from an X11 window.
fn get_x11_string_prop(
    conn: &RustConnection,
    win: xproto::Window,
    prop: xproto::Atom,
    prop_type: xproto::Atom,
) -> Option<String> {
    let reply = conn
        .get_property(false, win, prop, prop_type, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let s = String::from_utf8_lossy(&reply.value)
        .trim_end_matches('\0')
        .to_owned();
    (!s.is_empty()).then_some(s)
}

/// Reads the executable basename for a Linux PID from `/proc/<pid>/comm` or `/proc/<pid>/exe`.
fn read_proc_executable(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    if let Ok(exe_path) = fs::read_link(format!("/proc/{pid}/exe"))
        && let Some(name) = exe_path.file_name().and_then(|s| s.to_str())
        && !name.is_empty()
    {
        return name.trim_end_matches(" (deleted)").to_owned();
    }
    if let Ok(comm) = fs::read_to_string(format!("/proc/{pid}/comm")) {
        let trimmed = comm.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}

/// Enumerates capturable top-level EWMH windows on an existing X11 connection.
fn enumerate_x11_windows_on(
    conn: &RustConnection,
    root: xproto::Window,
    atoms: &EwmhAtoms,
) -> Vec<LiveX11Window> {
    let mut xids = get_x11_u32_list(
        conn,
        root,
        atoms.net_client_list_stacking,
        u32::from(AtomEnum::WINDOW),
    );
    if xids.is_empty() {
        xids = get_x11_u32_list(conn, root, atoms.net_client_list, u32::from(AtomEnum::WINDOW));
    }
    // Reverse stacking order so topmost windows come first.
    xids.reverse();

    let mut out = Vec::with_capacity(xids.len());
    for win in xids {
        // Skip desktop wallpaper and dock/panel utility windows.
        let win_types =
            get_x11_u32_list(conn, win, atoms.net_wm_window_type, u32::from(AtomEnum::ATOM));
        if win_types.contains(&atoms.net_wm_window_type_desktop)
            || win_types.contains(&atoms.net_wm_window_type_dock)
        {
            continue;
        }

        let title = get_x11_string_prop(conn, win, atoms.net_wm_name, atoms.utf8_string)
            .or_else(|| {
                get_x11_string_prop(
                    conn,
                    win,
                    u32::from(AtomEnum::WM_NAME),
                    u32::from(AtomEnum::STRING),
                )
            })
            .unwrap_or_default();

        // `WM_CLASS` stores `instance\0class\0`; prefer the second (class) string.
        let class_name = conn
            .get_property(
                false,
                win,
                u32::from(AtomEnum::WM_CLASS),
                u32::from(AtomEnum::STRING),
                0,
                256,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                let parts: Vec<&[u8]> = r
                    .value
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .collect();
                let picked = parts.get(1).or_else(|| parts.first()).copied().unwrap_or(&[]);
                String::from_utf8_lossy(picked).into_owned()
            })
            .unwrap_or_default();

        if title.is_empty() && class_name.is_empty() {
            continue;
        }

        let pid = get_x11_u32_list(conn, win, atoms.net_wm_pid, u32::from(AtomEnum::CARDINAL))
            .first()
            .copied()
            .unwrap_or(0);
        let executable = read_proc_executable(pid);

        let states = get_x11_u32_list(conn, win, atoms.net_wm_state, u32::from(AtomEnum::ATOM));
        let is_minimized = states.contains(&atoms.net_wm_state_hidden);

        let (width, height) = conn
            .get_geometry(win)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|g| (u32::from(g.width), u32::from(g.height)))
            .unwrap_or((0, 0));

        if width < 2 || height < 2 {
            continue;
        }

        out.push(LiveX11Window {
            xid: win,
            title,
            class_name,
            executable,
            pid,
            is_minimized,
            width,
            height,
        });
    }

    out
}

/// Enumerates all capturable Linux windows across X11 and Wayland.
fn enumerate_linux_windows() -> Vec<CaptureTarget> {
    let mut wayland_targets = Vec::new();
    let mut x11_targets = Vec::new();

    if has_wayland_display() {
        wayland_targets.push(CaptureTarget {
            id: CaptureTargetId::new(WAYLAND_PORTAL_WINDOW_ID),
            display_name: "Wayland ScreenCast Portal (Select Window)".to_owned(),
            kind: CaptureKind::Window,
            metadata: TargetMetadata::Window {
                title: "Wayland ScreenCast Portal".to_owned(),
                class_name: "xdg-desktop-portal".to_owned(),
                executable: "portal".to_owned(),
                pid: 0,
                is_minimized: false,
            },
        });
    }

    if let Ok((conn, screen_num)) = x11rb::connect(None)
        && let Some(screen) = conn.setup().roots.get(screen_num)
        && let Some(atoms) = EwmhAtoms::intern(&conn)
    {
        for w in enumerate_x11_windows_on(&conn, screen.root, &atoms) {
            let encoded = encode_window_id(&w.title, &w.class_name, &w.executable);
            let display_name = if !w.executable.is_empty() && !w.title.is_empty() {
                format!("[{}] {}", w.executable, w.title)
            } else if !w.title.is_empty() {
                w.title.clone()
            } else {
                w.class_name.clone()
            };
            x11_targets.push(CaptureTarget {
                id: CaptureTargetId::new(encoded),
                display_name,
                kind: CaptureKind::Window,
                metadata: TargetMetadata::Window {
                    title: w.title,
                    class_name: w.class_name,
                    executable: w.executable,
                    pid: w.pid,
                    is_minimized: w.is_minimized,
                },
            });
        }
    }

    if is_wayland_session() {
        wayland_targets.extend(x11_targets);
        wayland_targets
    } else {
        x11_targets.extend(wayland_targets);
        x11_targets
    }
}

// ---------------------------------------------------------------------------
// MIT-SHM Shared Memory Buffer (X11 Zero-Socket-Copy Capture)
// ---------------------------------------------------------------------------

/// SysV shared-memory segment attached to an X11 server for fast `MIT-SHM` capture.
struct X11ShmBuffer {
    seg: shm::Seg,
    ptr: *mut u8,
    size: usize,
    width: u32,
    height: u32,
}

// SAFETY: The raw pointer belongs exclusively to this `X11ShmBuffer` and is only accessed
// from the owning `VideoCaptureSession` (`&mut self`).
unsafe impl Send for X11ShmBuffer {}

impl X11ShmBuffer {
    /// Allocates and attaches a shared-memory buffer sized for `width x height` BGRA8 pixels.
    fn create(conn: &RustConnection, width: u32, height: u32) -> Option<Self> {
        let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if size == 0 {
            return None;
        }

        // SAFETY: Standard SysV shared memory allocation with owner-only permissions (0600).
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            return None;
        }

        // SAFETY: `shmid` was just allocated successfully.
        let addr = unsafe { libc::shmat(shmid, ptr::null(), 0) };
        if addr == (-1isize as *mut libc::c_void) || addr.is_null() {
            // SAFETY: Clean up the segment if `shmat` failed.
            unsafe {
                libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
            }
            return None;
        }

        let seg = match conn.generate_id() {
            Ok(id) => id,
            Err(_) => {
                unsafe {
                    libc::shmdt(addr);
                    libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
                }
                return None;
            }
        };

        let attach_ok = shm::attach(conn, seg, shmid as u32, false)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some();

        // Mark segment for automatic kernel cleanup once both X server and this process detach.
        // Calling `IPC_RMID` *after* `shm::attach().check()` guarantees the X server already
        // attached before the segment ID is unlinked.
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
        }

        if !attach_ok {
            unsafe {
                libc::shmdt(addr);
            }
            return None;
        }

        Some(Self {
            seg,
            ptr: addr.cast::<u8>(),
            size,
            width,
            height,
        })
    }

    /// Returns the shared-memory pixel slice.
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.size` valid bytes attached for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }

    /// Detaches from the X11 server and unmaps the SysV segment.
    fn destroy(mut self, conn: &RustConnection) {
        let _ = shm::detach(conn, self.seg);
        let _ = conn.flush();
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `shmat` and is detached exactly once.
            unsafe {
                libc::shmdt(self.ptr.cast::<libc::c_void>());
            }
            self.ptr = ptr::null_mut();
        }
    }
}

impl Drop for X11ShmBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Fallback detach if `destroy()` was not called explicitly.
            unsafe {
                libc::shmdt(self.ptr.cast::<libc::c_void>());
            }
            self.ptr = ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// XFixes Cursor Compositing
// ---------------------------------------------------------------------------

/// Alpha-blends a premultiplied ARGB32 cursor sprite onto a packed BGRA8 frame buffer.
fn blend_argb_cursor_onto_bgra(
    bgra: &mut [u8],
    frame_w: u32,
    frame_h: u32,
    cursor_x: i32,
    cursor_y: i32,
    cursor_w: u32,
    cursor_h: u32,
    cursor_argb: &[u32],
) {
    let fw = frame_w as i32;
    let fh = frame_h as i32;
    let cw = cursor_w as usize;

    for cy in 0..cursor_h as i32 {
        let dy = cursor_y + cy;
        if dy < 0 || dy >= fh {
            continue;
        }
        let row_base = (dy as usize) * (frame_w as usize) * 4;
        let src_row = (cy as usize) * cw;
        for cx in 0..cursor_w as i32 {
            let dx = cursor_x + cx;
            if dx < 0 || dx >= fw {
                continue;
            }
            let Some(&pixel) = cursor_argb.get(src_row + cx as usize) else {
                continue;
            };
            let a = (pixel >> 24) & 0xFF;
            if a == 0 {
                continue;
            }
            let r = (pixel >> 16) & 0xFF;
            let g = (pixel >> 8) & 0xFF;
            let b = pixel & 0xFF;

            let dst_idx = row_base + (dx as usize) * 4;
            if dst_idx + 3 >= bgra.len() {
                continue;
            }
            if a == 255 {
                bgra[dst_idx] = b as u8;
                bgra[dst_idx + 1] = g as u8;
                bgra[dst_idx + 2] = r as u8;
                bgra[dst_idx + 3] = 255;
            } else {
                // XFixes cursor pixels are premultiplied ARGB32: `out = src + dst * (1 - a)`.
                let inv_a = 255 - a;
                let db = u32::from(bgra[dst_idx]);
                let dg = u32::from(bgra[dst_idx + 1]);
                let dr = u32::from(bgra[dst_idx + 2]);
                bgra[dst_idx] = (b + (db * inv_a + 127) / 255).min(255) as u8;
                bgra[dst_idx + 1] = (g + (dg * inv_a + 127) / 255).min(255) as u8;
                bgra[dst_idx + 2] = (r + (dr * inv_a + 127) / 255).min(255) as u8;
                bgra[dst_idx + 3] = 255;
            }
        }
    }
}

/// Fetches the live XFixes cursor image, composites it onto `bgra` if inside the capture rect,
/// and returns [`CursorOverlay`] metadata.
fn composite_xfixes_cursor(
    conn: &RustConnection,
    origin_x: i32,
    origin_y: i32,
    frame_w: u32,
    frame_h: u32,
    bgra: &mut [u8],
) -> Option<CursorOverlay> {
    let reply = xfixes::get_cursor_image(conn).ok()?.reply().ok()?;
    let rel_x = i32::from(reply.x) - origin_x;
    let rel_y = i32::from(reply.y) - origin_y;
    let xhot = i32::from(reply.xhot);
    let yhot = i32::from(reply.yhot);
    let visible = rel_x >= 0
        && rel_y >= 0
        && rel_x < frame_w as i32
        && rel_y < frame_h as i32;

    if visible && reply.width > 0 && reply.height > 0 {
        blend_argb_cursor_onto_bgra(
            bgra,
            frame_w,
            frame_h,
            rel_x - xhot,
            rel_y - yhot,
            u32::from(reply.width),
            u32::from(reply.height),
            &reply.cursor_image,
        );
    }

    Some(CursorOverlay {
        visible,
        x: rel_x,
        y: rel_y,
        hotspot_x: xhot,
        hotspot_y: yhot,
    })
}

/// Copies BGRA pixel bytes into `dst`, forcing opaque alpha (`255`) for 24-bit X11 visuals.
fn copy_x11_bgra_opaque(src: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    dst.extend_from_slice(src);
    for px in dst.chunks_exact_mut(4) {
        px[3] = 255;
    }
}

// ---------------------------------------------------------------------------
// X11 Display Capture Session (XRandR + MIT-SHM + XFixes)
// ---------------------------------------------------------------------------

/// Native X11 display capture session using XRandR geometry, MIT-SHM fast readback
/// (with `GetImage` fallback), and XFixes cursor compositing.
struct X11DisplaySession {
    conn: RustConnection,
    screen_num: usize,
    root: xproto::Window,
    target_id: String,
    capture_cursor: bool,
    has_shm: bool,
    has_xfixes: bool,
    shm: Option<X11ShmBuffer>,
    rect: (i32, i32, u32, u32),
    last_geometry_check: Instant,
    start_instant: Instant,
    status: CaptureStatus,
}

impl X11DisplaySession {
    fn open(cfg: DisplayCaptureConfig) -> CaptureResult<Self> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|err| {
            CaptureError::Platform(format!("failed to connect to X11 display server: {err}"))
        })?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| CaptureError::Platform("X11 screen not found".into()))?
            .root;

        let displays = enumerate_x11_displays_on(&conn, screen_num);
        let selected = resolve_x11_display(&displays, cfg.target_id.as_str()).ok_or_else(|| {
            CaptureError::TargetNotFound(format!(
                "no active X11 display matching '{}'",
                cfg.target_id
            ))
        })?;

        let has_shm = shm::query_version(&conn)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_xfixes = xfixes::query_version(&conn, 4, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        info!(
            display = %selected.name,
            width = selected.width,
            height = selected.height,
            x = selected.x,
            y = selected.y,
            shm = has_shm,
            xfixes = has_xfixes,
            "opened native Linux X11 display capture session"
        );

        let shm = if has_shm {
            X11ShmBuffer::create(&conn, selected.width, selected.height)
        } else {
            None
        };

        Ok(Self {
            conn,
            screen_num,
            root,
            target_id: cfg.target_id.0,
            capture_cursor: cfg.capture_cursor,
            has_shm,
            has_xfixes,
            shm,
            rect: (selected.x, selected.y, selected.width, selected.height),
            last_geometry_check: Instant::now(),
            start_instant: Instant::now(),
            status: CaptureStatus::Active,
        })
    }

    fn refresh_geometry_if_needed(&mut self, force: bool) {
        if !force && self.last_geometry_check.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_geometry_check = Instant::now();
        let displays = enumerate_x11_displays_on(&self.conn, self.screen_num);
        if let Some(disp) = resolve_x11_display(&displays, &self.target_id) {
            let new_rect = (disp.x, disp.y, disp.width, disp.height);
            if new_rect != self.rect {
                self.rect = new_rect;
                if let Some(old) = self.shm.take() {
                    old.destroy(&self.conn);
                }
                if self.has_shm {
                    self.shm = X11ShmBuffer::create(&self.conn, disp.width, disp.height);
                }
            }
        }
    }
}

impl Drop for X11DisplaySession {
    fn drop(&mut self) {
        if let Some(shm) = self.shm.take() {
            shm.destroy(&self.conn);
        }
    }
}

impl VideoCaptureSession for X11DisplaySession {
    fn status(&self) -> CaptureStatus {
        self.status.clone()
    }

    fn set_cursor_visible(&mut self, visible: bool) -> CaptureResult<()> {
        self.capture_cursor = visible;
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        let mut buf = Vec::new();
        self.try_next_frame_with_buf(&mut buf)
    }

    fn try_next_frame_with_buf(
        &mut self,
        reuse: &mut Vec<u8>,
    ) -> CaptureResult<Option<CapturedVideoFrame>> {
        self.refresh_geometry_if_needed(false);
        let (x, y, w, h) = self.rect;
        if w == 0 || h == 0 || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
            self.status = CaptureStatus::WaitingForTarget;
            return Ok(None);
        }
        let expected_len = (w as usize) * (h as usize) * 4;

        let mut captured = false;
        if let Some(ref shm_buf) = self.shm
            && shm_buf.width == w
            && shm_buf.height == h
            && shm_buf.size >= expected_len
        {
            match shm::get_image(
                &self.conn,
                self.root,
                x as i16,
                y as i16,
                w as u16,
                h as u16,
                !0,
                u8::from(ImageFormat::Z_PIXMAP),
                shm_buf.seg,
                0,
            )
            .and_then(|c| Ok(c.reply()))
            {
                Ok(Ok(_)) => {
                    copy_x11_bgra_opaque(&shm_buf.as_slice()[..expected_len], reuse);
                    captured = true;
                }
                Ok(Err(_)) | Err(_) => {
                    // Display geometry may have changed; re-query and retry via GetImage.
                    self.refresh_geometry_if_needed(true);
                }
            }
        }

        if !captured {
            let (x, y, w, h) = self.rect;
            if w == 0 || h == 0 || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
                self.status = CaptureStatus::WaitingForTarget;
                return Ok(None);
            }
            let expected_len = (w as usize) * (h as usize) * 4;
            let reply = self
                .conn
                .get_image(
                    ImageFormat::Z_PIXMAP,
                    self.root,
                    x as i16,
                    y as i16,
                    w as u16,
                    h as u16,
                    !0,
                )
                .map_err(|err| CaptureError::DeviceLost(format!("X11 connection error: {err}")))?
                .reply()
                .map_err(|err| CaptureError::Platform(format!("X11 GetImage failed: {err}")))?;

            if reply.data.len() < expected_len {
                return Ok(None);
            }
            copy_x11_bgra_opaque(&reply.data[..expected_len], reuse);
        }

        let (x, y, w, h) = self.rect;

        let cursor = if self.capture_cursor && self.has_xfixes {
            composite_xfixes_cursor(&self.conn, x, y, w, h, reuse)
        } else {
            None
        };

        let data = std::mem::take(reuse);
        self.status = CaptureStatus::Active;

        Ok(Some(CapturedVideoFrame {
            timestamp_ns: self.start_instant.elapsed().as_nanos() as u64,
            width: w,
            height: h,
            format: CapturePixelFormat::Bgra8,
            color_space: ColorSpace::Srgb,
            color_range: ColorRange::Full,
            data,
            cursor,
        }))
    }
}

/// Resolves an X11 display descriptor from a target ID (XRandR name, `x11:root`, numeric index,
/// or fallback to primary/first display).
fn resolve_x11_display<'a>(
    displays: &'a [X11DisplayInfo],
    raw_id: &str,
) -> Option<&'a X11DisplayInfo> {
    let trimmed = raw_id.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("display:0")
        || trimmed == X11_ROOT_DISPLAY_ID
    {
        return displays.iter().find(|d| d.is_primary).or_else(|| displays.first());
    }
    if let Some(exact) = displays.iter().find(|d| d.id == trimmed) {
        return Some(exact);
    }
    let stripped = trimmed.strip_prefix(X11_DISPLAY_PREFIX).unwrap_or(trimmed);
    if let Some(by_name) = displays
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(stripped))
    {
        return Some(by_name);
    }
    if let Some(idx_str) = trimmed.strip_prefix("display:")
        && let Ok(idx) = idx_str.parse::<usize>()
        && let Some(disp) = displays.get(idx)
    {
        return Some(disp);
    }
    if let Ok(idx) = trimmed.parse::<usize>()
        && let Some(disp) = displays.get(idx)
    {
        return Some(disp);
    }
    displays.iter().find(|d| d.is_primary).or_else(|| displays.first())
}

// ---------------------------------------------------------------------------
// X11 Window Capture Session (XComposite Offscreen Pixmap + MIT-SHM + XFixes)
// ---------------------------------------------------------------------------

/// Native X11 window capture session using XComposite offscreen pixmaps so even occluded or
/// background windows capture cleanly, with automatic re-acquisition on close/relaunch.
struct X11WindowSession {
    conn: RustConnection,
    root: xproto::Window,
    atoms: EwmhAtoms,
    target_id: String,
    priority: WindowMatchPriority,
    capture_cursor: bool,
    has_composite: bool,
    has_shm: bool,
    has_xfixes: bool,
    bound_window: Option<xproto::Window>,
    named_pixmap: Option<xproto::Pixmap>,
    pixmap_dims: (u32, u32),
    shm: Option<X11ShmBuffer>,
    last_resolve: Instant,
    start_instant: Instant,
    status: CaptureStatus,
}

impl X11WindowSession {
    fn open(cfg: WindowCaptureConfig) -> CaptureResult<Self> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|err| {
            CaptureError::Platform(format!("failed to connect to X11 display server: {err}"))
        })?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| CaptureError::Platform("X11 screen not found".into()))?
            .root;
        let atoms = EwmhAtoms::intern(&conn)
            .ok_or_else(|| CaptureError::Platform("failed to intern X11 EWMH atoms".into()))?;

        let has_composite = composite::query_version(&conn, 0, 4)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_shm = shm::query_version(&conn)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        let has_xfixes = xfixes::query_version(&conn, 4, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let mut session = Self {
            conn,
            root,
            atoms,
            target_id: cfg.target_id.0,
            priority: cfg.priority,
            capture_cursor: cfg.capture_cursor,
            has_composite,
            has_shm,
            has_xfixes,
            bound_window: None,
            named_pixmap: None,
            pixmap_dims: (0, 0),
            shm: None,
            last_resolve: Instant::now() - Duration::from_secs(10),
            start_instant: Instant::now(),
            status: CaptureStatus::WaitingForTarget,
        };

        session.try_bind_target();
        Ok(session)
    }

    fn release_bound_window(&mut self) {
        if let Some(pix) = self.named_pixmap.take() {
            let _ = self.conn.free_pixmap(pix);
        }
        if let Some(win) = self.bound_window.take()
            && self.has_composite
        {
            let _ = composite::unredirect_window(&self.conn, win, composite::Redirect::AUTOMATIC);
        }
        self.pixmap_dims = (0, 0);
        let _ = self.conn.flush();
    }

    fn try_bind_target(&mut self) {
        self.last_resolve = Instant::now();
        let windows = enumerate_x11_windows_on(&self.conn, self.root, &self.atoms);
        let matched = resolve_x11_window(
            &self.conn,
            self.root,
            &self.atoms,
            &windows,
            &self.target_id,
            self.priority,
        );

        let Some(target) = matched else {
            self.release_bound_window();
            self.status = CaptureStatus::WaitingForTarget;
            return;
        };

        if self.bound_window == Some(target.xid) {
            return;
        }

        self.release_bound_window();
        if self.has_composite {
            let _ = composite::redirect_window(
                &self.conn,
                target.xid,
                composite::Redirect::AUTOMATIC,
            );
            let _ = self.conn.flush();
        }
        self.bound_window = Some(target.xid);
        self.status = if target.is_minimized {
            CaptureStatus::WaitingForTarget
        } else {
            CaptureStatus::Active
        };
    }

    fn ensure_pixmap(&mut self, win: xproto::Window, w: u32, h: u32) -> Option<xproto::Pixmap> {
        if !self.has_composite {
            return None;
        }
        if let Some(pix) = self.named_pixmap
            && self.pixmap_dims == (w, h)
        {
            return Some(pix);
        }
        if let Some(old) = self.named_pixmap.take() {
            let _ = self.conn.free_pixmap(old);
        }
        let pix = self.conn.generate_id().ok()?;
        if composite::name_window_pixmap(&self.conn, win, pix)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some()
        {
            self.named_pixmap = Some(pix);
            self.pixmap_dims = (w, h);
            Some(pix)
        } else {
            None
        }
    }

    fn ensure_shm(&mut self, w: u32, h: u32) {
        if !self.has_shm {
            return;
        }
        if self
            .shm
            .as_ref()
            .is_some_and(|s| s.width == w && s.height == h)
        {
            return;
        }
        if let Some(old) = self.shm.take() {
            old.destroy(&self.conn);
        }
        self.shm = X11ShmBuffer::create(&self.conn, w, h);
    }
}

impl Drop for X11WindowSession {
    fn drop(&mut self) {
        if let Some(shm) = self.shm.take() {
            shm.destroy(&self.conn);
        }
        self.release_bound_window();
    }
}

impl VideoCaptureSession for X11WindowSession {
    fn status(&self) -> CaptureStatus {
        self.status.clone()
    }

    fn set_cursor_visible(&mut self, visible: bool) -> CaptureResult<()> {
        self.capture_cursor = visible;
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        let mut buf = Vec::new();
        self.try_next_frame_with_buf(&mut buf)
    }

    fn try_next_frame_with_buf(
        &mut self,
        reuse: &mut Vec<u8>,
    ) -> CaptureResult<Option<CapturedVideoFrame>> {
        if self.bound_window.is_none() {
            if self.last_resolve.elapsed() >= Duration::from_millis(500) {
                self.try_bind_target();
            }
            if self.bound_window.is_none() {
                self.status = CaptureStatus::WaitingForTarget;
                return Ok(None);
            }
        }

        let Some(win) = self.bound_window else {
            return Ok(None);
        };

        let Ok(attrs) = self
            .conn
            .get_window_attributes(win)
            .and_then(|c| Ok(c.reply()))
            .and_then(|r| r.map_err(|_| x11rb::errors::ConnectionError::UnknownError))
        else {
            // Window closed or destroyed; re-acquire on next poll.
            self.release_bound_window();
            self.status = CaptureStatus::WaitingForTarget;
            return Ok(None);
        };

        if attrs.map_state != MapState::VIEWABLE {
            self.status = CaptureStatus::WaitingForTarget;
            return Ok(None);
        }

        let Ok(geom) = self
            .conn
            .get_geometry(win)
            .and_then(|c| Ok(c.reply()))
            .and_then(|r| r.map_err(|_| x11rb::errors::ConnectionError::UnknownError))
        else {
            self.release_bound_window();
            self.status = CaptureStatus::WaitingForTarget;
            return Ok(None);
        };

        let w = u32::from(geom.width);
        let h = u32::from(geom.height);
        if w == 0 || h == 0 {
            self.status = CaptureStatus::WaitingForTarget;
            return Ok(None);
        }
        let expected_len = (w as usize) * (h as usize) * 4;

        let drawable = self.ensure_pixmap(win, w, h).unwrap_or(win);
        self.ensure_shm(w, h);

        let mut captured = false;
        if let Some(ref shm_buf) = self.shm
            && shm_buf.width == w
            && shm_buf.height == h
            && shm_buf.size >= expected_len
            && shm::get_image(
                &self.conn,
                drawable,
                0,
                0,
                w as u16,
                h as u16,
                !0,
                u8::from(ImageFormat::Z_PIXMAP),
                shm_buf.seg,
                0,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some()
        {
            copy_x11_bgra_opaque(&shm_buf.as_slice()[..expected_len], reuse);
            captured = true;
        }

        if !captured {
            let reply = match self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, drawable, 0, 0, w as u16, h as u16, !0)
                .ok()
                .and_then(|c| c.reply().ok())
            {
                Some(r) => r,
                None => {
                    // Named pixmap may have been invalidated by a resize; recreate next tick.
                    if let Some(old) = self.named_pixmap.take() {
                        let _ = self.conn.free_pixmap(old);
                    }
                    self.pixmap_dims = (0, 0);
                    return Ok(None);
                }
            };
            if reply.data.len() < expected_len {
                return Ok(None);
            }
            copy_x11_bgra_opaque(&reply.data[..expected_len], reuse);
        }

        let cursor = if self.capture_cursor && self.has_xfixes {
            if let Ok(coords) = self
                .conn
                .translate_coordinates(win, self.root, 0, 0)
                .and_then(|c| Ok(c.reply()))
                .and_then(|r| r.map_err(|_| x11rb::errors::ConnectionError::UnknownError))
            {
                composite_xfixes_cursor(
                    &self.conn,
                    i32::from(coords.dst_x),
                    i32::from(coords.dst_y),
                    w,
                    h,
                    reuse,
                )
            } else {
                None
            }
        } else {
            None
        };

        let data = std::mem::take(reuse);
        self.status = CaptureStatus::Active;

        Ok(Some(CapturedVideoFrame {
            timestamp_ns: self.start_instant.elapsed().as_nanos() as u64,
            width: w,
            height: h,
            format: CapturePixelFormat::Bgra8,
            color_space: ColorSpace::Srgb,
            color_range: ColorRange::Full,
            data,
            cursor,
        }))
    }
}

/// Resolves a live X11 window from an OBS `title:class:exe` target ID, `x11:window:<xid>`,
/// or `"any_fullscreen"`.
fn resolve_x11_window<'a>(
    conn: &RustConnection,
    root: xproto::Window,
    atoms: &EwmhAtoms,
    windows: &'a [LiveX11Window],
    raw_id: &str,
    priority: WindowMatchPriority,
) -> Option<&'a LiveX11Window> {
    let trimmed = raw_id.trim();

    if trimmed.eq_ignore_ascii_case("any_fullscreen") {
        let active_xid =
            get_x11_u32_list(conn, root, atoms.net_active_window, u32::from(AtomEnum::WINDOW))
                .first()
                .copied();
        if let Some(active) = active_xid
            && let Some(found) = windows.iter().find(|w| w.xid == active && !w.is_minimized)
        {
            return Some(found);
        }
        return windows
            .iter()
            .filter(|w| !w.is_minimized)
            .max_by_key(|w| u64::from(w.width) * u64::from(w.height));
    }

    if let Some(xid_str) = trimmed.strip_prefix(X11_WINDOW_PREFIX) {
        let parsed = if let Some(hex) = xid_str.strip_prefix("0x") {
            u32::from_str_radix(hex, 16).ok()
        } else {
            xid_str.parse::<u32>().ok()
        };
        if let Some(xid) = parsed {
            return windows.iter().find(|w| w.xid == xid);
        }
    }

    if let Some((title, class, exe)) = decode_window_id(trimmed) {
        let candidates: Vec<WindowCandidate> = windows.iter().map(LiveX11Window::to_candidate).collect();
        if let Some(best) = find_best_window(&candidates, &title, &class, &exe, priority) {
            return windows.iter().find(|w| {
                w.pid == best.pid && w.title == best.title && w.class_name == best.class_name
            });
        }
    }

    // Substring fallback on window title / class / executable.
    let needle = trimmed.to_lowercase();
    if !needle.is_empty() {
        if let Some(w) = windows.iter().find(|w| {
            w.title.to_lowercase().contains(&needle)
                || w.class_name.to_lowercase().contains(&needle)
                || w.executable.to_lowercase().contains(&needle)
        }) {
            return Some(w);
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Shared Event-Driven Video Frame Slot (for Wayland Portal & Grim Workers)
// ---------------------------------------------------------------------------

struct LatestVideoSlot {
    frame: StdMutex<Option<CapturedVideoFrame>>,
    notify: Condvar,
    status: Mutex<CaptureStatus>,
}

impl LatestVideoSlot {
    fn new(initial: CaptureStatus) -> Self {
        Self {
            frame: StdMutex::new(None),
            notify: Condvar::new(),
            status: Mutex::new(initial),
        }
    }

    fn publish(&self, frame: CapturedVideoFrame) {
        if let Ok(mut guard) = self.frame.lock() {
            *guard = Some(frame);
            self.notify.notify_all();
        }
        *self.status.lock() = CaptureStatus::Active;
    }

    fn take(&self) -> Option<CapturedVideoFrame> {
        self.frame.lock().ok()?.take()
    }

    fn wait(&self, timeout: Duration) -> bool {
        let Ok(guard) = self.frame.lock() else {
            return false;
        };
        if guard.is_some() {
            return true;
        }
        self.notify
            .wait_timeout_while(guard, timeout, |slot| slot.is_none())
            .map(|(g, _)| g.is_some())
            .unwrap_or(false)
    }

    fn set_status(&self, status: CaptureStatus) {
        *self.status.lock() = status;
        self.notify.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Wayland XDG Desktop Portal ScreenCast + PipeWire Capture Session
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PortalSourceKind {
    Monitor,
    Window,
}

impl PortalSourceKind {
    /// Bitmask for `org.freedesktop.portal.ScreenCast.SelectSources` (`1 = MONITOR, 2 = WINDOW`).
    fn portal_bitmask(self) -> u32 {
        match self {
            Self::Monitor => 1,
            Self::Window => 2,
        }
    }
}

/// Active Wayland ScreenCast Portal + PipeWire video capture session.
///
/// Negotiates a PipeWire node and file descriptor over D-Bus (`org.freedesktop.portal.ScreenCast`)
/// and streams real frames from PipeWire via `gst-launch-1.0 pipewiresrc ! videoconvert ! y4menc`.
struct WaylandPortalSession {
    slot: Arc<LatestVideoSlot>,
    stop: Arc<AtomicBool>,
    child: Arc<StdMutex<Option<Child>>>,
    session_path: Option<OwnedObjectPath>,
    dbus_conn: Option<DbusConnection>,
    worker: Option<JoinHandle<()>>,
}

impl WaylandPortalSession {
    fn open(kind: PortalSourceKind, capture_cursor: bool) -> CaptureResult<Self> {
        if !is_command_available("gst-launch-1.0") {
            return Err(CaptureError::Unsupported(
                "Wayland PipeWire capture requires `gst-launch-1.0` with `pipewiresrc` and `y4menc` \
                 (install gstreamer1.0-tools, gstreamer1.0-pipewire, and gstreamer1.0-plugins-good / gst-plugins-good)"
                    .into(),
            ));
        }
        if is_command_available("gst-inspect-1.0") {
            if !gst_element_available("pipewiresrc") {
                return Err(CaptureError::Unsupported(
                    "Wayland PipeWire capture requires the GStreamer `pipewiresrc` element \
                     (install gst-plugin-pipewire / gstreamer1.0-pipewire)"
                        .into(),
                ));
            }
            if !gst_element_available("y4menc") {
                return Err(CaptureError::Unsupported(
                    "Wayland PipeWire capture requires the GStreamer `y4menc` element \
                     (install gst-plugins-good / gstreamer1.0-plugins-good)"
                        .into(),
                ));
            }
        }

        let conn = DbusConnection::session().map_err(|err| {
            CaptureError::Platform(format!("failed to connect to session D-Bus for ScreenCast portal: {err}"))
        })?;
        let unique_name = conn
            .unique_name()
            .ok_or_else(|| CaptureError::Platform("D-Bus connection has no unique name".into()))?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");

        let screencast = DbusProxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.ScreenCast",
        )
        .map_err(|err| {
            CaptureError::Platform(format!("failed to create ScreenCast portal proxy: {err}"))
        })?;

        // 1. CreateSession
        let req_tok = next_portal_token("create");
        let sess_tok = next_portal_token("session");
        let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
        create_opts.insert("handle_token", Value::from(req_tok.as_str()));
        create_opts.insert("session_handle_token", Value::from(sess_tok.as_str()));

        let create_results = portal_request_call(&conn, &unique_name, &req_tok, || {
            screencast.call::<_, _, OwnedObjectPath>("CreateSession", &(create_opts,))
        })?;

        let session_handle_str = create_results
            .get("session_handle")
            .and_then(|v| String::try_from(v.clone()).ok())
            .ok_or_else(|| {
                CaptureError::Platform(
                    "ScreenCast portal CreateSession response missing session_handle".into(),
                )
            })?;
        let session_path = OwnedObjectPath::try_from(session_handle_str).map_err(|err| {
            CaptureError::Platform(format!("invalid portal session_handle path: {err}"))
        })?;

        // 2. SelectSources
        let sel_tok = next_portal_token("select");
        let mut sel_opts: HashMap<&str, Value<'_>> = HashMap::new();
        sel_opts.insert("handle_token", Value::from(sel_tok.as_str()));
        sel_opts.insert("types", Value::from(kind.portal_bitmask()));
        sel_opts.insert("multiple", Value::from(false));
        // `cursor_mode`: 1 = Hidden, 2 = Embedded in stream.
        sel_opts.insert(
            "cursor_mode",
            Value::from(if capture_cursor { 2u32 } else { 1u32 }),
        );

        let _ = portal_request_call(&conn, &unique_name, &sel_tok, || {
            screencast.call::<_, _, OwnedObjectPath>(
                "SelectSources",
                &(session_path.as_ref(), sel_opts),
            )
        })?;

        // 3. Start (shows native GNOME/KDE/Hyprland/Sway picker dialog)
        let start_tok = next_portal_token("start");
        let mut start_opts: HashMap<&str, Value<'_>> = HashMap::new();
        start_opts.insert("handle_token", Value::from(start_tok.as_str()));

        let start_results = portal_request_call(&conn, &unique_name, &start_tok, || {
            screencast.call::<_, _, OwnedObjectPath>(
                "Start",
                &(session_path.as_ref(), "", start_opts),
            )
        })?;

        let node_id = extract_portal_stream_node_id(&start_results).ok_or_else(|| {
            CaptureError::TargetNotFound(
                "ScreenCast portal Start response returned no PipeWire stream".into(),
            )
        })?;

        // 4. OpenPipeWireRemote -> OwnedFd
        let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
        let pw_fd: OwnedFd = screencast
            .call("OpenPipeWireRemote", &(session_path.as_ref(), empty_opts))
            .map_err(|err| {
                CaptureError::Platform(format!("OpenPipeWireRemote failed: {err}"))
            })?;

        // Duplicate the PipeWire FD *without* `FD_CLOEXEC` so `gst-launch-1.0` inherits it.
        // SAFETY: `pw_fd.as_raw_fd()` is an open file descriptor owned by `pw_fd`.
        let child_fd = unsafe { libc::fcntl(pw_fd.as_raw_fd(), libc::F_DUPFD, 3) };
        if child_fd < 0 {
            return Err(CaptureError::Platform(
                "failed to duplicate PipeWire remote file descriptor".into(),
            ));
        }

        let fd_arg = format!("fd={child_fd}");
        let path_arg = format!("path={node_id}");
        let spawn_result = Command::new("gst-launch-1.0")
            .args([
                "-q",
                "pipewiresrc",
                &fd_arg,
                &path_arg,
                "do-timestamp=true",
                "keepalive-time=1000",
                "!",
                "videoconvert",
                "!",
                "video/x-raw,format=I420",
                "!",
                "y4menc",
                "!",
                "fdsink",
                "fd=1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();

        // Always close the parent's copy of `child_fd` right after spawn (child has its own ref).
        // SAFETY: `child_fd` was freshly created by `F_DUPFD`.
        unsafe {
            libc::close(child_fd);
        }
        drop(pw_fd);

        let mut proc = spawn_result.map_err(|err| {
            CaptureError::Platform(format!(
                "failed to launch gst-launch-1.0 for PipeWire stream {node_id}: {err}"
            ))
        })?;

        let stdout = proc.stdout.take().ok_or_else(|| {
            let _ = proc.kill();
            let _ = proc.wait();
            CaptureError::Platform("gst-launch-1.0 stdout pipe missing".into())
        })?;
        if let Some(stderr) = proc.stderr.take() {
            let _ = thread::Builder::new()
                .name("robs-wayland-pw-stderr".into())
                .spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            warn!(node_id, stderr = %trimmed, "gst-launch-1.0 PipeWire stderr");
                        }
                    }
                });
        }

        info!(
            node_id,
            ?kind,
            "opened native Wayland ScreenCast Portal + PipeWire capture session"
        );

        let slot = Arc::new(LatestVideoSlot::new(CaptureStatus::WaitingForTarget));
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(StdMutex::new(Some(proc)));

        let slot_w = Arc::clone(&slot);
        let stop_w = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("robs-wayland-pw".into())
            .spawn(move || {
                y4m_reader_worker(stdout, slot_w, stop_w);
            })
            .map_err(|err| {
                if let Ok(mut g) = child.lock()
                    && let Some(mut c) = g.take()
                {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                CaptureError::Platform(format!("failed to spawn PipeWire reader thread: {err}"))
            })?;

        Ok(Self {
            slot,
            stop,
            child,
            session_path: Some(session_path),
            dbus_conn: Some(conn),
            worker: Some(worker),
        })
    }
}

impl Drop for WaylandPortalSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut proc) = guard.take()
        {
            let _ = proc.kill();
            let _ = proc.wait();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let (Some(conn), Some(path)) = (self.dbus_conn.take(), self.session_path.take())
            && let Ok(sess_proxy) = DbusProxy::new(
                &conn,
                "org.freedesktop.portal.Desktop",
                path,
                "org.freedesktop.portal.Session",
            )
        {
            let _ = sess_proxy.call_noreply("Close", &());
        }
    }
}

impl VideoCaptureSession for WaylandPortalSession {
    fn status(&self) -> CaptureStatus {
        self.slot.status.lock().clone()
    }

    fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
        // Portal cursor visibility is negotiated at SelectSources time.
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        Ok(self.slot.take())
    }

    fn try_next_frame_with_buf(
        &mut self,
        _reuse: &mut Vec<u8>,
    ) -> CaptureResult<Option<CapturedVideoFrame>> {
        Ok(self.slot.take())
    }

    fn wait_for_frame(&self, timeout: Duration) -> bool {
        self.slot.wait(timeout)
    }
}

/// Generates a unique D-Bus portal token safe for object paths (`[A-Za-z0-9_]+`).
fn next_portal_token(prefix: &str) -> String {
    let seq = PORTAL_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("robs_{prefix}_{pid}_{seq}")
}

/// Subscribes to `org.freedesktop.portal.Request::Response` on the predicted request object path
/// *before* invoking `make_call`, preventing signal races.
fn portal_request_call<F>(
    conn: &DbusConnection,
    sanitized_sender: &str,
    handle_token: &str,
    make_call: F,
) -> CaptureResult<HashMap<String, OwnedValue>>
where
    F: FnOnce() -> zbus::Result<OwnedObjectPath>,
{
    let expected_path = format!("/org/freedesktop/portal/desktop/request/{sanitized_sender}/{handle_token}");
    let req_proxy = DbusProxy::new(
        conn,
        "org.freedesktop.portal.Desktop",
        expected_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .map_err(|err| CaptureError::Platform(format!("failed to create portal Request proxy: {err}")))?;

    let mut signals = req_proxy.receive_signal("Response").map_err(|err| {
        CaptureError::Platform(format!("failed to subscribe to portal Response signal: {err}"))
    })?;

    let _returned_path = make_call()
        .map_err(|err| CaptureError::Platform(format!("ScreenCast portal call failed: {err}")))?;

    let signal = signals.next().ok_or_else(|| {
        CaptureError::Platform("ScreenCast portal Response signal stream ended".into())
    })?;

    let (response_code, results): (u32, HashMap<String, OwnedValue>) =
        signal.body().deserialize().map_err(|err| {
            CaptureError::Platform(format!("failed to decode portal Response payload: {err}"))
        })?;

    match response_code {
        0 => Ok(results),
        1 => Err(CaptureError::PermissionDenied(
            "Wayland ScreenCast portal request cancelled by user".into(),
        )),
        other => Err(CaptureError::Platform(format!(
            "Wayland ScreenCast portal returned error code {other}"
        ))),
    }
}

/// Extracts the first PipeWire `node_id` from a ScreenCast `Start` portal response `streams` array.
fn extract_portal_stream_node_id(results: &HashMap<String, OwnedValue>) -> Option<u32> {
    let streams_val = results.get("streams")?;
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> =
        streams_val.clone().try_into().ok()?;
    streams.first().map(|(node_id, _)| *node_id)
}

/// Parsed YUV4MPEG2 stream header dimensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Y4mHeader {
    width: u32,
    height: u32,
}

/// Parses a `YUV4MPEG2 W<w> H<h> ...` header line into `(width, height)`.
fn parse_y4m_header(line: &str) -> Option<Y4mHeader> {
    let trimmed = line.trim();
    if !trimmed.starts_with("YUV4MPEG2") {
        return None;
    }
    let mut width = 0u32;
    let mut height = 0u32;
    for tok in trimmed.split_whitespace().skip(1) {
        if let Some(w) = tok.strip_prefix('W') {
            width = w.parse().ok()?;
        } else if let Some(h) = tok.strip_prefix('H') {
            height = h.parse().ok()?;
        }
    }
    if width > 0 && height > 0 {
        Some(Y4mHeader { width, height })
    } else {
        None
    }
}

/// Background reader decoding a `YUV4MPEG2` I420 stream into `LatestVideoSlot`.
fn y4m_reader_worker<R: Read>(reader: R, slot: Arc<LatestVideoSlot>, stop: Arc<AtomicBool>) {
    let mut br = BufReader::with_capacity(256 * 1024, reader);
    let start_instant = Instant::now();
    let mut header_line = String::new();

    if br.read_line(&mut header_line).unwrap_or(0) == 0 {
        if !stop.load(Ordering::Acquire) {
            slot.set_status(CaptureStatus::Failed(
                "PipeWire Y4M stream ended before header".into(),
            ));
        }
        return;
    }

    let Some(hdr) = parse_y4m_header(&header_line) else {
        slot.set_status(CaptureStatus::Failed(format!(
            "invalid YUV4MPEG2 header from PipeWire stream: {}",
            header_line.trim()
        )));
        return;
    };

    let y_len = (hdr.width as usize) * (hdr.height as usize);
    let chroma_len = hdr.width.div_ceil(2) as usize * hdr.height.div_ceil(2) as usize;
    let frame_bytes = y_len + chroma_len * 2;
    let mut frame_hdr = String::new();

    while !stop.load(Ordering::Acquire) {
        frame_hdr.clear();
        match br.read_line(&mut frame_hdr) {
            Ok(0) => break,
            Ok(_) => {
                if !frame_hdr.starts_with("FRAME") {
                    continue;
                }
            }
            Err(_) => break,
        }

        let mut data = vec![0u8; frame_bytes];
        if br.read_exact(&mut data).is_err() {
            break;
        }

        slot.publish(CapturedVideoFrame {
            timestamp_ns: start_instant.elapsed().as_nanos() as u64,
            width: hdr.width,
            height: hdr.height,
            format: CapturePixelFormat::I420,
            color_space: ColorSpace::Bt709,
            color_range: ColorRange::Partial,
            data,
            cursor: None,
        });
    }

    if !stop.load(Ordering::Acquire) {
        slot.set_status(CaptureStatus::Reconnecting);
    }
}

// ---------------------------------------------------------------------------
// Wayland wlroots `grim` Display Capture Fallback
// ---------------------------------------------------------------------------

/// wlroots Wayland display capture session powered by `grim -t ppm`.
struct GrimDisplaySession {
    slot: Arc<LatestVideoSlot>,
    stop: Arc<AtomicBool>,
    capture_cursor: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl GrimDisplaySession {
    fn open(output_name: Option<String>, capture_cursor: bool) -> CaptureResult<Self> {
        if !is_command_available("grim") {
            return Err(CaptureError::Unsupported(
                "grim is not installed for wlroots Wayland display capture".into(),
            ));
        }

        let slot = Arc::new(LatestVideoSlot::new(CaptureStatus::WaitingForTarget));
        let stop = Arc::new(AtomicBool::new(false));
        let cursor_flag = Arc::new(AtomicBool::new(capture_cursor));

        let slot_w = Arc::clone(&slot);
        let stop_w = Arc::clone(&stop);
        let cursor_w = Arc::clone(&cursor_flag);
        let worker = thread::Builder::new()
            .name("robs-grim-capture".into())
            .spawn(move || {
                let start = Instant::now();
                while !stop_w.load(Ordering::Acquire) {
                    let mut cmd = Command::new("grim");
                    cmd.args(["-t", "ppm"]);
                    if cursor_w.load(Ordering::Relaxed) {
                        cmd.arg("-c");
                    }
                    if let Some(ref out_name) = output_name {
                        cmd.args(["-o", out_name]);
                    }
                    cmd.arg("-");
                    cmd.stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());

                    match cmd.output() {
                        Ok(out) if out.status.success() => {
                            if let Some((w, h, bgra)) = parse_ppm_p6_to_bgra8(&out.stdout) {
                                slot_w.publish(CapturedVideoFrame {
                                    timestamp_ns: start.elapsed().as_nanos() as u64,
                                    width: w,
                                    height: h,
                                    format: CapturePixelFormat::Bgra8,
                                    color_space: ColorSpace::Srgb,
                                    color_range: ColorRange::Full,
                                    data: bgra,
                                    cursor: None,
                                });
                            }
                        }
                        Ok(_) => {
                            slot_w.set_status(CaptureStatus::WaitingForTarget);
                            thread::sleep(Duration::from_millis(200));
                        }
                        Err(err) => {
                            slot_w.set_status(CaptureStatus::Failed(format!(
                                "grim execution failed: {err}"
                            )));
                            break;
                        }
                    }
                }
            })
            .map_err(|err| {
                CaptureError::Platform(format!("failed to spawn grim worker thread: {err}"))
            })?;

        Ok(Self {
            slot,
            stop,
            capture_cursor: cursor_flag,
            worker: Some(worker),
        })
    }
}

impl Drop for GrimDisplaySession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl VideoCaptureSession for GrimDisplaySession {
    fn status(&self) -> CaptureStatus {
        self.slot.status.lock().clone()
    }

    fn set_cursor_visible(&mut self, visible: bool) -> CaptureResult<()> {
        self.capture_cursor.store(visible, Ordering::Relaxed);
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        Ok(self.slot.take())
    }

    fn wait_for_frame(&self, timeout: Duration) -> bool {
        self.slot.wait(timeout)
    }
}

/// Parses a binary `P6` PPM image into `(width, height, bgra8)`.
fn parse_ppm_p6_to_bgra8(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !bytes.starts_with(b"P6") {
        return None;
    }
    let mut pos = 2usize;
    let mut tokens = Vec::with_capacity(3);
    while tokens.len() < 3 && pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if start < pos {
            tokens.push(std::str::from_utf8(&bytes[start..pos]).ok()?);
        }
    }
    if tokens.len() < 3 || pos >= bytes.len() {
        return None;
    }
    // Skip the single whitespace byte separating the maxval token from binary RGB payload.
    pos += 1;
    let width: u32 = tokens[0].parse().ok()?;
    let height: u32 = tokens[1].parse().ok()?;
    let maxval: u32 = tokens[2].parse().ok()?;
    if width == 0 || height == 0 || maxval != 255 {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let rgb_len = pixel_count.checked_mul(3)?;
    let rgb = bytes.get(pos..pos + rgb_len)?;
    let mut bgra = Vec::with_capacity(pixel_count * 4);
    for px in rgb.chunks_exact(3) {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(255);
    }
    Some((width, height, bgra))
}

// ---------------------------------------------------------------------------
// Native V4L2 Camera Capture (Pure libc ioctl + mmap, zero C deps)
// ---------------------------------------------------------------------------

#[cfg(target_env = "musl")]
type IoctlRequest = libc::c_int;
#[cfg(not(target_env = "musl"))]
type IoctlRequest = libc::c_ulong;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const V4L2_FRMSIZE_TYPE_DISCRETE: u32 = 1;

// Standard Linux `_IOC` encoding: `(dir << 30) | (size << 16) | (type << 8) | nr`.
const fn v4l2_ioc(dir: u32, nr: u32, size: usize) -> IoctlRequest {
    (((dir) << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as IoctlRequest
}

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const IOC_READ_WRITE: u32 = IOC_READ | IOC_WRITE;

#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union V4l2FormatFmt {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
}

#[repr(C)]
struct V4l2Format {
    type_: u32,
    fmt: V4l2FormatFmt,
}

#[repr(C)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone)]
union V4l2BufferM {
    offset: u32,
    userptr: usize,
    fd: i32,
}

#[repr(C)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct V4l2FrmSizeDiscrete {
    width: u32,
    height: u32,
}

#[repr(C)]
union V4l2FrmSizeUnion {
    discrete: V4l2FrmSizeDiscrete,
    raw: [u32; 6],
}

#[repr(C)]
struct V4l2FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    u: V4l2FrmSizeUnion,
    reserved: [u32; 2],
}

const VIDIOC_QUERYCAP: IoctlRequest =
    v4l2_ioc(IOC_READ, 0, std::mem::size_of::<V4l2Capability>());
const VIDIOC_S_FMT: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 5, std::mem::size_of::<V4l2Format>());
const VIDIOC_REQBUFS: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 8, std::mem::size_of::<V4l2RequestBuffers>());
const VIDIOC_QUERYBUF: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 9, std::mem::size_of::<V4l2Buffer>());
const VIDIOC_QBUF: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 15, std::mem::size_of::<V4l2Buffer>());
const VIDIOC_DQBUF: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 17, std::mem::size_of::<V4l2Buffer>());
const VIDIOC_STREAMON: IoctlRequest = v4l2_ioc(IOC_WRITE, 18, std::mem::size_of::<i32>());
const VIDIOC_STREAMOFF: IoctlRequest = v4l2_ioc(IOC_WRITE, 19, std::mem::size_of::<i32>());
const VIDIOC_ENUM_FRAMESIZES: IoctlRequest =
    v4l2_ioc(IOC_READ_WRITE, 74, std::mem::size_of::<V4l2FrmSizeEnum>());

/// Reads a NUL-terminated ASCII/UTF-8 string from a fixed C byte array.
fn c_bytes_to_string(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_owned()
}

/// Enumerates Video4Linux2 capture cameras at `/dev/video0..63`.
fn enumerate_v4l2_cameras() -> Vec<CaptureTarget> {
    let mut targets = Vec::new();
    for idx in 0..64u32 {
        let path = format!("/dev/video{idx}");
        if !Path::new(&path).exists() {
            continue;
        }
        let Ok(c_path) = CString::new(path.as_bytes()) else {
            continue;
        };
        // SAFETY: Opening `/dev/videoN` read-write non-blocking for capability query.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if fd < 0 {
            continue;
        }

        // SAFETY: Zeroed `V4l2Capability` is valid for `VIDIOC_QUERYCAP`.
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP, &mut cap) };
        if rc == 0 {
            let effective_caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
                cap.device_caps
            } else {
                cap.capabilities
            };
            if (effective_caps & V4L2_CAP_VIDEO_CAPTURE) != 0
                && (effective_caps & V4L2_CAP_STREAMING) != 0
            {
                let card = c_bytes_to_string(&cap.card);
                let mut sizes = Vec::new();
                for fidx in 0..32u32 {
                    // SAFETY: Zeroed `V4l2FrmSizeEnum` is valid for `VIDIOC_ENUM_FRAMESIZES`.
                    let mut fse: V4l2FrmSizeEnum = unsafe { std::mem::zeroed() };
                    fse.index = fidx;
                    fse.pixel_format = V4L2_PIX_FMT_YUYV;
                    if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut fse) } != 0 {
                        break;
                    }
                    if fse.type_ == V4L2_FRMSIZE_TYPE_DISCRETE {
                        // SAFETY: `type_ == V4L2_FRMSIZE_TYPE_DISCRETE` selects `u.discrete`.
                        let d = unsafe { fse.u.discrete };
                        if d.width > 0 && d.height > 0 && !sizes.contains(&(d.width, d.height)) {
                            sizes.push((d.width, d.height));
                        }
                    }
                }
                if sizes.is_empty() {
                    sizes = vec![(1920, 1080), (1280, 720), (640, 480)];
                }
                let display_name = if card.is_empty() {
                    path.clone()
                } else {
                    format!("{card} ({path})")
                };
                targets.push(CaptureTarget {
                    id: CaptureTargetId::new(path),
                    display_name,
                    kind: CaptureKind::Camera,
                    metadata: TargetMetadata::Camera {
                        widths_heights: sizes,
                        has_audio: false,
                    },
                });
            }
        }

        // SAFETY: `fd` is an open file descriptor from `libc::open`.
        unsafe {
            libc::close(fd);
        }
    }
    targets
}

struct MmapBuffer {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: Exclusively owned by `V4l2CameraSession`.
unsafe impl Send for MmapBuffer {}

/// Live Linux V4L2 camera capture session streaming `YUYV` frames via kernel `mmap`.
struct V4l2CameraSession {
    fd: i32,
    width: u32,
    height: u32,
    buffers: Vec<MmapBuffer>,
    streaming: bool,
    start_instant: Instant,
    status: CaptureStatus,
}

impl V4l2CameraSession {
    fn open(cfg: CameraCaptureConfig) -> CaptureResult<Self> {
        let raw_id = cfg.target_id.as_str().trim();
        let device_path = if raw_id.starts_with("/dev/video") {
            raw_id.to_owned()
        } else {
            enumerate_v4l2_cameras()
                .into_iter()
                .next()
                .map(|t| t.id.0)
                .ok_or_else(|| {
                    CaptureError::TargetNotFound(format!(
                        "no V4L2 camera device found matching '{raw_id}'"
                    ))
                })?
        };

        let c_path = CString::new(Path::new(&device_path).as_os_str().as_bytes())
            .map_err(|_| CaptureError::InvalidConfig("invalid V4L2 device path".into()))?;

        // SAFETY: Opening V4L2 device non-blocking for streaming capture.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if fd < 0 {
            return Err(CaptureError::TargetNotFound(format!(
                "failed to open V4L2 camera '{device_path}': {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut session = Self {
            fd,
            width: cfg.width.max(320),
            height: cfg.height.max(240),
            buffers: Vec::new(),
            streaming: false,
            start_instant: Instant::now(),
            status: CaptureStatus::Active,
        };

        // Negotiate YUYV pixel format and dimensions.
        // SAFETY: Zeroed `V4l2Format` initialized for `V4L2_BUF_TYPE_VIDEO_CAPTURE`.
        let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix = V4l2PixFormat {
            width: session.width,
            height: session.height,
            pixelformat: V4L2_PIX_FMT_YUYV,
            field: 0,
            bytesperline: 0,
            sizeimage: 0,
            colorspace: 0,
            priv_: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        };
        if unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut fmt) } != 0 {
            return Err(CaptureError::Platform(format!(
                "VIDIOC_S_FMT failed on '{device_path}': {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `fmt.type_ == V4L2_BUF_TYPE_VIDEO_CAPTURE` selects `fmt.fmt.pix`.
        let negotiated = unsafe { fmt.fmt.pix };
        if negotiated.pixelformat != V4L2_PIX_FMT_YUYV {
            return Err(CaptureError::Unsupported(format!(
                "V4L2 camera '{device_path}' does not support YUYV capture"
            )));
        }
        session.width = negotiated.width;
        session.height = negotiated.height;

        // Request 4 kernel mmap ring buffers.
        let mut req: V4l2RequestBuffers = unsafe { std::mem::zeroed() };
        req.count = 4;
        req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(fd, VIDIOC_REQBUFS, &mut req) } != 0 || req.count == 0 {
            return Err(CaptureError::Platform(format!(
                "VIDIOC_REQBUFS failed on '{device_path}'"
            )));
        }

        for idx in 0..req.count {
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            buf.index = idx;
            if unsafe { libc::ioctl(fd, VIDIOC_QUERYBUF, &mut buf) } != 0 {
                return Err(CaptureError::Platform("VIDIOC_QUERYBUF failed".into()));
            }
            // SAFETY: `memory == V4L2_MEMORY_MMAP` selects `buf.m.offset`.
            let offset = unsafe { buf.m.offset } as libc::off_t;
            let len = buf.length as usize;
            let mapped = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    offset,
                )
            };
            if mapped == libc::MAP_FAILED {
                return Err(CaptureError::Platform("V4L2 mmap failed".into()));
            }
            session.buffers.push(MmapBuffer {
                ptr: mapped.cast::<u8>(),
                len,
            });
            if unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) } != 0 {
                return Err(CaptureError::Platform("VIDIOC_QBUF failed".into()));
            }
        }

        let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as i32;
        if unsafe { libc::ioctl(fd, VIDIOC_STREAMON, &mut buf_type) } != 0 {
            return Err(CaptureError::Platform(format!(
                "VIDIOC_STREAMON failed on '{device_path}'"
            )));
        }
        session.streaming = true;

        info!(
            device = %device_path,
            width = session.width,
            height = session.height,
            "opened native Linux V4L2 camera session"
        );
        Ok(session)
    }
}

impl Drop for V4l2CameraSession {
    fn drop(&mut self) {
        if self.streaming {
            let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as i32;
            // SAFETY: Stopping active V4L2 capture stream before unmapping buffers.
            unsafe {
                libc::ioctl(self.fd, VIDIOC_STREAMOFF, &mut buf_type);
            }
            self.streaming = false;
        }
        for b in self.buffers.drain(..) {
            // SAFETY: Each pointer/len came from `libc::mmap`.
            unsafe {
                libc::munmap(b.ptr.cast::<libc::c_void>(), b.len);
            }
        }
        if self.fd >= 0 {
            // SAFETY: Closing owned V4L2 file descriptor.
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

impl VideoCaptureSession for V4l2CameraSession {
    fn status(&self) -> CaptureStatus {
        self.status.clone()
    }

    fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        let mut buf = Vec::new();
        self.try_next_frame_with_buf(&mut buf)
    }

    fn try_next_frame_with_buf(
        &mut self,
        reuse: &mut Vec<u8>,
    ) -> CaptureResult<Option<CapturedVideoFrame>> {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: Polling a single open file descriptor with 0 ms timeout (non-blocking).
        let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
        if ready <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return Ok(None);
        }

        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(self.fd, VIDIOC_DQBUF, &mut buf) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            self.status = CaptureStatus::Reconnecting;
            return Err(CaptureError::DeviceLost(format!("V4L2 VIDIOC_DQBUF failed: {err}")));
        }

        let idx = buf.index as usize;
        let used = buf.bytesused as usize;
        if let Some(mapped) = self.buffers.get(idx) {
            let avail = used.min(mapped.len);
            // SAFETY: `mapped.ptr` is readable for `avail <= mapped.len` while dequeued.
            let yuyv = unsafe { std::slice::from_raw_parts(mapped.ptr, avail) };
            yuyv_to_bgra8(yuyv, self.width, self.height, reuse);
        }

        // Immediately re-queue the buffer for the driver.
        let _ = unsafe { libc::ioctl(self.fd, VIDIOC_QBUF, &mut buf) };

        let expected = (self.width as usize) * (self.height as usize) * 4;
        if reuse.len() != expected {
            return Ok(None);
        }

        let data = std::mem::take(reuse);
        self.status = CaptureStatus::Active;

        Ok(Some(CapturedVideoFrame {
            timestamp_ns: self.start_instant.elapsed().as_nanos() as u64,
            width: self.width,
            height: self.height,
            format: CapturePixelFormat::Bgra8,
            color_space: ColorSpace::Bt601,
            color_range: ColorRange::Partial,
            data,
            cursor: None,
        }))
    }

    fn wait_for_frame(&self, timeout: Duration) -> bool {
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: Blocking poll on owned V4L2 file descriptor.
        unsafe { libc::poll(&mut pfd, 1, timeout_ms) > 0 && (pfd.revents & libc::POLLIN) != 0 }
    }
}

/// Converts packed `YUYV` (4:2:2 `[Y0, U, Y1, V]`) to opaque `Bgra8` using BT.601 integer math.
fn yuyv_to_bgra8(yuyv: &[u8], width: u32, height: u32, dst: &mut Vec<u8>) {
    let pixels = (width as usize).saturating_mul(height as usize);
    dst.clear();
    dst.resize(pixels * 4, 255);
    let pairs = (pixels / 2).min(yuyv.len() / 4);

    for i in 0..pairs {
        let base = i * 4;
        let y0 = i32::from(yuyv[base]);
        let u = i32::from(yuyv[base + 1]) - 128;
        let y1 = i32::from(yuyv[base + 2]);
        let v = i32::from(yuyv[base + 3]) - 128;

        let out_base = i * 8;
        let c0 = (y0 - 16).max(0) * 298;
        let c1 = (y1 - 16).max(0) * 298;

        let r0 = ((c0 + 409 * v + 128) >> 8).clamp(0, 255) as u8;
        let g0 = ((c0 - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
        let b0 = ((c0 + 516 * u + 128) >> 8).clamp(0, 255) as u8;

        let r1 = ((c1 + 409 * v + 128) >> 8).clamp(0, 255) as u8;
        let g1 = ((c1 - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
        let b1 = ((c1 + 516 * u + 128) >> 8).clamp(0, 255) as u8;

        dst[out_base] = b0;
        dst[out_base + 1] = g0;
        dst[out_base + 2] = r0;
        dst[out_base + 3] = 255;

        dst[out_base + 4] = b1;
        dst[out_base + 5] = g1;
        dst[out_base + 6] = r1;
        dst[out_base + 7] = 255;
    }
}

// ---------------------------------------------------------------------------
// Linux Audio Enumeration & Capture (PulseAudio/PipeWire `pactl`/`parec` + `cpal`)
// ---------------------------------------------------------------------------

/// Parsed entry from `pactl list short sources`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PactlSource {
    name: String,
    channels: u16,
    sample_rate: u32,
    is_monitor: bool,
}

/// Parses `pactl list short sources` tabular output.
fn parse_pactl_short_sources(stdout: &str) -> Vec<PactlSource> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let name = cols[1].trim();
        if name.is_empty() {
            continue;
        }
        let fmt_col = cols[3];
        let mut channels = 2u16;
        let mut sample_rate = 48_000u32;
        for tok in fmt_col.split_whitespace() {
            if let Some(ch) = tok.strip_suffix("ch") {
                if let Ok(parsed) = ch.parse::<u16>() {
                    channels = parsed.max(1);
                }
            } else if let Some(hz) = tok.strip_suffix("Hz") {
                if let Ok(parsed) = hz.parse::<u32>() {
                    sample_rate = parsed.max(8_000);
                }
            }
        }
        out.push(PactlSource {
            name: name.to_owned(),
            channels,
            sample_rate,
            is_monitor: name.ends_with(".monitor"),
        });
    }
    out
}

/// Parsed application audio playback stream from `pactl list sink-inputs`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PactlSinkInput {
    index: u32,
    pid: u32,
    app_name: String,
    binary: String,
    media_name: String,
}

/// Parses `pactl list sink-inputs` into active per-application audio streams.
fn parse_pactl_sink_inputs(stdout: &str) -> Vec<PactlSinkInput> {
    let mut out = Vec::new();
    let mut current: Option<PactlSinkInput> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            if let Some(item) = current.take() {
                out.push(item);
            }
            if let Ok(index) = rest.trim().parse::<u32>() {
                current = Some(PactlSinkInput {
                    index,
                    pid: 0,
                    app_name: String::new(),
                    binary: String::new(),
                    media_name: String::new(),
                });
            }
            continue;
        }
        let Some(ref mut item) = current else {
            continue;
        };
        if let Some((key, val)) = trimmed.split_once('=') {
            let k = key.trim();
            let v = val.trim().trim_matches('"');
            match k {
                "application.process.id" => item.pid = v.parse().unwrap_or(0),
                "application.name" => item.app_name = v.to_owned(),
                "application.process.binary" => item.binary = v.to_owned(),
                "media.name" => item.media_name = v.to_owned(),
                _ => {}
            }
        }
    }
    if let Some(item) = current {
        out.push(item);
    }
    out
}

fn enumerate_linux_audio_inputs() -> Vec<CaptureTarget> {
    let mut targets = Vec::new();

    if let Some(stdout) = run_probe_command("pactl", &["list", "short", "sources"]) {
        let default_src = run_probe_command("pactl", &["get-default-source"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        for src in parse_pactl_short_sources(&stdout)
            .into_iter()
            .filter(|s| !s.is_monitor)
        {
            let is_default = !default_src.is_empty() && src.name == default_src;
            targets.push(CaptureTarget {
                id: CaptureTargetId::new(format!("{PULSE_INPUT_PREFIX}{}", src.name)),
                display_name: if is_default {
                    format!("{} (Default)", src.name)
                } else {
                    src.name
                },
                kind: CaptureKind::AudioInput,
                metadata: TargetMetadata::AudioDevice {
                    is_default,
                    sample_rate: src.sample_rate,
                    channels: src.channels,
                    is_loopback: false,
                },
            });
        }
    }

    if targets.is_empty() {
        let host = cpal::default_host();
        let default_name = host
            .default_input_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_default();
        if let Ok(devs) = host.input_devices() {
            for dev in devs {
                let Ok(name) = dev.name() else {
                    continue;
                };
                let (sample_rate, channels) = dev
                    .default_input_config()
                    .map(|c| (c.sample_rate().0, c.channels()))
                    .unwrap_or((48_000, 2));
                let is_default = !default_name.is_empty() && name == default_name;
                targets.push(CaptureTarget {
                    id: CaptureTargetId::new(format!("{AUDIO_INPUT_PREFIX}{name}")),
                    display_name: name,
                    kind: CaptureKind::AudioInput,
                    metadata: TargetMetadata::AudioDevice {
                        is_default,
                        sample_rate,
                        channels,
                        is_loopback: false,
                    },
                });
            }
        }
    }

    targets
}

fn enumerate_linux_audio_outputs() -> Vec<CaptureTarget> {
    let mut targets = Vec::new();

    if let Some(stdout) = run_probe_command("pactl", &["list", "short", "sources"]) {
        let default_monitor = run_probe_command("pactl", &["get-default-sink"])
            .map(|s| format!("{}.monitor", s.trim()))
            .unwrap_or_default();
        for src in parse_pactl_short_sources(&stdout)
            .into_iter()
            .filter(|s| s.is_monitor)
        {
            let is_default = !default_monitor.is_empty() && src.name == default_monitor;
            let friendly = src.name.strip_suffix(".monitor").unwrap_or(&src.name);
            targets.push(CaptureTarget {
                id: CaptureTargetId::new(format!("{PULSE_OUTPUT_PREFIX}{}", src.name)),
                display_name: if is_default {
                    format!("Monitor of {friendly} (Default)")
                } else {
                    format!("Monitor of {friendly}")
                },
                kind: CaptureKind::AudioOutput,
                metadata: TargetMetadata::AudioDevice {
                    is_default,
                    sample_rate: src.sample_rate,
                    channels: src.channels,
                    is_loopback: true,
                },
            });
        }
    }

    if targets.is_empty() {
        let host = cpal::default_host();
        let default_name = host
            .default_output_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_default();
        if let Ok(devs) = host.output_devices() {
            for dev in devs {
                let Ok(name) = dev.name() else {
                    continue;
                };
                let (sample_rate, channels) = dev
                    .default_output_config()
                    .map(|c| (c.sample_rate().0, c.channels()))
                    .unwrap_or((48_000, 2));
                let is_default = !default_name.is_empty() && name == default_name;
                targets.push(CaptureTarget {
                    id: CaptureTargetId::new(format!("{AUDIO_OUTPUT_PREFIX}{name}")),
                    display_name: name,
                    kind: CaptureKind::AudioOutput,
                    metadata: TargetMetadata::AudioDevice {
                        is_default,
                        sample_rate,
                        channels,
                        is_loopback: true,
                    },
                });
            }
        }
    }

    targets
}

fn enumerate_linux_process_audio_targets() -> Vec<CaptureTarget> {
    let mut targets = Vec::new();
    let mut seen_pids = Vec::new();

    if let Some(stdout) = run_probe_command("pactl", &["list", "sink-inputs"]) {
        for si in parse_pactl_sink_inputs(&stdout) {
            if si.pid != 0 && seen_pids.contains(&si.pid) {
                continue;
            }
            if si.pid != 0 {
                seen_pids.push(si.pid);
            }
            let title = if !si.media_name.is_empty() {
                si.media_name.clone()
            } else {
                si.app_name.clone()
            };
            let exe = if !si.binary.is_empty() {
                si.binary.clone()
            } else {
                read_proc_executable(si.pid)
            };
            let encoded = encode_window_id(&title, &si.app_name, &exe);
            let display = if !si.app_name.is_empty() && !title.is_empty() && title != si.app_name {
                format!("[{}] {}", si.app_name, title)
            } else if !si.app_name.is_empty() {
                si.app_name.clone()
            } else {
                exe.clone()
            };
            targets.push(CaptureTarget {
                id: CaptureTargetId::new(encoded),
                display_name: display,
                kind: CaptureKind::ProcessAudio,
                metadata: TargetMetadata::Window {
                    title,
                    class_name: si.app_name,
                    executable: exe,
                    pid: si.pid,
                    is_minimized: false,
                },
            });
        }
    }

    // Also include live X11 windows so silent apps can be selected before they play audio.
    for w in enumerate_linux_windows() {
        if w.id.as_str() == WAYLAND_PORTAL_WINDOW_ID {
            continue;
        }
        if let TargetMetadata::Window { pid, .. } = w.metadata
            && pid != 0
            && seen_pids.contains(&pid)
        {
            continue;
        }
        targets.push(CaptureTarget {
            kind: CaptureKind::ProcessAudio,
            ..w
        });
    }

    targets
}

/// Shared bounded audio chunk queue drained by [`AudioCaptureSession::drain_chunks`].
struct SharedAudioQueue {
    chunks: Mutex<VecDeque<CapturedAudioChunk>>,
    status: Mutex<CaptureStatus>,
}

impl SharedAudioQueue {
    fn new(initial: CaptureStatus) -> Self {
        Self {
            chunks: Mutex::new(VecDeque::with_capacity(16)),
            status: Mutex::new(initial),
        }
    }

    fn push(&self, chunk: CapturedAudioChunk) {
        let mut guard = self.chunks.lock();
        if guard.len() >= MAX_QUEUED_AUDIO_CHUNKS {
            guard.pop_front();
        }
        guard.push_back(chunk);
    }

    fn set_status(&self, status: CaptureStatus) {
        *self.status.lock() = status;
    }
}

fn channels_to_speaker_layout(channels: usize) -> SpeakerLayout {
    match channels {
        1 => SpeakerLayout::Mono,
        2 => SpeakerLayout::Stereo,
        3 => SpeakerLayout::Surround2_1,
        4 => SpeakerLayout::Surround4_0,
        5 => SpeakerLayout::Surround4_1,
        6 => SpeakerLayout::Surround5_1,
        8 => SpeakerLayout::Surround7_1,
        _ => SpeakerLayout::Stereo,
    }
}

fn deinterleave_to_planar<T: Copy>(
    interleaved: &[T],
    input_channels: usize,
    layout: SpeakerLayout,
    convert: impl Fn(T) -> f32,
) -> (Vec<Vec<f32>>, usize, bool) {
    let out_channels = layout.channels();
    if input_channels == 0 || out_channels == 0 {
        return (vec![Vec::new(); out_channels], 0, true);
    }
    let frames = interleaved.len() / input_channels;
    if frames == 0 {
        return (vec![Vec::new(); out_channels], 0, true);
    }
    let mut planes = vec![Vec::with_capacity(frames); out_channels];
    let mut peak = 0.0_f32;
    for frame in interleaved.chunks_exact(input_channels) {
        for (ch, plane) in planes.iter_mut().enumerate() {
            let sample = convert(frame[ch.min(input_channels - 1)]);
            peak = peak.max(sample.abs());
            plane.push(sample);
        }
    }
    (planes, frames, peak <= 1e-6)
}

/// Opens the best available Linux audio capture session (`parec` for PulseAudio/PipeWire loopback
/// & per-app audio, or `cpal` ALSA fallback for microphones).
fn open_linux_audio_session(cfg: AudioCaptureConfig) -> CaptureResult<Box<dyn AudioCaptureSession>> {
    match &cfg.target {
        AudioCaptureTarget::ProcessWindow {
            target_id,
            priority,
        } => {
            if !is_command_available("parec") || !is_command_available("pactl") {
                return Err(CaptureError::Unsupported(
                    "per-application audio capture on Linux requires PulseAudio/PipeWire `pactl` and `parec`"
                        .into(),
                ));
            }
            Ok(Box::new(ParecAudioSession::open_process(
                target_id.0.clone(),
                *priority,
                cfg.use_device_timing,
            )?))
        }
        AudioCaptureTarget::DefaultOutput => {
            if is_command_available("parec") {
                let monitor_source = run_probe_command("pactl", &["get-default-sink"])
                    .map(|s| format!("{}.monitor", s.trim()))
                    .filter(|s| s != ".monitor");
                if let Some(src) = monitor_source {
                    return Ok(Box::new(ParecAudioSession::open_device(
                        Some(src),
                        cfg.use_device_timing,
                    )?));
                }
            }
            Err(CaptureError::TargetNotFound(
                "desktop audio loopback requires PulseAudio or PipeWire (`pactl`/`parec`)".into(),
            ))
        }
        AudioCaptureTarget::Device(id) => {
            let raw = id.as_str().trim();
            if let Some(src) = raw
                .strip_prefix(PULSE_OUTPUT_PREFIX)
                .or_else(|| raw.strip_prefix(PULSE_INPUT_PREFIX))
            {
                if is_command_available("parec") {
                    return Ok(Box::new(ParecAudioSession::open_device(
                        (!src.is_empty()).then(|| src.to_owned()),
                        cfg.use_device_timing,
                    )?));
                }
            }
            if raw.ends_with(".monitor") && is_command_available("parec") {
                return Ok(Box::new(ParecAudioSession::open_device(
                    Some(raw.to_owned()),
                    cfg.use_device_timing,
                )?));
            }
            if let Ok(session) = LinuxCpalAudioSession::open(cfg.clone()) {
                return Ok(Box::new(session));
            }
            if is_command_available("parec") {
                let dev = (!raw.is_empty() && !raw.eq_ignore_ascii_case("default"))
                    .then(|| raw.to_owned());
                return Ok(Box::new(ParecAudioSession::open_device(
                    dev,
                    cfg.use_device_timing,
                )?));
            }
            Err(CaptureError::TargetNotFound(raw.to_owned()))
        }
        AudioCaptureTarget::DefaultInput => {
            if is_command_available("parec") {
                let default_src = run_probe_command("pactl", &["get-default-source"])
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if let Ok(session) =
                    ParecAudioSession::open_device(default_src, cfg.use_device_timing)
                {
                    return Ok(Box::new(session));
                }
            }
            Ok(Box::new(LinuxCpalAudioSession::open(cfg)?))
        }
    }
}

/// PulseAudio / PipeWire-Pulse audio capture session powered by `parec`.
struct ParecAudioSession {
    shared: Arc<SharedAudioQueue>,
    stop: Arc<AtomicBool>,
    child: Arc<StdMutex<Option<Child>>>,
    worker: Option<JoinHandle<()>>,
}

impl ParecAudioSession {
    fn open_device(device: Option<String>, use_device_timing: bool) -> CaptureResult<Self> {
        let shared = Arc::new(SharedAudioQueue::new(CaptureStatus::Active));
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(StdMutex::new(None));

        let mut proc = spawn_parec(device.as_deref(), None)?;
        let stdout = proc.stdout.take().ok_or_else(|| {
            let _ = proc.kill();
            let _ = proc.wait();
            CaptureError::Platform("parec stdout pipe missing".into())
        })?;
        if let Ok(mut g) = child.lock() {
            *g = Some(proc);
        }

        let shared_w = Arc::clone(&shared);
        let stop_w = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("robs-parec-audio".into())
            .spawn(move || {
                read_parec_pcm_stream(stdout, use_device_timing, &shared_w, &stop_w);
            })
            .map_err(|err| {
                CaptureError::Platform(format!("failed to spawn parec reader thread: {err}"))
            })?;

        Ok(Self {
            shared,
            stop,
            child,
            worker: Some(worker),
        })
    }

    fn open_process(
        target_id: String,
        priority: WindowMatchPriority,
        use_device_timing: bool,
    ) -> CaptureResult<Self> {
        let shared = Arc::new(SharedAudioQueue::new(CaptureStatus::WaitingForTarget));
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(StdMutex::new(None));

        let shared_w = Arc::clone(&shared);
        let stop_w = Arc::clone(&stop);
        let child_w = Arc::clone(&child);
        let worker = thread::Builder::new()
            .name("robs-parec-process".into())
            .spawn(move || {
                while !stop_w.load(Ordering::Acquire) {
                    if let Some(sink_input_idx) =
                        resolve_process_sink_input_index(&target_id, priority)
                        && let Ok(mut proc) = spawn_parec(None, Some(sink_input_idx))
                    {
                        if let Some(stdout) = proc.stdout.take() {
                            if let Ok(mut g) = child_w.lock() {
                                *g = Some(proc);
                            }
                            shared_w.set_status(CaptureStatus::Active);
                            read_parec_pcm_stream(stdout, use_device_timing, &shared_w, &stop_w);
                            if let Ok(mut g) = child_w.lock()
                                && let Some(mut c) = g.take()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                        } else {
                            let _ = proc.kill();
                            let _ = proc.wait();
                        }
                    }
                    if stop_w.load(Ordering::Acquire) {
                        break;
                    }
                    shared_w.set_status(CaptureStatus::WaitingForTarget);
                    thread::sleep(Duration::from_millis(750));
                }
            })
            .map_err(|err| {
                CaptureError::Platform(format!("failed to spawn process audio worker: {err}"))
            })?;

        Ok(Self {
            shared,
            stop,
            child,
            worker: Some(worker),
        })
    }
}

impl Drop for ParecAudioSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut g) = self.child.lock()
            && let Some(mut c) = g.take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl AudioCaptureSession for ParecAudioSession {
    fn status(&self) -> CaptureStatus {
        self.shared.status.lock().clone()
    }

    fn sample_rate(&self) -> u32 {
        PULSE_SAMPLE_RATE
    }

    fn layout(&self) -> SpeakerLayout {
        SpeakerLayout::Stereo
    }

    fn drain_chunks(&mut self, out: &mut Vec<CapturedAudioChunk>) -> CaptureResult<()> {
        let mut guard = self.shared.chunks.lock();
        out.extend(guard.drain(..));
        Ok(())
    }
}

fn spawn_parec(device: Option<&str>, monitor_stream: Option<u32>) -> CaptureResult<Child> {
    let mut cmd = Command::new("parec");
    cmd.args([
        "--raw",
        "--format=float32le",
        "--rate=48000",
        "--channels=2",
        "--latency-msec=20",
    ]);
    if let Some(idx) = monitor_stream {
        cmd.arg(format!("--monitor-stream={idx}"));
    } else if let Some(dev) = device {
        cmd.arg(format!("--device={dev}"));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| CaptureError::Platform(format!("failed to start parec: {err}")))
}

fn read_parec_pcm_stream<R: Read>(
    mut reader: R,
    use_device_timing: bool,
    shared: &SharedAudioQueue,
    stop: &AtomicBool,
) {
    let bytes_per_chunk = PAREC_CHUNK_FRAMES * PULSE_CHANNELS * std::mem::size_of::<f32>();
    let mut raw = vec![0u8; bytes_per_chunk];
    let mut samples = vec![0.0_f32; PAREC_CHUNK_FRAMES * PULSE_CHANNELS];
    let start = Instant::now();
    let mut total_frames = 0u64;

    while !stop.load(Ordering::Acquire) {
        if reader.read_exact(&mut raw).is_err() {
            if !stop.load(Ordering::Acquire) {
                shared.set_status(CaptureStatus::Reconnecting);
            }
            break;
        }
        for (dst, chunk) in samples.iter_mut().zip(raw.chunks_exact(4)) {
            *dst = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let (planes, frames, is_silent) =
            deinterleave_to_planar(&samples, PULSE_CHANNELS, SpeakerLayout::Stereo, |s| s);
        if frames == 0 {
            continue;
        }
        let timestamp_ns = if use_device_timing {
            let ts = ((u128::from(total_frames) * 1_000_000_000u128)
                / u128::from(PULSE_SAMPLE_RATE)) as u64;
            total_frames = total_frames.saturating_add(frames as u64);
            ts
        } else {
            start.elapsed().as_nanos() as u64
        };
        shared.push(CapturedAudioChunk {
            timestamp_ns,
            sample_rate: PULSE_SAMPLE_RATE,
            layout: SpeakerLayout::Stereo,
            frames,
            planes,
            is_silent,
        });
    }
}

/// Resolves a PulseAudio / PipeWire sink-input index matching an OBS window target ID.
fn resolve_process_sink_input_index(
    target_id: &str,
    priority: WindowMatchPriority,
) -> Option<u32> {
    let stdout = run_probe_command("pactl", &["list", "sink-inputs"])?;
    let inputs = parse_pactl_sink_inputs(&stdout);
    if inputs.is_empty() {
        return None;
    }

    // First try resolving the owning PID via live X11 windows.
    if let Ok((conn, screen_num)) = x11rb::connect(None)
        && let Some(screen) = conn.setup().roots.get(screen_num)
        && let Some(atoms) = EwmhAtoms::intern(&conn)
    {
        let windows = enumerate_x11_windows_on(&conn, screen.root, &atoms);
        if let Some(win) = resolve_x11_window(&conn, screen.root, &atoms, &windows, target_id, priority)
            && win.pid != 0
            && let Some(si) = inputs.iter().find(|i| i.pid == win.pid)
        {
            return Some(si.index);
        }
    }

    // Match directly against `pactl list sink-inputs` metadata (works on pure Wayland too).
    if let Some((title, class, exe)) = decode_window_id(target_id) {
        let candidates: Vec<WindowCandidate> = inputs
            .iter()
            .map(|si| WindowCandidate {
                title: if si.media_name.is_empty() {
                    si.app_name.clone()
                } else {
                    si.media_name.clone()
                },
                class_name: si.app_name.clone(),
                executable: if si.binary.is_empty() {
                    read_proc_executable(si.pid)
                } else {
                    si.binary.clone()
                },
                pid: si.pid,
            })
            .collect();
        if let Some(best) = find_best_window(&candidates, &title, &class, &exe, priority)
            && let Some(si) = inputs.iter().find(|i| i.pid == best.pid)
        {
            return Some(si.index);
        }
    }

    None
}

/// Native `cpal` (ALSA) audio input session fallback for Linux.
struct LinuxCpalAudioSession {
    shared: Arc<SharedAudioQueue>,
    sample_rate: u32,
    layout: SpeakerLayout,
    stop_tx: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

struct CpalInitInfo {
    sample_rate: u32,
    layout: SpeakerLayout,
}

impl LinuxCpalAudioSession {
    fn open(cfg: AudioCaptureConfig) -> CaptureResult<Self> {
        let shared = Arc::new(SharedAudioQueue::new(CaptureStatus::Active));
        let shared_w = Arc::clone(&shared);
        let (init_tx, init_rx) = mpsc::sync_channel::<CaptureResult<CpalInitInfo>>(1);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let worker = thread::Builder::new()
            .name("robs-linux-cpal".into())
            .spawn(move || {
                cpal_worker_main(cfg, shared_w, init_tx, stop_rx);
            })
            .map_err(|err| {
                CaptureError::Platform(format!("failed to spawn cpal audio worker: {err}"))
            })?;

        let init = match init_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(info)) => info,
            Ok(Err(err)) => {
                drop(stop_tx);
                let _ = worker.join();
                return Err(err);
            }
            Err(_) => {
                drop(stop_tx);
                let _ = worker.join();
                return Err(CaptureError::Platform(
                    "Linux cpal audio initialization timed out".into(),
                ));
            }
        };

        Ok(Self {
            shared,
            sample_rate: init.sample_rate,
            layout: init.layout,
            stop_tx: Some(stop_tx),
            worker: Some(worker),
        })
    }
}

impl Drop for LinuxCpalAudioSession {
    fn drop(&mut self) {
        drop(self.stop_tx.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl AudioCaptureSession for LinuxCpalAudioSession {
    fn status(&self) -> CaptureStatus {
        self.shared.status.lock().clone()
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn layout(&self) -> SpeakerLayout {
        self.layout
    }

    fn drain_chunks(&mut self, out: &mut Vec<CapturedAudioChunk>) -> CaptureResult<()> {
        let mut guard = self.shared.chunks.lock();
        out.extend(guard.drain(..));
        Ok(())
    }
}

fn cpal_worker_main(
    cfg: AudioCaptureConfig,
    shared: Arc<SharedAudioQueue>,
    init_tx: mpsc::SyncSender<CaptureResult<CpalInitInfo>>,
    stop_rx: mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let device_res = match &cfg.target {
        AudioCaptureTarget::DefaultInput => host.default_input_device().ok_or_else(|| {
            CaptureError::TargetNotFound("no default ALSA audio input device available".into())
        }),
        AudioCaptureTarget::Device(id) => {
            let raw = id.as_str().trim();
            let stripped = raw.strip_prefix(AUDIO_INPUT_PREFIX).unwrap_or(raw);
            if stripped.is_empty() || stripped.eq_ignore_ascii_case("default") {
                host.default_input_device().ok_or_else(|| {
                    CaptureError::TargetNotFound("no default ALSA audio input device".into())
                })
            } else {
                host.input_devices()
                    .map_err(|_| CaptureError::TargetNotFound(raw.to_owned()))
                    .and_then(|mut devs| {
                        devs.find(|d| {
                            d.name()
                                .map(|n| n.eq_ignore_ascii_case(stripped))
                                .unwrap_or(false)
                        })
                        .ok_or_else(|| CaptureError::TargetNotFound(raw.to_owned()))
                    })
            }
        }
        _ => Err(CaptureError::Unsupported(
            "ALSA cpal backend only supports input devices".into(),
        )),
    };

    let result: CaptureResult<(Stream, CpalInitInfo)> = (|| {
        let device = device_res?;
        let supported = device.default_input_config().map_err(|err| {
            CaptureError::TargetNotFound(format!("default input config unavailable: {err}"))
        })?;
        let sample_rate = supported.sample_rate().0;
        let sample_format = supported.sample_format();
        let channels = supported.channels() as usize;
        let layout = channels_to_speaker_layout(channels);
        let stream_config: StreamConfig = supported.into();

        let stream = build_cpal_input_stream(
            &device,
            &stream_config,
            sample_format,
            sample_rate,
            layout,
            cfg.use_device_timing,
            Arc::clone(&shared),
        )?;
        stream.play().map_err(|err| {
            CaptureError::Platform(format!("failed to start ALSA capture stream: {err}"))
        })?;
        Ok((
            stream,
            CpalInitInfo {
                sample_rate,
                layout,
            },
        ))
    })();

    match result {
        Ok((stream, info)) => {
            let _ = init_tx.send(Ok(info));
            let _ = stop_rx.recv();
            let _ = stream.pause();
            drop(stream);
        }
        Err(err) => {
            shared.set_status(CaptureStatus::Failed(err.to_string()));
            let _ = init_tx.send(Err(err));
        }
    }
}

fn build_cpal_input_stream(
    device: &cpal::Device,
    stream_config: &StreamConfig,
    sample_format: SampleFormat,
    sample_rate: u32,
    layout: SpeakerLayout,
    use_device_timing: bool,
    shared: Arc<SharedAudioQueue>,
) -> CaptureResult<Stream> {
    let input_channels = stream_config.channels as usize;
    let start_instant = Instant::now();
    let err_shared = Arc::clone(&shared);
    let err_fn = move |err: cpal::StreamError| {
        warn!(error = %err, "Linux cpal capture stream error");
        err_shared.set_status(CaptureStatus::Failed(err.to_string()));
    };

    macro_rules! build_fmt {
        ($ty:ty, $conv:expr) => {{
            let q = Arc::clone(&shared);
            let mut emitted_frames = 0u64;
            device
                .build_input_stream(
                    stream_config,
                    move |data: &[$ty], _: &cpal::InputCallbackInfo| {
                        let (planes, frames, is_silent) =
                            deinterleave_to_planar(data, input_channels, layout, $conv);
                        if frames == 0 {
                            return;
                        }
                        let timestamp_ns = if use_device_timing {
                            let ts = ((u128::from(emitted_frames) * 1_000_000_000u128)
                                / u128::from(sample_rate.max(1)))
                                as u64;
                            emitted_frames = emitted_frames.saturating_add(frames as u64);
                            ts
                        } else {
                            start_instant.elapsed().as_nanos() as u64
                        };
                        q.push(CapturedAudioChunk {
                            timestamp_ns,
                            sample_rate,
                            layout,
                            frames,
                            planes,
                            is_silent,
                        });
                    },
                    err_fn,
                    None,
                )
                .map_err(|err| {
                    CaptureError::Platform(format!("failed to build ALSA input stream: {err}"))
                })
        }};
    }

    match sample_format {
        SampleFormat::F32 => build_fmt!(f32, |s: f32| s),
        SampleFormat::F64 => build_fmt!(f64, |s: f64| s as f32),
        SampleFormat::I16 => build_fmt!(i16, |s: i16| f32::from(s) / 32_768.0),
        SampleFormat::U16 => build_fmt!(u16, |s: u16| (f32::from(s) - 32_768.0) / 32_768.0),
        SampleFormat::I32 => build_fmt!(i32, |s: i32| (s as f32) / 2_147_483_648.0),
        SampleFormat::U32 => {
            build_fmt!(u32, |s: u32| ((s as f64) - 2_147_483_648.0) as f32
                / 2_147_483_648.0)
        }
        SampleFormat::I8 => build_fmt!(i8, |s: i8| f32::from(s) / 128.0),
        SampleFormat::U8 => build_fmt!(u8, |s: u8| (f32::from(s) - 128.0) / 128.0),
        other => Err(CaptureError::Unsupported(format!(
            "unsupported cpal sample format: {other:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Unit Tests (run cleanly in headless Linux CI as well as desktop Linux)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn y4m_header_parser_extracts_dimensions() {
        let hdr = parse_y4m_header("YUV4MPEG2 W1920 H1080 F60:1 Ip A1:1 C420mpeg2\n")
            .expect("valid Y4M header");
        assert_eq!(
            hdr,
            Y4mHeader {
                width: 1920,
                height: 1080
            }
        );
        assert!(parse_y4m_header("NOT_Y4M W100 H100").is_none());
        assert!(parse_y4m_header("YUV4MPEG2 W0 H1080").is_none());
    }

    #[test]
    fn ppm_p6_parser_converts_rgb_to_opaque_bgra8() {
        let mut data = b"P6\n# comment\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[10, 20, 30, 200, 150, 100]);
        let (w, h, bgra) = parse_ppm_p6_to_bgra8(&data).expect("valid P6 PPM");
        assert_eq!((w, h), (2, 1));
        assert_eq!(bgra, vec![30, 20, 10, 255, 100, 150, 200, 255]);
    }

    #[test]
    fn yuyv_to_bgra8_converts_black_and_white_cleanly() {
        // Two pixels: Y0=16 (black), Y1=235 (white), neutral chroma U=128, V=128.
        let yuyv = [16u8, 128, 235, 128];
        let mut bgra = Vec::new();
        yuyv_to_bgra8(&yuyv, 2, 1, &mut bgra);
        assert_eq!(bgra.len(), 8);
        assert_eq!(&bgra[0..4], &[0, 0, 0, 255]);
        assert_eq!(&bgra[4..8], &[255, 255, 255, 255]);
    }

    #[test]
    fn argb_cursor_blends_opaque_and_translucent_pixels() {
        // 2x1 solid dark gray frame (B=100, G=100, R=100, A=255).
        let mut bgra = vec![100, 100, 100, 255, 100, 100, 100, 255];
        // Pixel 0: opaque red (0xFFFF0000); Pixel 1: transparent (0x00000000).
        let cursor = [0xFFFF_0000u32, 0x0000_0000u32];
        blend_argb_cursor_onto_bgra(&mut bgra, 2, 1, 0, 0, 2, 1, &cursor);
        assert_eq!(&bgra[0..4], &[0, 0, 255, 255]);
        assert_eq!(&bgra[4..8], &[100, 100, 100, 255]);
    }

    #[test]
    fn parse_wlr_randr_outputs_extracts_active_displays() {
        let sample = "\
DP-1 \"Dell 27\"
  Enabled: yes
  Modes:
    2560x1440 px, 144.000000 Hz (preferred, current)
  Position: 0,0
HDMI-A-1 \"Secondary\"
  Enabled: yes
  Modes:
    1920x1080 px, 60.000000 Hz (current)
  Position: 2560,180
DP-2 \"Disabled\"
  Enabled: no
  Modes:
    1920x1080 px, 60.000000 Hz (current)
  Position: 0,0
";
        let outputs = parse_wlr_randr_outputs(sample);
        assert_eq!(
            outputs,
            vec![
                WaylandOutputInfo {
                    name: "DP-1".into(),
                    width: 2560,
                    height: 1440,
                    x: 0,
                    y: 0,
                },
                WaylandOutputInfo {
                    name: "HDMI-A-1".into(),
                    width: 1920,
                    height: 1080,
                    x: 2560,
                    y: 180,
                },
            ]
        );
    }

    #[test]
    fn parse_pactl_sources_and_sink_inputs() {
        let sources_txt = "\
42\talsa_output.pci-0000.analog-stereo.monitor\tPipeWire\tfloat32le 2ch 48000Hz\tRUNNING
43\talsa_input.usb-mic.mono-fallback\tPipeWire\ts16le 1ch 44100Hz\tIDLE
";
        let sources = parse_pactl_short_sources(sources_txt);
        assert_eq!(sources.len(), 2);
        assert!(sources[0].is_monitor);
        assert_eq!(sources[0].channels, 2);
        assert_eq!(sources[0].sample_rate, 48_000);
        assert!(!sources[1].is_monitor);
        assert_eq!(sources[1].channels, 1);
        assert_eq!(sources[1].sample_rate, 44_100);

        let si_txt = "\
Sink Input #71
\tProperties:
\t\tapplication.name = \"Firefox\"
\t\tapplication.process.id = \"12345\"
\t\tapplication.process.binary = \"firefox\"
\t\tmedia.name = \"Music Stream\"
";
        let inputs = parse_pactl_sink_inputs(si_txt);
        assert_eq!(
            inputs,
            vec![PactlSinkInput {
                index: 71,
                pid: 12345,
                app_name: "Firefox".into(),
                binary: "firefox".into(),
                media_name: "Music Stream".into(),
            }]
        );
    }

    #[test]
    fn resolve_x11_display_matches_by_name_index_and_primary() {
        let displays = vec![
            X11DisplayInfo {
                id: "x11:display:DP-1".into(),
                name: "DP-1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                is_primary: true,
            },
            X11DisplayInfo {
                id: "x11:display:HDMI-1".into(),
                name: "HDMI-1".into(),
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: false,
            },
        ];
        assert_eq!(resolve_x11_display(&displays, "x11:display:HDMI-1").unwrap().name, "HDMI-1");
        assert_eq!(resolve_x11_display(&displays, "HDMI-1").unwrap().name, "HDMI-1");
        assert_eq!(resolve_x11_display(&displays, "display:1").unwrap().name, "HDMI-1");
        assert_eq!(resolve_x11_display(&displays, "display:0").unwrap().name, "DP-1");
        assert_eq!(resolve_x11_display(&displays, "").unwrap().name, "DP-1");
    }

    #[test]
    fn linux_backend_enumerates_safely_in_headless_or_desktop_env() {
        let backend = LinuxCaptureBackend::new();
        assert_eq!(backend.name(), "linux");
        let _ = backend.enumerator().list_targets(CaptureKind::Display).unwrap();
        let _ = backend.enumerator().list_targets(CaptureKind::Window).unwrap();
        let _ = backend.enumerator().list_targets(CaptureKind::Camera).unwrap();
        let _ = backend.enumerator().list_targets(CaptureKind::AudioInput).unwrap();
        let _ = backend.enumerator().list_targets(CaptureKind::AudioOutput).unwrap();
        let _ = backend.enumerator().list_targets(CaptureKind::ProcessAudio).unwrap();
    }
}
