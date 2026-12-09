//! Native macOS display, window, camera, and audio capture backend for ROBS.
//!
//! Uses modern Apple system frameworks via pure-Rust `objc2` bindings (compatible with macOS
//! 12.3 through macOS 15 Sequoia and newer, with no deprecated `CGWindowListCreateImage` calls
//! and no C/bindgen build dependencies):
//!
//! - **Display Capture**: CoreGraphics active display discovery (`CGGetActiveDisplayList`) +
//!   hardware-accelerated ScreenCaptureKit (`SCStream`) delivering `BGRA8` frames with live
//!   cursor toggle and Retina backing resolution.
//! - **Window Capture**: ScreenCaptureKit (`SCShareableContent` + `SCContentFilter` desktop-
//!   independent window capture) with OBS-compatible `title:class:exe` priority matching.
//! - **Camera Capture**: AVFoundation (`AVCaptureSession` + `AVCaptureDevice` +
//!   `AVCaptureVideoDataOutput`) streaming live `BGRA8` webcam/continuity-camera frames.
//! - **System & Per-Application Audio Capture**: ScreenCaptureKit native audio loopback
//!   (`capturesAudio = true`, zero virtual audio driver required) for both full desktop audio
//!   and per-application audio capture.
//! - **Microphone / CoreAudio Input**: `cpal` CoreAudio host for microphone and line-in devices.

use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Condvar, Mutex as StdMutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use block2::RcBlock;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureOutput, AVCaptureSession,
    AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGError,
    CGGetActiveDisplayList, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMBlockBuffer, CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCRunningApplication, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamOutput, SCStreamOutputType, SCWindow,
};
use parking_lot::Mutex;
use robs_core::types::{ColorRange, ColorSpace, SpeakerLayout};
use tracing::{debug, info, warn};

use crate::error::{CaptureError, CaptureResult};
use crate::traits::{
    AudioCaptureConfig, AudioCaptureSession, AudioCaptureTarget, CameraCaptureConfig,
    CaptureBackend, CaptureEnumerator, CaptureKind, CapturePixelFormat, CaptureStatus,
    CaptureTarget, CaptureTargetId, CapturedAudioChunk, CapturedVideoFrame, DisplayCaptureConfig,
    TargetMetadata, VideoCaptureSession, WindowCaptureConfig, WindowMatchPriority,
};
use crate::window_match::{WindowCandidate, decode_window_id, encode_window_id, find_best_window};

/// Prefix for macOS `CGDirectDisplayID` targets.
const MACOS_DISPLAY_PREFIX: &str = "macos:display:";
/// Prefix for explicit macOS `CGWindowID` targets.
const MACOS_WINDOW_PREFIX: &str = "macos:window:";
/// Prefix for AVFoundation camera unique IDs.
const MACOS_CAMERA_PREFIX: &str = "macos:camera:";
/// Target ID for ScreenCaptureKit full system desktop audio loopback.
const MACOS_SCKIT_DESKTOP_AUDIO_ID: &str = "macos:sckit:desktop_audio";
/// Prefix for CoreAudio (`cpal`) input endpoints.
const AUDIO_INPUT_PREFIX: &str = "audio_input:";
/// Prefix for CoreAudio (`cpal`) output endpoints.
const AUDIO_OUTPUT_PREFIX: &str = "audio_output:";

/// FourCC for `kCVPixelFormatType_32BGRA` (`'BGRA'`).
const PIXEL_FORMAT_32BGRA: u32 = u32::from_be_bytes(*b"BGRA");
/// Default ScreenCaptureKit audio sample rate in Hertz.
const SCKIT_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Default ScreenCaptureKit audio channel count (stereo).
const SCKIT_AUDIO_CHANNELS: usize = 2;
/// Maximum queued audio chunks retained per session before dropping oldest.
const MAX_QUEUED_AUDIO_CHUNKS: usize = 64;
/// Maximum time to wait for async ScreenCaptureKit completion handlers.
const SCKIT_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Public Backend & Enumerator
// ---------------------------------------------------------------------------

/// Native macOS [`CaptureBackend`] powered by ScreenCaptureKit (display, window, system audio,
/// and per-app audio), AVFoundation (cameras), CoreGraphics (display enumeration & permissions),
/// and CoreAudio via `cpal` (microphones).
pub struct MacOsCaptureBackend {
    enumerator: MacOsCaptureEnumerator,
}

impl MacOsCaptureBackend {
    /// Creates a new native macOS capture backend.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enumerator: MacOsCaptureEnumerator,
        }
    }
}

impl Default for MacOsCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for MacOsCaptureBackend {
    fn name(&self) -> &'static str {
        "macos"
    }

    fn enumerator(&self) -> &dyn CaptureEnumerator {
        &self.enumerator
    }

    fn open_display(&self, cfg: DisplayCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        Ok(Box::new(ScKitVideoSession::open_display(cfg)?))
    }

    fn open_window(&self, cfg: WindowCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        Ok(Box::new(ScKitVideoSession::open_window(cfg)?))
    }

    fn open_camera(&self, cfg: CameraCaptureConfig) -> CaptureResult<Box<dyn VideoCaptureSession>> {
        Ok(Box::new(AvFoundationCameraSession::open(cfg)?))
    }

    fn open_audio(&self, cfg: AudioCaptureConfig) -> CaptureResult<Box<dyn AudioCaptureSession>> {
        open_macos_audio_session(cfg)
    }
}

/// Target enumerator for [`MacOsCaptureBackend`].
#[derive(Debug, Default)]
pub struct MacOsCaptureEnumerator;

impl CaptureEnumerator for MacOsCaptureEnumerator {
    fn list_targets(&self, kind: CaptureKind) -> CaptureResult<Vec<CaptureTarget>> {
        match kind {
            CaptureKind::Display => Ok(enumerate_macos_displays()),
            CaptureKind::Window => Ok(enumerate_macos_windows()),
            CaptureKind::Camera => Ok(enumerate_macos_cameras()),
            CaptureKind::AudioInput => Ok(enumerate_macos_audio_inputs()),
            CaptureKind::AudioOutput => Ok(enumerate_macos_audio_outputs()),
            CaptureKind::ProcessAudio => Ok(enumerate_macos_process_audio_targets()),
        }
    }
}

// ---------------------------------------------------------------------------
// Process Name Helper (libproc)
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn proc_pidpath(pid: libc::c_int, buffer: *mut c_void, buffersize: u32) -> libc::c_int;
}

/// Returns the executable basename for a macOS PID via `libproc::proc_pidpath`.
fn read_macos_proc_executable(pid: i32) -> String {
    if pid <= 0 {
        return String::new();
    }
    let mut buf = [0u8; 4096];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let len = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
    if len <= 0 {
        return String::new();
    }
    let slice = &buf[..(len as usize).min(buf.len())];
    let path_str = CStr::from_bytes_until_nul(slice)
        .ok()
        .and_then(|c| c.to_str().ok())
        .or_else(|| std::str::from_utf8(slice).ok())
        .unwrap_or("");
    std::path::Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned()
}

