//! Native `egui` installer, hardware auto-configuration engine, and 1-click legacy
//! OBS Studio migration wizard (`robs-setup`).
//!
//! This crate powers both the interactive 5-step Yami-themed GUI wizard ([`SetupWizardApp`])
//! and headless CLI workflows (`--silent`, `--dry-run`, `--uninstall`) via [`execute_install`],
//! [`execute_uninstall`], and [`CliArgs`].

#![warn(missing_docs)]

pub mod i18n;
pub mod installer;
pub mod wizard;

pub use crate::i18n::{UiLanguage, detect_system_language};
pub use crate::installer::{
    AUTOCONFIG_PROFILE_NAME, CliArgs, HardwareRecommendation, InstallOptions, InstallReport,
    ROBS_BINARY_NAME, default_install_dir, detect_adjacent_robs_binary, execute_install,
    execute_uninstall, recommend_for_specs, recommend_hardware_config,
};
pub use crate::wizard::{SetupWizardApp, WizardStep, apply_yami_theme, run_wizard, yami};
