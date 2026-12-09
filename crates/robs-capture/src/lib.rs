//! Cross-platform display, window, camera, and audio capture abstractions for ROBS.
//!
//! `robs-capture` defines a backend-agnostic capture interface ([`CaptureBackend`],
//! [`CaptureEnumerator`], [`VideoCaptureSession`], [`AudioCaptureSession`]) alongside:
//!
//! - [`window_match`]: OBS-compatible `title:class:exe` window ID encoding/decoding and
//!   priority-based window matching with generic-class fallback.
//! - [`synthetic::SyntheticCaptureBackend`]: a deterministic, hardware-free capture backend
//!   for unit tests, CI pipelines, and headless rendering.
//! - `windows_backend::WindowsCaptureBackend` (on Windows): native Win32/WGC display and
//!   window capture plus `cpal` (WASAPI) audio input and desktop/process loopback capture.
//! - `linux_backend::LinuxCaptureBackend` (on Linux): native X11 (XRandR + MIT-SHM +
//!   XComposite + XFixes) and Wayland (`org.freedesktop.portal.ScreenCast` + PipeWire / `grim`)
//!   display and window capture, V4L2 camera capture, and PulseAudio/PipeWire/`cpal` audio.
//! - `macos_backend::MacOsCaptureBackend` (on macOS): native ScreenCaptureKit (display, window,
//!   desktop audio, and per-app audio), AVFoundation camera capture, CoreGraphics display
//!   enumeration, and CoreAudio (`cpal`) microphone capture.
//!
//! Call [`default_platform_backend`] to obtain the recommended backend for the current OS.

#![warn(missing_docs)]

pub mod error;
#[cfg(target_os = "linux")]
pub mod linux_backend;
#[cfg(target_os = "macos")]
pub mod macos_backend;
pub mod synthetic;
pub mod traits;
pub mod window_match;
#[cfg(target_os = "windows")]
pub mod windows_backend;

pub use crate::error::{CaptureError, CaptureResult};
pub use crate::synthetic::{
    SYNTH_CAMERA_ID, SYNTH_DESKTOP_ID, SYNTH_DISPLAY_ID, SYNTH_MIC_ID, SYNTH_WINDOW_ID,
    SyntheticCaptureBackend,
};
pub use crate::traits::{
    AudioCaptureConfig, AudioCaptureSession, AudioCaptureTarget, CameraCaptureConfig,
    CaptureBackend, CaptureEnumerator, CaptureKind, CapturePixelFormat, CaptureStatus,
    CaptureTarget, CaptureTargetId, CapturedAudioChunk, CapturedVideoFrame, CursorOverlay,
    DisplayCaptureConfig, TargetMetadata, VideoCaptureSession, WindowCaptureConfig,
    WindowMatchPriority,
};
pub use crate::window_match::{
    WindowCandidate, decode_window_id, encode_window_id, find_best_window, is_generic_class,
    window_rating,
};
#[cfg(target_os = "linux")]
pub use crate::linux_backend::LinuxCaptureBackend;
#[cfg(target_os = "macos")]
pub use crate::macos_backend::MacOsCaptureBackend;
#[cfg(target_os = "windows")]
pub use crate::windows_backend::WindowsCaptureBackend;

/// Constructs the default [`CaptureBackend`] for the current operating system.
///
/// - On Windows, returns a native `WindowsCaptureBackend`.
/// - On Linux, returns a native `LinuxCaptureBackend` (X11 + Wayland ScreenCast Portal + V4L2 +
///   PulseAudio/PipeWire/ALSA).
/// - On macOS, returns a native `MacOsCaptureBackend` (ScreenCaptureKit + AVFoundation +
///   CoreGraphics + CoreAudio).
/// - On other platforms, falls back to [`SyntheticCaptureBackend`].
#[must_use]
pub fn default_platform_backend() -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "windows")]
    {
        Box::new(WindowsCaptureBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(LinuxCaptureBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(MacOsCaptureBackend::new())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Box::new(SyntheticCaptureBackend::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_platform_backend_enumerates_displays_and_windows_without_crashing() {
        let backend = default_platform_backend();

        #[cfg(target_os = "windows")]
        assert_eq!(backend.name(), "windows");
        #[cfg(target_os = "linux")]
        assert_eq!(backend.name(), "linux");
        #[cfg(target_os = "macos")]
        assert_eq!(backend.name(), "macos");
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        assert_eq!(backend.name(), "synthetic");

        let displays = backend
            .enumerator()
            .list_targets(CaptureKind::Display)
            .expect("display enumeration should succeed");

        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        assert!(!displays.is_empty());

        // On desktop Windows/Linux/macOS there is at least 1 display; headless CI may have 0,
        // and either case must return valid display descriptors without panicking.
        for disp in &displays {
            assert_eq!(disp.kind, CaptureKind::Display);
            assert!(!disp.display_name.is_empty());
        }

        let _windows = backend
            .enumerator()
            .list_targets(CaptureKind::Window)
            .expect("window enumeration should succeed");
    }
}