// ---------------------------------------------------------------------------
// ScreenCaptureKit Shareable Content & Permission Helpers
// ---------------------------------------------------------------------------

/// Checks macOS Screen Recording permission and prompts once if missing.
fn ensure_screen_recording_permission() -> CaptureResult<()> {
    if CGPreflightScreenCaptureAccess() {
        return Ok(());
    }
    let granted = CGRequestScreenCaptureAccess();
    if granted {
        return Ok(());
    }
    Err(CaptureError::PermissionDenied(
        "macOS Screen Recording permission is required (System Settings -> Privacy & Security -> Screen & System Audio Recording)"
            .into(),
    ))
}

/// Fetches `SCShareableContent` synchronously from ScreenCaptureKit's async completion handler.
fn fetch_shareable_content(
    exclude_desktop_windows: bool,
    on_screen_only: bool,
) -> CaptureResult<Retained<SCShareableContent>> {
    let (tx, rx) = mpsc::sync_channel::<Result<Retained<SCShareableContent>, String>>(1);
    let tx = Arc::new(StdMutex::new(Some(tx)));

    let handler = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        let sender = tx.lock().ok().and_then(|mut g| g.take());
        let Some(sender) = sender else {
            return;
        };
        if !err.is_null() {
            // SAFETY: Non-null `NSError` passed by ScreenCaptureKit.
            let msg = unsafe { (&*err).localizedDescription().to_string() };
            let _ = sender.send(Err(msg));
            return;
        }
        if content.is_null() {
            let _ = sender.send(Err("SCShareableContent returned null".into()));
            return;
        }
        // SAFETY: Retain the ObjC object passed into the completion handler before sending.
        let retained = unsafe { Retained::retain(content) };
        match retained {
            Some(obj) => {
                let _ = sender.send(Ok(obj));
            }
            None => {
                let _ = sender.send(Err("failed to retain SCShareableContent".into()));
            }
        }
    });

    // SAFETY: Valid ScreenCaptureKit class method with retained completion block.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            exclude_desktop_windows,
            on_screen_only,
            &handler,
        );
    }

    match rx.recv_timeout(SCKIT_TIMEOUT) {
        Ok(Ok(content)) => Ok(content),
        Ok(Err(msg)) => {
            if !CGPreflightScreenCaptureAccess() {
                Err(CaptureError::PermissionDenied(msg))
            } else {
                Err(CaptureError::Platform(format!(
                    "SCShareableContent failed: {msg}"
                )))
            }
        }
        Err(_) => Err(CaptureError::Platform(
            "timed out waiting for macOS ScreenCaptureKit shareable content".into(),
        )),
    }
}

/// Helper for awaiting an async `SCStream` completion handler taking `*mut NSError`.
fn await_sc_completion<F>(action_name: &str, invoke: F) -> CaptureResult<()>
where
    F: FnOnce(&RcBlock<dyn Fn(*mut NSError)>),
{
    let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let tx = Arc::new(StdMutex::new(Some(tx)));
    let block = RcBlock::new(move |err: *mut NSError| {
        let sender = tx.lock().ok().and_then(|mut g| g.take());
        let Some(sender) = sender else {
            return;
        };
        if err.is_null() {
            let _ = sender.send(Ok(()));
        } else {
            // SAFETY: Non-null `NSError` pointer from ScreenCaptureKit callback.
            let msg = unsafe { (&*err).localizedDescription().to_string() };
            let _ = sender.send(Err(msg));
        }
    });
    invoke(&block);
    match rx.recv_timeout(SCKIT_TIMEOUT) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(msg)) => Err(CaptureError::Platform(format!("{action_name} failed: {msg}"))),
        Err(_) => Err(CaptureError::Platform(format!(
            "{action_name} timed out after {}s",
            SCKIT_TIMEOUT.as_secs()
        ))),
    }
}

// ---------------------------------------------------------------------------
// Target Enumeration (CoreGraphics + ScreenCaptureKit + AVFoundation + cpal)
// ---------------------------------------------------------------------------

/// CoreGraphics active display descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MacDisplayInfo {
    display_id: u32,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    is_primary: bool,
}

fn query_cg_displays() -> Vec<MacDisplayInfo> {
    let mut ids = [0 as CGDirectDisplayID; 32];
    let mut count: u32 = 0;
    // SAFETY: `ids` has capacity for 32 `CGDirectDisplayID` entries.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success || count == 0 {
        return Vec::new();
    }
    let main_id = CGMainDisplayID();
    let mut out = Vec::with_capacity(count as usize);
    for &did in &ids[..(count as usize).min(ids.len())] {
        let bounds = CGDisplayBounds(did);
        let px_w = CGDisplayPixelsWide(did) as u32;
        let px_h = CGDisplayPixelsHigh(did) as u32;
        let width = if px_w > 0 {
            px_w
        } else {
            bounds.size.width.max(0.0) as u32
        };
        let height = if px_h > 0 {
            px_h
        } else {
            bounds.size.height.max(0.0) as u32
        };
        if width == 0 || height == 0 {
            continue;
        }
        out.push(MacDisplayInfo {
            display_id: did,
            width,
            height,
            x: bounds.origin.x.round() as i32,
            y: bounds.origin.y.round() as i32,
            is_primary: did == main_id,
        });
    }
    out.sort_by_key(|d| !d.is_primary);
    out
}

fn enumerate_macos_displays() -> Vec<CaptureTarget> {
    query_cg_displays()
        .into_iter()
        .enumerate()
        .map(|(idx, d)| {
            let primary_tag = if d.is_primary { " (Primary)" } else { "" };
            CaptureTarget {
                id: CaptureTargetId::new(format!("{MACOS_DISPLAY_PREFIX}{}", d.display_id)),
                display_name: format!(
                    "Display {} ({}x{} @ {},{}){}",
                    idx + 1,
                    d.width,
                    d.height,
                    d.x,
                    d.y,
                    primary_tag
                ),
                kind: CaptureKind::Display,
                metadata: TargetMetadata::Display {
                    width: d.width,
                    height: d.height,
                    x: d.x,
                    y: d.y,
                    is_primary: d.is_primary,
                    hdr_capable: false,
                },
            }
        })
        .collect()
}

/// Snapshot metadata extracted from an `SCWindow`.
#[derive(Clone, Debug)]
struct MacWindowInfo {
    window_id: u32,
    title: String,
    app_name: String,
    executable: String,
    pid: u32,
    is_minimized: bool,
    width: u32,
    height: u32,
}

impl MacWindowInfo {
    fn to_candidate(&self) -> WindowCandidate {
        WindowCandidate {
            title: self.title.clone(),
            class_name: self.app_name.clone(),
            executable: self.executable.clone(),
            pid: self.pid,
        }
    }
}

