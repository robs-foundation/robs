//! Clean-room OBS Studio desktop application (`robs-app`) powered by `eframe`, `egui`,
//! `egui_dock`, and `wgpu`.
//!
//! This crate assembles the complete ROBS Studio frontend on top of the 8 core library crates:
//! - Yami dark theme styling and native OS font loading ([`theme`])
//! - Pure `egui::Painter` anti-aliased vector icon library ([`icons`])
//! - Shared UI state and modal dialog routing ([`state`])
//! - Live backend runtime coordinating `StudioEngine`, GPU compositing, audio metering,
//!   recording/streaming outputs, and the embedded OBS WebSocket v5 server ([`runtime`])
//! - Interactive GPU-rendered Preview and Studio Mode Program workspace ([`preview`])
//! - Modular OBS docks (`Scenes`, `Sources`, `Audio Mixer`, `Scene Transitions`, `Controls`,
//!   `Stats`) hosted in `egui_dock` ([`docks`])
//! - Modal dialogs (`Settings`, dynamic source `Properties`, `Filters`, `Advanced Audio`,
//!   `Edit Transform`, legacy OBS `Importer`, and `About`) ([`dialogs`])
//! - Full 8-menu OBS top menu bar and global shortcuts ([`menubar`])
//! - Fixed-height live telemetry status bar ([`statusbar`])
//! - Clean-room GitHub Releases auto-updater ([`updater`])
//! - Root [`RobsApp`] implementing [`eframe::App`] ([`app`])

#![warn(missing_docs)]

pub mod app;
pub mod dialogs;
pub mod docks;
pub mod hotkeys;
pub mod i18n;
pub mod icons;
pub mod menubar;
pub mod preview;
pub mod runtime;
pub mod state;
pub mod statusbar;
pub mod theme;
pub mod updater;

pub use crate::app::RobsApp;
pub use crate::runtime::StudioRuntime;
pub use crate::state::UiState;
pub use crate::updater::UpdateManager;