fn extract_sc_window_info(win: &SCWindow) -> Option<MacWindowInfo> {
    // SAFETY: Reading standard ScreenCaptureKit window metadata properties.
    unsafe {
        // Layer 0 is normal application windows; skip Dock, menu bar, and system overlays.
        if win.windowLayer() != 0 {
            return None;
        }
        let frame = win.frame();
        let width = frame.size.width.max(0.0) as u32;
        let height = frame.size.height.max(0.0) as u32;
        if width < 2 || height < 2 {
            return None;
        }
        let title = win
            .title()
            .map(|t| t.to_string())
            .unwrap_or_default();
        let (app_name, bundle_id, pid) = match win.owningApplication() {
            Some(app) => (
                app.applicationName().to_string(),
                app.bundleIdentifier().to_string(),
                app.processID().max(0) as u32,
            ),
            None => (String::new(), String::new(), 0),
        };
        if title.is_empty() && app_name.is_empty() {
            return None;
        }
        let mut executable = read_macos_proc_executable(pid as i32);
        if executable.is_empty() {
            executable = if !bundle_id.is_empty() {
                bundle_id
            } else {
                app_name.clone()
            };
        }
        Some(MacWindowInfo {
            window_id: win.windowID(),
            title,
            app_name,
            executable,
            pid,
            is_minimized: !win.isOnScreen(),
            width,
            height,
        })
    }
}

fn enumerate_macos_windows() -> Vec<CaptureTarget> {
    // Never trigger a modal OS permission prompt merely from listing windows.
    if !CGPreflightScreenCaptureAccess() {
        return Vec::new();
    }
    let Ok(content) = fetch_shareable_content(true, false) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    // SAFETY: Iterating over `SCShareableContent::windows()`.
    let windows = unsafe { content.windows() };
    for win in windows.iter() {
        let Some(info) = extract_sc_window_info(&win) else {
            continue;
        };
        let encoded = encode_window_id(&info.title, &info.app_name, &info.executable);
        let display_name = if !info.app_name.is_empty() && !info.title.is_empty() {
            format!("[{}] {}", info.app_name, info.title)
        } else if !info.title.is_empty() {
            info.title.clone()
        } else {
            info.app_name.clone()
        };
        targets.push(CaptureTarget {
            id: CaptureTargetId::new(encoded),
            display_name,
            kind: CaptureKind::Window,
            metadata: TargetMetadata::Window {
                title: info.title,
                class_name: info.app_name,
                executable: info.executable,
                pid: info.pid,
                is_minimized: info.is_minimized,
            },
        });
    }
    targets
}

fn enumerate_macos_cameras() -> Vec<CaptureTarget> {
    let mut targets = Vec::new();
    // SAFETY: Querying AVFoundation video capture devices.
    unsafe {
        let Some(media_type) = AVMediaTypeVideo else {
            return targets;
        };
        #[allow(deprecated)]
        let devices = AVCaptureDevice::devicesWithMediaType(media_type);
        for dev in devices.iter() {
            let unique_id = dev.uniqueID().to_string();
            let name = dev.localizedName().to_string();
            if unique_id.is_empty() {
                continue;
            }
            targets.push(CaptureTarget {
                id: CaptureTargetId::new(format!("{MACOS_CAMERA_PREFIX}{unique_id}")),
                display_name: if name.is_empty() { unique_id } else { name },
                kind: CaptureKind::Camera,
                metadata: TargetMetadata::Camera {
                    widths_heights: vec![(1920, 1080), (1280, 720), (640, 480)],
                    has_audio: false,
                },
            });
        }
    }
    targets
}

fn enumerate_macos_audio_inputs() -> Vec<CaptureTarget> {
    let host = cpal::default_host();
    let default_name = host
        .default_input_device()
        .and_then(|d| d.name().ok())
        .unwrap_or_default();
    let mut targets = Vec::new();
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
    targets
}

fn enumerate_macos_audio_outputs() -> Vec<CaptureTarget> {
    let mut targets = vec![CaptureTarget {
        id: CaptureTargetId::new(MACOS_SCKIT_DESKTOP_AUDIO_ID),
        display_name: "macOS System Audio (ScreenCaptureKit)".to_owned(),
        kind: CaptureKind::AudioOutput,
        metadata: TargetMetadata::AudioDevice {
            is_default: true,
            sample_rate: SCKIT_AUDIO_SAMPLE_RATE,
            channels: SCKIT_AUDIO_CHANNELS as u16,
            is_loopback: true,
        },
    }];

    let host = cpal::default_host();
    if let Ok(devs) = host.output_devices() {
        for dev in devs {
            let Ok(name) = dev.name() else {
                continue;
            };
            let (sample_rate, channels) = dev
                .default_output_config()
                .map(|c| (c.sample_rate().0, c.channels()))
                .unwrap_or((48_000, 2));
            targets.push(CaptureTarget {
                id: CaptureTargetId::new(format!("{AUDIO_OUTPUT_PREFIX}{name}")),
                display_name: name,
                kind: CaptureKind::AudioOutput,
                metadata: TargetMetadata::AudioDevice {
                    is_default: false,
                    sample_rate,
                    channels,
                    is_loopback: true,
                },
            });
        }
    }
    targets
}

fn enumerate_macos_process_audio_targets() -> Vec<CaptureTarget> {
    if !CGPreflightScreenCaptureAccess() {
        return Vec::new();
    }
    let Ok(content) = fetch_shareable_content(true, false) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let mut seen_pids = Vec::new();
    // SAFETY: Reading ScreenCaptureKit running applications list.
    let apps = unsafe { content.applications() };
    for app in apps.iter() {
        let (app_name, bundle_id, pid) = unsafe {
            (
                app.applicationName().to_string(),
                app.bundleIdentifier().to_string(),
                app.processID().max(0) as u32,
            )
        };
        if pid == 0 || seen_pids.contains(&pid) || app_name.is_empty() {
            continue;
        }
        seen_pids.push(pid);
        let mut exe = read_macos_proc_executable(pid as i32);
        if exe.is_empty() {
            exe = bundle_id;
        }
        let encoded = encode_window_id(&app_name, &app_name, &exe);
        targets.push(CaptureTarget {
            id: CaptureTargetId::new(encoded),
            display_name: app_name.clone(),
            kind: CaptureKind::ProcessAudio,
            metadata: TargetMetadata::Window {
                title: app_name.clone(),
                class_name: app_name,
                executable: exe,
                pid,
                is_minimized: false,
            },
        });
    }
    targets
}

// ---------------------------------------------------------------------------
// Shared Event-Driven Video Frame Slot & BGRA Extraction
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
        if let Ok(mut g) = self.frame.lock() {
            *g = Some(frame);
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
}

/// Copies a pitched `BGRA8` pixel buffer into a tightly packed opaque `BGRA8` vector.
fn copy_pitched_bgra_opaque(
    src: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
) -> Vec<u8> {
    let row_bytes = width.saturating_mul(4);
    if width == 0 || height == 0 || bytes_per_row < row_bytes {
        return Vec::new();
    }
    let mut out = vec![0u8; row_bytes.saturating_mul(height)];
    for row in 0..height {
        let src_start = row.saturating_mul(bytes_per_row);
        let src_end = src_start.saturating_add(row_bytes);
        let Some(src_row) = src.get(src_start..src_end) else {
            break;
        };
        let dst_start = row * row_bytes;
        let dst_row = &mut out[dst_start..dst_start + row_bytes];
        dst_row.copy_from_slice(src_row);
        for px in dst_row.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    out
}

/// Locks a `CMSampleBuffer`'s `CVPixelBuffer`, extracts a tight opaque `BGRA8` frame, and unlocks.
fn extract_bgra_frame_from_sample_buffer(
    sample_buffer: &CMSampleBuffer,
    start_instant: Instant,
) -> Option<CapturedVideoFrame> {
    // SAFETY: Accessing CoreMedia image buffer and locking `CVPixelBuffer` read-only.
    unsafe {
        let image_buf = sample_buffer.image_buffer()?;
        let lock_res = CVPixelBufferLockBaseAddress(&image_buf, CVPixelBufferLockFlags::ReadOnly);
        if lock_res != 0 {
            return None;
        }
        let width = CVPixelBufferGetWidth(&image_buf);
        let height = CVPixelBufferGetHeight(&image_buf);
        let bpr = CVPixelBufferGetBytesPerRow(&image_buf);
        let base = CVPixelBufferGetBaseAddress(&image_buf);

        let frame = if !base.is_null() && width > 0 && height > 0 && bpr >= width * 4 {
            let total = bpr.saturating_mul(height);
            let src = std::slice::from_raw_parts(base.cast::<u8>(), total);
            let data = copy_pitched_bgra_opaque(src, width, height, bpr);
            if data.len() == width * height * 4 {
                Some(CapturedVideoFrame {
                    timestamp_ns: start_instant.elapsed().as_nanos() as u64,
                    width: width as u32,
                    height: height as u32,
                    format: CapturePixelFormat::Bgra8,
                    color_space: ColorSpace::Srgb,
                    color_range: ColorRange::Full,
                    data,
                    cursor: None,
                })
            } else {
                None
            }
        } else {
            None
        };

        let _ = CVPixelBufferUnlockBaseAddress(&image_buf, CVPixelBufferLockFlags::ReadOnly);
        frame
    }
}

// ---------------------------------------------------------------------------
// ScreenCaptureKit Video Capture Delegate & Session (Display + Window)
// ---------------------------------------------------------------------------

struct ScVideoDelegateIvars {
    slot: Arc<LatestVideoSlot>,
    start_instant: Instant,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RobsScVideoOutput"]
    #[ivars = ScVideoDelegateIvars]
    struct RobsScVideoOutput;

    unsafe impl NSObjectProtocol for RobsScVideoOutput {}

    unsafe impl SCStreamOutput for RobsScVideoOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            if output_type != SCStreamOutputType::Screen {
                return;
            }
            let ivars = self.ivars();
            if let Some(frame) =
                extract_bgra_frame_from_sample_buffer(sample_buffer, ivars.start_instant)
            {
                ivars.slot.publish(frame);
            }
        }
    }
);

impl RobsScVideoOutput {
    fn new(slot: Arc<LatestVideoSlot>, start_instant: Instant) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ScVideoDelegateIvars {
            slot,
            start_instant,
        });
        // SAFETY: Initializing a direct `NSObject` subclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// Hardware ScreenCaptureKit video capture session for macOS displays and windows.
struct ScKitVideoSession {
    slot: Arc<LatestVideoSlot>,
    stream: Retained<SCStream>,
    config: Retained<SCStreamConfiguration>,
    _output: Retained<RobsScVideoOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: `SCStream`, `SCStreamConfiguration`, delegate, and `DispatchQueue` are thread-safe
// Objective-C/GCD objects owned exclusively by this session.
unsafe impl Send for ScKitVideoSession {}

impl ScKitVideoSession {
    fn open_display(cfg: DisplayCaptureConfig) -> CaptureResult<Self> {
        ensure_screen_recording_permission()?;
        let content = fetch_shareable_content(false, false)?;
        let displays = unsafe { content.displays() };
        if displays.is_empty() {
            return Err(CaptureError::TargetNotFound(
                "no active macOS displays reported by ScreenCaptureKit".into(),
            ));
        }

        let display_ids: Vec<u32> = displays
            .iter()
            .map(|d| unsafe { d.displayID() })
            .collect();
        let main_id = CGMainDisplayID();
        let chosen_id = resolve_macos_display_id(&display_ids, main_id, cfg.target_id.as_str())
            .ok_or_else(|| {
                CaptureError::TargetNotFound(format!(
                    "no macOS display matching '{}'",
                    cfg.target_id
                ))
            })?;

        let selected = displays
            .iter()
            .find(|d| unsafe { d.displayID() } == chosen_id)
            .ok_or_else(|| CaptureError::TargetNotFound(cfg.target_id.0.clone()))?;

        // Prefer physical Retina pixel dimensions from CoreGraphics, falling back to SCDisplay points.
        let mut width = CGDisplayPixelsWide(chosen_id);
        let mut height = CGDisplayPixelsHigh(chosen_id);
        if width == 0 || height == 0 {
            width = unsafe { selected.width().max(1) as usize };
            height = unsafe { selected.height().max(1) as usize };
        }

        let empty_windows: Retained<NSArray<SCWindow>> = NSArray::new();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &selected,
                &empty_windows,
            )
        };

        info!(
            display_id = chosen_id,
            width,
            height,
            "opened native macOS ScreenCaptureKit display capture session"
        );
        Self::start_stream(filter, width, height, cfg.capture_cursor)
    }

    fn open_window(cfg: WindowCaptureConfig) -> CaptureResult<Self> {
        ensure_screen_recording_permission()?;
        let content = fetch_shareable_content(true, false)?;
        let sc_windows = unsafe { content.windows() };
        let mut infos = Vec::new();
        let mut retained_windows = Vec::new();

        for win in sc_windows.iter() {
            if let Some(info) = extract_sc_window_info(&win) {
                infos.push(info);
                retained_windows.push(win);
            }
        }

        let matched_idx = resolve_macos_window_index(&infos, cfg.target_id.as_str(), cfg.priority)
            .ok_or_else(|| {
                CaptureError::TargetNotFound(format!(
                    "no macOS window matching '{}'",
                    cfg.target_id
                ))
            })?;

        let target_info = &infos[matched_idx];
        let target_win = &retained_windows[matched_idx];
        let width = target_info.width.max(2) as usize;
        let height = target_info.height.max(2) as usize;

        let filter = unsafe {
            SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), target_win)
        };

        info!(
            window_id = target_info.window_id,
            title = %target_info.title,
            app = %target_info.app_name,
            width,
            height,
            "opened native macOS ScreenCaptureKit window capture session"
        );
        Self::start_stream(filter, width, height, cfg.capture_cursor)
    }

    fn start_stream(
        filter: Retained<SCContentFilter>,
        width: usize,
        height: usize,
        capture_cursor: bool,
    ) -> CaptureResult<Self> {
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(width);
            config.setHeight(height);
            config.setPixelFormat(PIXEL_FORMAT_32BGRA);
            config.setShowsCursor(capture_cursor);
            config.setQueueDepth(3);
            config.setCapturesAudio(false);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: 120,
                flags: CMTimeFlags(1), // kCMTimeFlags_Valid
                epoch: 0,
            });
        }

        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                None,
            )
        };

        let slot = Arc::new(LatestVideoSlot::new(CaptureStatus::WaitingForTarget));
        let output = RobsScVideoOutput::new(Arc::clone(&slot), Instant::now());
        let queue = DispatchQueue::new("org.robs.sckit.video", None);

        let output_proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    output_proto,
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|err| {
                    CaptureError::Platform(format!(
                        "SCStream addStreamOutput failed: {}",
                        err.localizedDescription()
                    ))
                })?;
        }

        await_sc_completion("SCStream startCapture", |block| unsafe {
            stream.startCaptureWithCompletionHandler(Some(block));
        })?;

        Ok(Self {
            slot,
            stream,
            config,
            _output: output,
            _queue: queue,
        })
    }
}

impl Drop for ScKitVideoSession {
    fn drop(&mut self) {
        let _ = await_sc_completion("SCStream stopCapture", |block| unsafe {
            self.stream.stopCaptureWithCompletionHandler(Some(block));
        });
    }
}

impl VideoCaptureSession for ScKitVideoSession {
    fn status(&self) -> CaptureStatus {
        self.slot.status.lock().clone()
    }

    fn set_cursor_visible(&mut self, visible: bool) -> CaptureResult<()> {
        unsafe {
            self.config.setShowsCursor(visible);
        }
        await_sc_completion("SCStream updateConfiguration", |block| unsafe {
            self.stream
                .updateConfiguration_completionHandler(&self.config, Some(block));
        })
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        Ok(self.slot.take())
    }

    fn wait_for_frame(&self, timeout: Duration) -> bool {
        self.slot.wait(timeout)
    }
}

// ---------------------------------------------------------------------------
// AVFoundation Native Camera Capture Session
// ---------------------------------------------------------------------------

struct AvCameraDelegateIvars {
    slot: Arc<LatestVideoSlot>,
    start_instant: Instant,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RobsAvCameraOutput"]
    #[ivars = AvCameraDelegateIvars]
    struct RobsAvCameraOutput;

    unsafe impl NSObjectProtocol for RobsAvCameraOutput {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for RobsAvCameraOutput {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn capture_output_did_output(
            &self,
            _output: &AVCaptureOutput,
            sample_buffer: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            let ivars = self.ivars();
            if let Some(frame) =
                extract_bgra_frame_from_sample_buffer(sample_buffer, ivars.start_instant)
            {
                ivars.slot.publish(frame);
            }
        }
    }
);

impl RobsAvCameraOutput {
    fn new(slot: Arc<LatestVideoSlot>, start_instant: Instant) -> Retained<Self> {
        let this = Self::alloc().set_ivars(AvCameraDelegateIvars {
            slot,
            start_instant,
        });
        // SAFETY: Initializing a direct `NSObject` subclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// Live macOS AVFoundation webcam / Continuity Camera capture session.
struct AvFoundationCameraSession {
    slot: Arc<LatestVideoSlot>,
    session: Retained<AVCaptureSession>,
    _output: Retained<AVCaptureVideoDataOutput>,
    _delegate: Retained<RobsAvCameraOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: `AVCaptureSession`, delegate, and serial `DispatchQueue` are owned exclusively by this session.
unsafe impl Send for AvFoundationCameraSession {}

impl AvFoundationCameraSession {
    fn open(cfg: CameraCaptureConfig) -> CaptureResult<Self> {
        let raw_id = cfg.target_id.as_str().trim();
        let unique_id = raw_id.strip_prefix(MACOS_CAMERA_PREFIX).unwrap_or(raw_id);

        let device = unsafe {
            let explicit = if !unique_id.is_empty()
                && !unique_id.eq_ignore_ascii_case("default")
                && !unique_id.starts_with("camera:")
            {
                let ns_id = NSString::from_str(unique_id);
                AVCaptureDevice::deviceWithUniqueID(&ns_id)
            } else {
                None
            };
            explicit.or_else(|| {
                let media_type = AVMediaTypeVideo?;
                #[allow(deprecated)]
                let devs = AVCaptureDevice::devicesWithMediaType(media_type);
                devs.firstObject()
            })
        }
        .ok_or_else(|| {
            CaptureError::TargetNotFound(format!("no macOS camera matching '{}'", cfg.target_id))
        })?;

        let input = unsafe {
            AVCaptureDeviceInput::deviceInputWithDevice_error(&device).map_err(|err| {
                CaptureError::PermissionDenied(format!(
                    "failed to open AVFoundation camera: {}",
                    err.localizedDescription()
                ))
            })?
        };

        let session = unsafe { AVCaptureSession::new() };
        let output = unsafe { AVCaptureVideoDataOutput::new() };

        // Request 32BGRA output pixel format from AVFoundation.
        let key_str = unsafe {
            let cf_key: *const objc2_core_foundation::CFString = kCVPixelBufferPixelFormatTypeKey;
            let ns_key: &NSString = &*(cf_key.cast::<NSString>());
            ns_key
        };
        let fmt_num = NSNumber::new_u32(PIXEL_FORMAT_32BGRA);
        let fmt_obj: &AnyObject = &fmt_num;
        let video_settings: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[key_str], &[fmt_obj]);

        unsafe {
            output.setVideoSettings(Some(&video_settings));
            output.setAlwaysDiscardsLateVideoFrames(true);
        }

        let slot = Arc::new(LatestVideoSlot::new(CaptureStatus::WaitingForTarget));
        let delegate = RobsAvCameraOutput::new(Arc::clone(&slot), Instant::now());
        let queue = DispatchQueue::new("org.robs.avfoundation.camera", None);
        let delegate_proto: &ProtocolObject<dyn AVCaptureVideoDataOutputSampleBufferDelegate> =
            ProtocolObject::from_ref(&*delegate);

        unsafe {
            output.setSampleBufferDelegate_queue(Some(delegate_proto), Some(&queue));
            session.beginConfiguration();
            if session.canAddInput(&input) {
                session.addInput(&input);
            }
            if session.canAddOutput(&output) {
                session.addOutput(&output);
            }
            session.commitConfiguration();
            session.startRunning();
        }

        info!(
            device = %unsafe { device.localizedName().to_string() },
            "opened native macOS AVFoundation camera capture session"
        );

        Ok(Self {
            slot,
            session,
            _output: output,
            _delegate: delegate,
            _queue: queue,
        })
    }
}

impl Drop for AvFoundationCameraSession {
    fn drop(&mut self) {
        unsafe {
            self.session.stopRunning();
        }
    }
}

impl VideoCaptureSession for AvFoundationCameraSession {
    fn status(&self) -> CaptureStatus {
        self.slot.status.lock().clone()
    }

    fn set_cursor_visible(&mut self, _visible: bool) -> CaptureResult<()> {
        Ok(())
    }

    fn try_next_frame(&mut self) -> CaptureResult<Option<CapturedVideoFrame>> {
        Ok(self.slot.take())
    }

    fn wait_for_frame(&self, timeout: Duration) -> bool {
        self.slot.wait(timeout)
    }
}

// ---------------------------------------------------------------------------
// Audio Capture (ScreenCaptureKit System/App Audio + CoreAudio cpal Input)
// ---------------------------------------------------------------------------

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

/// Converts a slice of `AudioBuffer` descriptors (`f32` non-interleaved planar OR interleaved)
/// into planar stereo/multi-channel `f32` sample buffers.
fn extract_planar_f32_from_audio_buffers(
    buffers: &[AudioBuffer],
    expected_frames: usize,
) -> Option<(Vec<Vec<f32>>, usize, SpeakerLayout, bool)> {
    if buffers.is_empty() || expected_frames == 0 {
        return None;
    }

    if buffers.len() >= 2 {
        // Non-interleaved planar Float32 (standard ScreenCaptureKit audio layout).
        let layout = channels_to_speaker_layout(buffers.len());
        let out_ch = layout.channels();
        let mut planes = Vec::with_capacity(out_ch);
        let mut peak = 0.0_f32;
        let mut min_frames = expected_frames;

        for ch in 0..out_ch {
            let buf = &buffers[ch.min(buffers.len() - 1)];
            if buf.mData.is_null() {
                return None;
            }
            let avail_samples = (buf.mDataByteSize as usize) / std::mem::size_of::<f32>();
            let count = avail_samples.min(expected_frames);
            min_frames = min_frames.min(count);
            // SAFETY: CoreMedia guarantees `mData` is readable for `mDataByteSize` bytes.
            let slice = unsafe { std::slice::from_raw_parts(buf.mData.cast::<f32>(), count) };
            for &s in slice {
                peak = peak.max(s.abs());
            }
            planes.push(slice.to_vec());
        }
        if min_frames == 0 {
            return None;
        }
        for p in &mut planes {
            p.truncate(min_frames);
        }
        return Some((planes, min_frames, layout, peak <= 1e-6));
    }

    // Single interleaved buffer.
    let buf = &buffers[0];
    if buf.mData.is_null() {
        return None;
    }
    let ch = (buf.mNumberChannels as usize).max(1);
    let total_samples = (buf.mDataByteSize as usize) / std::mem::size_of::<f32>();
    // SAFETY: CoreMedia guarantees `mData` is readable for `mDataByteSize` bytes.
    let slice = unsafe { std::slice::from_raw_parts(buf.mData.cast::<f32>(), total_samples) };
    let layout = channels_to_speaker_layout(ch);
    let (planes, frames, silent) = deinterleave_to_planar(slice, ch, layout, |s| s);
    (frames > 0).then_some((planes, frames, layout, silent))
}

struct ScAudioDelegateIvars {
    shared: Arc<SharedAudioQueue>,
    use_device_timing: bool,
    start_instant: Instant,
    total_frames: Mutex<u64>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RobsScAudioOutput"]
    #[ivars = ScAudioDelegateIvars]
    struct RobsScAudioOutput;

    unsafe impl NSObjectProtocol for RobsScAudioOutput {}

    unsafe impl SCStreamOutput for RobsScAudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            if output_type != SCStreamOutputType::Audio {
                return;
            }
            let ivars = self.ivars();
            // SAFETY: Querying CoreMedia audio buffer list backed by a retained `CMBlockBuffer`.
            unsafe {
                let num_samples = sample_buffer.num_samples();
                if num_samples <= 0 {
                    return;
                }
                let mut needed_size: usize = 0;
                let _ = sample_buffer.audio_buffer_list_with_retained_block_buffer(
                    &mut needed_size,
                    ptr::null_mut(),
                    0,
                    None,
                    None,
                    0,
                    ptr::null_mut(),
                );
                if needed_size == 0 {
                    return;
                }
                // Allocate aligned storage for the variable-length `AudioBufferList`.
                let word_count = needed_size.div_ceil(std::mem::size_of::<usize>());
                let mut storage = vec![0usize; word_count];
                let list_ptr = storage.as_mut_ptr().cast::<AudioBufferList>();
                let mut block_buf_ptr: *mut CMBlockBuffer = ptr::null_mut();

                let status = sample_buffer.audio_buffer_list_with_retained_block_buffer(
                    ptr::null_mut(),
                    list_ptr,
                    needed_size,
                    None,
                    None,
                    0,
                    &mut block_buf_ptr,
                );
                // Ensure `CMBlockBuffer` is always released at scope exit.
                let _retained_block: Option<CFRetained<CMBlockBuffer>> =
                    NonNull::new(block_buf_ptr).map(|nn| CFRetained::from_raw(nn));

                if status != 0 {
                    return;
                }

                let num_buffers = (*list_ptr).mNumberBuffers as usize;
                let first_buf_ptr = ptr::addr_of!((*list_ptr).mBuffers).cast::<AudioBuffer>();
                let buffers = std::slice::from_raw_parts(first_buf_ptr, num_buffers);

                if let Some((planes, frames, layout, is_silent)) =
                    extract_planar_f32_from_audio_buffers(buffers, num_samples as usize)
                {
                    let timestamp_ns = if ivars.use_device_timing {
                        let mut emitted = ivars.total_frames.lock();
                        let ts = ((u128::from(*emitted) * 1_000_000_000u128)
                            / u128::from(SCKIT_AUDIO_SAMPLE_RATE)) as u64;
                        *emitted = emitted.saturating_add(frames as u64);
                        ts
                    } else {
                        ivars.start_instant.elapsed().as_nanos() as u64
                    };

                    ivars.shared.push(CapturedAudioChunk {
                        timestamp_ns,
                        sample_rate: SCKIT_AUDIO_SAMPLE_RATE,
                        layout,
                        frames,
                        planes,
                        is_silent,
                    });
                }
            }
        }
    }
);

impl RobsScAudioOutput {
    fn new(shared: Arc<SharedAudioQueue>, use_device_timing: bool) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ScAudioDelegateIvars {
            shared,
            use_device_timing,
            start_instant: Instant::now(),
            total_frames: Mutex::new(0),
        });
        // SAFETY: Initializing a direct `NSObject` subclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// ScreenCaptureKit native desktop audio loopback or per-application audio capture session.
struct ScKitAudioSession {
    shared: Arc<SharedAudioQueue>,
    stream: Retained<SCStream>,
    _output: Retained<RobsScAudioOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: Exclusively owns its `SCStream`, delegate, and serial `DispatchQueue`.
unsafe impl Send for ScKitAudioSession {}

impl ScKitAudioSession {
    fn open_desktop(use_device_timing: bool) -> CaptureResult<Self> {
        ensure_screen_recording_permission()?;
        let content = fetch_shareable_content(false, false)?;
        let displays = unsafe { content.displays() };
        let primary = displays.firstObject().ok_or_else(|| {
            CaptureError::TargetNotFound(
                "no active macOS display available for ScreenCaptureKit desktop audio".into(),
            )
        })?;
        let empty_windows: Retained<NSArray<SCWindow>> = NSArray::new();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &primary,
                &empty_windows,
            )
        };
        info!("opened native macOS ScreenCaptureKit desktop audio loopback session");
        Self::start_audio_stream(filter, use_device_timing)
    }

    fn open_process(
        target_id: &str,
        priority: WindowMatchPriority,
        use_device_timing: bool,
    ) -> CaptureResult<Self> {
        ensure_screen_recording_permission()?;
        let content = fetch_shareable_content(true, false)?;
        let displays = unsafe { content.displays() };
        let primary = displays.firstObject().ok_or_else(|| {
            CaptureError::TargetNotFound("no active macOS display available".into())
        })?;

        let apps = unsafe { content.applications() };
        let mut candidates = Vec::new();
        let mut retained_apps = Vec::new();
        for app in apps.iter() {
            let (name, bundle, pid) = unsafe {
                (
                    app.applicationName().to_string(),
                    app.bundleIdentifier().to_string(),
                    app.processID().max(0) as u32,
                )
            };
            let mut exe = read_macos_proc_executable(pid as i32);
            if exe.is_empty() {
                exe = bundle;
            }
            candidates.push(WindowCandidate {
                title: name.clone(),
                class_name: name,
                executable: exe,
                pid,
            });
            retained_apps.push(app);
        }

        let matched_app = if let Some((title, class, exe)) = decode_window_id(target_id) {
            find_best_window(&candidates, &title, &class, &exe, priority).and_then(|best| {
                retained_apps
                    .iter()
                    .zip(candidates.iter())
                    .find(|(_, c)| c.pid == best.pid)
                    .map(|(a, _)| a.clone())
            })
        } else {
            let needle = target_id.to_lowercase();
            retained_apps
                .iter()
                .zip(candidates.iter())
                .find(|(_, c)| {
                    c.title.to_lowercase().contains(&needle)
                        || c.executable.to_lowercase().contains(&needle)
                })
                .map(|(a, _)| a.clone())
        };

        let target_app = matched_app.ok_or_else(|| {
            CaptureError::TargetNotFound(format!(
                "no running macOS application matching '{target_id}' for per-app audio capture"
            ))
        })?;

        let include_apps: Retained<NSArray<SCRunningApplication>> =
            NSArray::from_retained_slice(&[target_app]);
        let empty_windows: Retained<NSArray<SCWindow>> = NSArray::new();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &primary,
                &include_apps,
                &empty_windows,
            )
        };

        info!(target = %target_id, "opened native macOS ScreenCaptureKit per-app audio session");
        Self::start_audio_stream(filter, use_device_timing)
    }

    fn start_audio_stream(
        filter: Retained<SCContentFilter>,
        use_device_timing: bool,
    ) -> CaptureResult<Self> {
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setCapturesAudio(true);
            config.setExcludesCurrentProcessAudio(true);
            config.setSampleRate(SCKIT_AUDIO_SAMPLE_RATE as isize);
            config.setChannelCount(SCKIT_AUDIO_CHANNELS as isize);
            // Minimize video work since this session is audio-only.
            config.setWidth(2);
            config.setHeight(2);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: 1,
                flags: CMTimeFlags(1),
                epoch: 0,
            });
        }

        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                None,
            )
        };

        let shared = Arc::new(SharedAudioQueue::new(CaptureStatus::Active));
        let output = RobsScAudioOutput::new(Arc::clone(&shared), use_device_timing);
        let queue = DispatchQueue::new("org.robs.sckit.audio", None);
        let output_proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);

        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    output_proto,
                    SCStreamOutputType::Audio,
                    Some(&queue),
                )
                .map_err(|err| {
                    CaptureError::Platform(format!(
                        "SCStream audio addStreamOutput failed: {}",
                        err.localizedDescription()
                    ))
                })?;
        }

        await_sc_completion("SCStream audio startCapture", |block| unsafe {
            stream.startCaptureWithCompletionHandler(Some(block));
        })?;

        Ok(Self {
            shared,
            stream,
            _output: output,
            _queue: queue,
        })
    }
}

impl Drop for ScKitAudioSession {
    fn drop(&mut self) {
        let _ = await_sc_completion("SCStream audio stopCapture", |block| unsafe {
            self.stream.stopCaptureWithCompletionHandler(Some(block));
        });
    }
}

impl AudioCaptureSession for ScKitAudioSession {
    fn status(&self) -> CaptureStatus {
        self.shared.status.lock().clone()
    }

    fn sample_rate(&self) -> u32 {
        SCKIT_AUDIO_SAMPLE_RATE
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

/// CoreAudio (`cpal`) microphone/input capture session on macOS.
struct MacCpalAudioSession {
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

impl MacCpalAudioSession {
    fn open(cfg: AudioCaptureConfig) -> CaptureResult<Self> {
        let shared = Arc::new(SharedAudioQueue::new(CaptureStatus::Active));
        let shared_w = Arc::clone(&shared);
        let (init_tx, init_rx) = mpsc::sync_channel::<CaptureResult<CpalInitInfo>>(1);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let worker = thread::Builder::new()
            .name("robs-macos-coreaudio".into())
            .spawn(move || {
                coreaudio_worker_main(cfg, shared_w, init_tx, stop_rx);
            })
            .map_err(|err| {
                CaptureError::Platform(format!("failed to spawn CoreAudio worker: {err}"))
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
                    "macOS CoreAudio initialization timed out".into(),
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

impl Drop for MacCpalAudioSession {
    fn drop(&mut self) {
        drop(self.stop_tx.take());
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl AudioCaptureSession for MacCpalAudioSession {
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

fn coreaudio_worker_main(
    cfg: AudioCaptureConfig,
    shared: Arc<SharedAudioQueue>,
    init_tx: mpsc::SyncSender<CaptureResult<CpalInitInfo>>,
    stop_rx: mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let device_res = match &cfg.target {
        AudioCaptureTarget::DefaultInput => host.default_input_device().ok_or_else(|| {
            CaptureError::TargetNotFound("no default CoreAudio input device available".into())
        }),
        AudioCaptureTarget::Device(id) => {
            let raw = id.as_str().trim();
            let stripped = raw.strip_prefix(AUDIO_INPUT_PREFIX).unwrap_or(raw);
            if stripped.is_empty() || stripped.eq_ignore_ascii_case("default") {
                host.default_input_device().ok_or_else(|| {
                    CaptureError::TargetNotFound(
                        "no default CoreAudio input device available".into(),
                    )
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
            "CoreAudio cpal path handles input devices only".into(),
        )),
    };

    let result: CaptureResult<(Stream, CpalInitInfo)> = (|| {
        let device = device_res?;
        let supported = device.default_input_config().map_err(|err| {
            CaptureError::TargetNotFound(format!("CoreAudio default input config error: {err}"))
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
            CaptureError::Platform(format!("failed to start CoreAudio stream: {err}"))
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
        warn!(error = %err, "macOS CoreAudio capture stream error");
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
                    CaptureError::Platform(format!("failed to build CoreAudio input stream: {err}"))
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
            "unsupported CoreAudio sample format: {other:?}"
        ))),
    }
}

fn open_macos_audio_session(cfg: AudioCaptureConfig) -> CaptureResult<Box<dyn AudioCaptureSession>> {
    match &cfg.target {
        AudioCaptureTarget::DefaultOutput => Ok(Box::new(ScKitAudioSession::open_desktop(
            cfg.use_device_timing,
        )?)),
        AudioCaptureTarget::ProcessWindow {
            target_id,
            priority,
        } => Ok(Box::new(ScKitAudioSession::open_process(
            target_id.as_str(),
            *priority,
            cfg.use_device_timing,
        )?)),
        AudioCaptureTarget::Device(id) => {
            let raw = id.as_str().trim();
            if raw == MACOS_SCKIT_DESKTOP_AUDIO_ID || raw.starts_with(AUDIO_OUTPUT_PREFIX) {
                return Ok(Box::new(ScKitAudioSession::open_desktop(
                    cfg.use_device_timing,
                )?));
            }
            debug!(device = %raw, "opening macOS CoreAudio input device");
            Ok(Box::new(MacCpalAudioSession::open(cfg)?))
        }
        AudioCaptureTarget::DefaultInput => Ok(Box::new(MacCpalAudioSession::open(cfg)?)),
    }
}

// ---------------------------------------------------------------------------
// Target Resolution Helpers (Pure & Unit-Testable)
// ---------------------------------------------------------------------------

/// Resolves a `CGDirectDisplayID` from `macos:display:<id>`, `display:<index>`, numeric ID,
/// or fallback to primary/first display.
fn resolve_macos_display_id(display_ids: &[u32], main_id: u32, raw_id: &str) -> Option<u32> {
    if display_ids.is_empty() {
        return None;
    }
    let trimmed = raw_id.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("display:0")
    {
        return display_ids
            .iter()
            .copied()
            .find(|&id| id == main_id)
            .or_else(|| display_ids.first().copied());
    }
    if let Some(id_str) = trimmed.strip_prefix(MACOS_DISPLAY_PREFIX)
        && let Ok(parsed) = id_str.parse::<u32>()
        && display_ids.contains(&parsed)
    {
        return Some(parsed);
    }
    if let Some(idx_str) = trimmed.strip_prefix("display:")
        && let Ok(idx) = idx_str.parse::<usize>()
        && let Some(&id) = display_ids.get(idx)
    {
        return Some(id);
    }
    if let Ok(parsed) = trimmed.parse::<u32>() {
        if display_ids.contains(&parsed) {
            return Some(parsed);
        }
        if let Some(&id) = display_ids.get(parsed as usize) {
            return Some(id);
        }
    }
    display_ids
        .iter()
        .copied()
        .find(|&id| id == main_id)
        .or_else(|| display_ids.first().copied())
}

/// Resolves the best matching window index in `windows` using OBS priority matching.
fn resolve_macos_window_index(
    windows: &[MacWindowInfo],
    raw_id: &str,
    priority: WindowMatchPriority,
) -> Option<usize> {
    let trimmed = raw_id.trim();
    if trimmed.eq_ignore_ascii_case("any_fullscreen") {
        return windows
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.is_minimized)
            .max_by_key(|(_, w)| u64::from(w.width) * u64::from(w.height))
            .map(|(i, _)| i);
    }
    if let Some(wid_str) = trimmed.strip_prefix(MACOS_WINDOW_PREFIX)
        && let Ok(wid) = wid_str.parse::<u32>()
    {
        return windows.iter().position(|w| w.window_id == wid);
    }
    if let Some((title, class, exe)) = decode_window_id(trimmed) {
        let candidates: Vec<WindowCandidate> =
            windows.iter().map(MacWindowInfo::to_candidate).collect();
        if let Some(best) = find_best_window(&candidates, &title, &class, &exe, priority) {
            return windows.iter().position(|w| {
                w.pid == best.pid && w.title == best.title && w.app_name == best.class_name
            });
        }
    }
    let needle = trimmed.to_lowercase();
    if !needle.is_empty() {
        return windows.iter().position(|w| {
            w.title.to_lowercase().contains(&needle)
                || w.app_name.to_lowercase().contains(&needle)
                || w.executable.to_lowercase().contains(&needle)
        });
    }
    None
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_pitched_bgra_opaque_strips_row_padding_and_forces_alpha() {
        let src = vec![
            10, 20, 30, 0, 40, 50, 60, 12, 0xAA, 0xBB, 0xCC, 0xDD, // row 0 (pitch 12)
            70, 80, 90, 5, 100, 110, 120, 200, 0x11, 0x22, 0x33, 0x44, // row 1 (pitch 12)
        ];
        let out = copy_pitched_bgra_opaque(&src, 2, 2, 12);
        assert_eq!(
            out,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255
            ]
        );
    }

    #[test]
    fn resolve_macos_display_id_matches_explicit_index_and_primary() {
        let displays = [69733248u32, 2077751042u32];
        assert_eq!(
            resolve_macos_display_id(&displays, 69733248, "macos:display:2077751042"),
            Some(2077751042)
        );
        assert_eq!(
            resolve_macos_display_id(&displays, 69733248, "display:1"),
            Some(2077751042)
        );
        assert_eq!(
            resolve_macos_display_id(&displays, 69733248, "display:0"),
            Some(69733248)
        );
        assert_eq!(
            resolve_macos_display_id(&displays, 69733248, ""),
            Some(69733248)
        );
    }

    #[test]
    fn extract_planar_f32_handles_non_interleaved_and_interleaved_audio_buffers() {
        let mut left = [0.25_f32, -0.5_f32];
        let mut right = [0.75_f32, -1.0_f32];
        let planar_bufs = [
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: (left.len() * 4) as u32,
                mData: left.as_mut_ptr().cast::<c_void>(),
            },
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: (right.len() * 4) as u32,
                mData: right.as_mut_ptr().cast::<c_void>(),
            },
        ];
        let (planes, frames, layout, silent) =
            extract_planar_f32_from_audio_buffers(&planar_bufs, 2).expect("planar audio");
        assert_eq!(frames, 2);
        assert_eq!(layout, SpeakerLayout::Stereo);
        assert!(!silent);
        assert_eq!(planes[0], vec![0.25, -0.5]);
        assert_eq!(planes[1], vec![0.75, -1.0]);

        let mut interleaved = [0.1_f32, 0.2, 0.3, 0.4];
        let inter_buf = [AudioBuffer {
            mNumberChannels: 2,
            mDataByteSize: (interleaved.len() * 4) as u32,
            mData: interleaved.as_mut_ptr().cast::<c_void>(),
        }];
        let (i_planes, i_frames, i_layout, i_silent) =
            extract_planar_f32_from_audio_buffers(&inter_buf, 2).expect("interleaved audio");
        assert_eq!(i_frames, 2);
        assert_eq!(i_layout, SpeakerLayout::Stereo);
        assert!(!i_silent);
        assert_eq!(i_planes[0], vec![0.1, 0.3]);
        assert_eq!(i_planes[1], vec![0.2, 0.4]);
    }

    #[test]
    fn macos_backend_name_is_macos() {
        let backend = MacOsCaptureBackend::new();
        assert_eq!(backend.name(), "macos");
    }
}
